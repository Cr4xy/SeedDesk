//! Dedicated audio thread that outlives server connections and keeps retrying when a server is
//! absent, restarts, or refuses.
//! Delivers window messages via `Feed::hear` in order before `Feed::render` produces frames so the
//! UI never blocks.

use super::connection::real_now;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use super::connection::Client;
use super::playback::{Heard, Playback, StreamSpec};

const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

/// The sound-server connection, independent of the output hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Unavailable,
}

/// Publishes transitions only; retries and rendered blocks never add events.
#[derive(Default)]
struct ConnectionStatus(Option<ConnectionState>);
impl ConnectionStatus {
    fn publish<F: Feed>(&mut self, feed: &mut F, state: ConnectionState) {
        if self.0 != Some(state) {
            self.0 = Some(state);
            feed.connection_state(state);
        }
    }
}

pub trait Feed: Send + 'static {
    type Message: Send + 'static;

    /// One thing the window said while the sound is reaching a server. It
    /// arrives in order with everything around it, and before the frames it
    /// should be heard in are rendered.
    fn hear(&mut self, message: Self::Message);

    /// One thing the window said while there is no server to play through.
    /// A sound played into an outage is gone, so it is dropped unless the feed
    /// keeps the part of it that is a standing choice.
    fn hear_unplayed(&mut self, message: Self::Message) {
        let _ = message;
    }

    /// Appends at most `bytes` bytes of sound to `frames`, which arrives
    /// empty: whole frames only, fewer or none when there is less to play.
    fn render(&mut self, bytes: usize, frames: &mut Vec<u8>);

    /// The connection ended: nothing the server still held will be heard, so
    /// whatever was sounding is not sounding now.
    fn lost(&mut self) {}

    /// Polling interval for `Feed::heard` timing updates, or `None` to disable `Feed::heard`
    /// callbacks.
    fn heard_every(&self) -> Option<Duration> {
        None
    }

    /// Where the sound stands, as the server said: which of the bytes this
    /// connection rendered is sounding. Rendered bytes count from the
    /// connection's start, and [`Feed::lost`] begins them again.
    fn heard(&mut self, heard: Heard) {
        let _ = heard;
    }

    /// Returns `true` once (e.g. after a seek) to flush the server's unplayed buffer; polled after
    /// all pending `hear` messages are delivered.
    /// Subsequent `render` output becomes the next `heard` baseline.
    fn take_empty(&mut self) -> bool {
        false
    }

    /// A connection transition. Implementations must publish without blocking
    /// the sound thread; it is called once per transition, never per block.
    fn connection_state(&mut self, _: ConnectionState) {}
}

#[derive(Clone, Debug)]
pub struct Setup {
    /// What the thread is called, which is also how its lines in the log
    /// begin: the app's executable name.
    pub name: &'static str,
    /// Where the sound server listens: [`super::socket_path`] for the
    /// session's own.
    pub socket: PathBuf,
    pub client: Client,
    pub stream: StreamSpec,
    /// Max wait for a server data request before checking pending window messages.
    /// Continuous feeds can use a long timeout; idle-capable feeds need a short one so new sounds
    /// don't wait for the next server request.
    pub listen: Duration,
}

pub struct Player {
    reaching: Arc<AtomicBool>,
}

impl Player {
    /// Spawns the audio thread (running until `messages` closes); fails only if thread creation
    /// fails, not on server errors.
    pub fn start<F: Feed>(
        setup: Setup,
        feed: F,
        messages: Receiver<F::Message>,
    ) -> io::Result<Self> {
        let reaching = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&reaching);
        std::thread::Builder::new()
            .name(format!("{}-audio", setup.name))
            .spawn(move || serve(&setup, feed, &messages, &flag))?;
        Ok(Self { reaching })
    }

    #[must_use]
    pub fn reaching_a_server(&self) -> bool {
        self.reaching.load(Ordering::Relaxed)
    }
}

fn serve<F: Feed>(
    setup: &Setup,
    mut feed: F,
    messages: &Receiver<F::Message>,
    reaching: &AtomicBool,
) {
    let mut announced = false;
    let mut status = ConnectionStatus::default();
    status.publish(&mut feed, ConnectionState::Connecting);
    loop {
        match Playback::open(&setup.socket, &setup.client, &setup.stream) {
            Ok(mut stream) => {
                announced = false;
                eprintln!(
                    "{}: playing through the sound server at {:?}",
                    setup.name, setup.socket
                );
                reaching.store(true, Ordering::Relaxed);
                status.publish(&mut feed, ConnectionState::Connected);
                let ended = play(&mut stream, &mut feed, messages, setup.listen);
                reaching.store(false, Ordering::Relaxed);
                feed.lost();
                match ended {
                    Ended::WindowClosed => return,
                    Ended::ServerGone(error) => {
                        status.publish(&mut feed, ConnectionState::Unavailable);
                        eprintln!(
                            "{}: the sound server stopped listening: {error}",
                            setup.name
                        );
                    }
                }
            }
            Err(error) => {
                status.publish(&mut feed, ConnectionState::Unavailable);
                // Log once per outage: machines without a sound server are normal, so avoid
                // spamming every reconnect interval.
                if !announced {
                    announced = true;
                    eprintln!(
                        "{}: no sound server at {:?}: {error}",
                        setup.name, setup.socket
                    );
                }
            }
        }
        if wait_unplayed(&mut feed, messages).is_err() {
            return;
        }
    }
}

struct WindowClosed;

/// Drains `messages` via `Feed::hear_unplayed` during the reconnect wait so the channel queue
/// cannot grow unboundedly.
fn wait_unplayed<F: Feed>(
    feed: &mut F,
    messages: &Receiver<F::Message>,
) -> Result<(), WindowClosed> {
    let until = real_now() + RECONNECT_INTERVAL;
    while let Some(left) = until.checked_duration_since(real_now()) {
        match messages.recv_timeout(left) {
            Ok(message) => feed.hear_unplayed(message),
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => return Err(WindowClosed),
        }
    }
    Ok(())
}

enum Ended {
    WindowClosed,
    ServerGone(io::Error),
}

fn play<F: Feed>(
    stream: &mut Playback,
    feed: &mut F,
    messages: &Receiver<F::Message>,
    listen: Duration,
) -> Ended {
    if let Err(error) = stream.set_wait(listen) {
        return Ended::ServerGone(error);
    }
    let block = stream.block();
    let mut frames = Vec::new();
    loop {
        loop {
            // Read the moment before rendering rather than the moment after:
            // everything the window has said is in the frames this block is
            // about to produce.
            loop {
                match messages.try_recv() {
                    Ok(message) => feed.hear(message),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ended::WindowClosed,
                }
            }
            if feed.take_empty() {
                if let Err(error) = stream.empty() {
                    return Ended::ServerGone(error);
                }
            }
            if stream.wanted() < block {
                break;
            }
            frames.clear();
            feed.render(stream.wanted().min(block * 2), &mut frames);
            if frames.is_empty() {
                break;
            }
            if let Err(error) = stream.write(&frames) {
                return Ended::ServerGone(error);
            }
        }
        if let Some(every) = feed.heard_every() {
            if let Err(error) = stream.ask_where(every) {
                return Ended::ServerGone(error);
            }
        }
        if let Err(error) = stream.listen() {
            return Ended::ServerGone(error);
        }
        if let Some(heard) = stream.take_heard() {
            feed.heard(heard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{play, Ended, Feed};
    use crate::sound::connection::tests::written;
    use crate::sound::playback::tests::{request, stream, where_it_stands, MUSIC};
    use std::net::Shutdown;
    use std::sync::mpsc;
    use std::time::Duration;

    #[derive(Default)]
    struct Recorder {
        heard: Vec<u8>,
        unplayed: Vec<u8>,
        asked: Vec<usize>,
        /// Bytes it still has to play; `None` plays forever.
        left: Option<usize>,
        lost: bool,
        states: Vec<super::ConnectionState>,
        published: Option<mpsc::Sender<super::ConnectionState>>,
        every: Option<Duration>,
        empty: bool,
        told: Vec<super::Heard>,
    }

    impl Feed for Recorder {
        type Message = u8;

        fn hear(&mut self, message: u8) {
            self.heard.push(message);
        }

        fn hear_unplayed(&mut self, message: u8) {
            self.unplayed.push(message);
        }

        fn render(&mut self, bytes: usize, frames: &mut Vec<u8>) {
            self.asked.push(bytes);
            let giving = self.left.map_or(bytes, |left| left.min(bytes));
            if let Some(left) = &mut self.left {
                *left -= giving;
            }
            frames.resize(giving, self.heard.last().copied().unwrap_or(0));
        }

        fn lost(&mut self) {
            self.lost = true;
        }

        fn heard_every(&self) -> Option<Duration> {
            self.every
        }

        fn heard(&mut self, heard: super::Heard) {
            self.told.push(heard);
        }

        fn take_empty(&mut self) -> bool {
            std::mem::take(&mut self.empty)
        }

        fn connection_state(&mut self, state: super::ConnectionState) {
            self.states.push(state);
            if let Some(published) = &self.published {
                published.send(state).unwrap();
            }
        }
    }

    #[test]
    fn serving_an_absent_socket_publishes_the_outage_and_exits_for_a_closed_window() {
        use super::{serve, ConnectionState::*, Setup};
        let socket = std::env::temp_dir()
            .join(format!("sd-player-never-created-{}", std::process::id()))
            .join("no-server");
        assert!(!socket.exists());
        let setup = Setup {
            name: "probe",
            socket,
            client: crate::sound::connection::tests::CLIENT,
            stream: MUSIC,
            listen: Duration::from_secs(90),
        };
        let (window, messages) = mpsc::channel::<u8>();
        drop(window);
        let (published, states) = mpsc::channel();
        let feed = Recorder {
            published: Some(published),
            ..Recorder::default()
        };
        let reaching = std::sync::atomic::AtomicBool::new(false);
        // There is no retry timer to wait out: the closed input channel is
        // already ready, so the real serve loop returns in this call.
        serve(&setup, feed, &messages, &reaching);
        assert_eq!(
            states.into_iter().collect::<Vec<_>>(),
            [Connecting, Unavailable]
        );
        assert!(!reaching.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn connection_transitions_publish_once_without_block_or_retry_events() {
        use super::{ConnectionState::*, ConnectionStatus, RECONNECT_INTERVAL};
        let mut status = ConnectionStatus::default();
        let mut feed = Recorder::default();
        for state in [
            Connecting,
            Unavailable,
            Unavailable,
            Connected,
            Connected,
            Unavailable,
            Unavailable,
            Connected,
        ] {
            status.publish(&mut feed, state);
        }
        assert_eq!(
            feed.states,
            [Connecting, Unavailable, Connected, Unavailable, Connected]
        );
        assert_eq!(RECONNECT_INTERVAL, Duration::from_secs(3));
        let (mut playback, server) = stream(&MUSIC, 4 * 1_764);
        server.shutdown(Shutdown::Write).unwrap();
        let (window, messages) = mpsc::channel();
        window.send(7).unwrap();
        let before = feed.states.clone();
        assert!(matches!(
            play(&mut playback, &mut feed, &messages, Duration::from_secs(90)),
            Ended::ServerGone(_)
        ));
        assert!(!feed.asked.is_empty());
        assert_eq!(feed.states, before);
    }

    #[test]
    fn a_feed_is_asked_for_whole_blocks_only_while_the_server_wants_them() {
        let (mut playback, mut server) = stream(&MUSIC, 4 * 1_764 + 100);
        // The server asks once more and then goes away, which is what ends
        // this playing. Both are written before the client reads anything.
        request(&mut server, 1_764);
        server
            .shutdown(Shutdown::Write)
            .expect("the server goes away");
        let (window, messages) = mpsc::channel();
        window.send(7).unwrap();
        let mut feed = Recorder::default();
        let ended = play(&mut playback, &mut feed, &messages, Duration::from_secs(90));
        assert!(matches!(ended, Ended::ServerGone(_)));
        assert_eq!(feed.heard, vec![7], "heard before the first block");
        assert_eq!(
            feed.asked,
            vec![2 * 1_764, 2 * 1_764, 1_764 + 100],
            "at most two blocks at a time, of whole frames, and only once a block is wanted"
        );
        assert!(
            !feed.lost,
            "only the thread around a playing says it was lost"
        );
        let frames: Vec<_> = written(&mut server)
            .into_iter()
            .filter(|(command, _, _)| *command == u32::MAX)
            .map(|(_, _, frames)| frames)
            .collect();
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().flatten().all(|byte| *byte == 7));
        assert_eq!(frames.iter().map(Vec::len).sum::<usize>(), 5 * 1_764 + 100);
    }

    #[test]
    fn a_feed_with_nothing_to_play_writes_nothing() {
        let (mut playback, mut server) = stream(&MUSIC, 4 * 1_764);
        server
            .shutdown(Shutdown::Write)
            .expect("the server goes away");
        let (window, messages) = mpsc::channel();
        window.send(1).unwrap();
        let mut feed = Recorder {
            left: Some(0),
            ..Recorder::default()
        };
        let ended = play(&mut playback, &mut feed, &messages, Duration::from_secs(90));
        assert!(matches!(ended, Ended::ServerGone(_)));
        assert_eq!(feed.heard, vec![1]);
        assert_eq!(feed.asked, vec![2 * 1_764]);
        assert!(
            written(&mut server)
                .iter()
                .all(|(command, _, _)| *command != u32::MAX),
            "no frames were written"
        );
        drop(window);
    }

    #[test]
    fn a_window_that_has_closed_ends_the_playing() {
        let (mut playback, _server) = stream(&MUSIC, 4 * 1_764);
        let (window, messages) = mpsc::channel::<u8>();
        drop(window);
        let mut feed = Recorder::default();
        let ended = play(&mut playback, &mut feed, &messages, Duration::from_secs(90));
        assert!(matches!(ended, Ended::WindowClosed));
        assert!(feed.asked.is_empty(), "nothing is rendered for nobody");
    }

    #[test]
    fn what_the_window_says_during_an_outage_reaches_the_feed_as_unplayed() {
        let (window, messages) = mpsc::channel();
        let mut feed = Recorder::default();
        window.send(3).unwrap();
        window.send(4).unwrap();
        drop(window);
        assert!(
            super::wait_unplayed(&mut feed, &messages).is_err(),
            "a window that has gone ends the thread"
        );
        assert_eq!(feed.unplayed, vec![3, 4]);
        assert!(feed.heard.is_empty());
    }

    #[test]
    fn a_feed_that_keeps_time_by_its_sound_is_told_where_it_stands_and_can_empty_it() {
        use crate::sound::connection::tests::server_packet;
        use crate::sound::protocol::{
            COMMAND_FLUSH_PLAYBACK_STREAM, COMMAND_GET_PLAYBACK_LATENCY, COMMAND_REPLY,
        };
        use crate::sound::wire::Payload;
        use std::io::Write;
        let (mut playback, mut server) = stream(&MUSIC, 2 * 1_764);
        // The emptying is the third question, asked before anything is
        // rendered; where the sound stands the fourth, once the block is
        // written. Both answers are there before the client reads.
        server
            .write_all(&server_packet(COMMAND_REPLY, 3, &Payload::new()))
            .unwrap();
        where_it_stands(&mut server, 4, 0, 2 * 1_764, 1_764);
        server.shutdown(Shutdown::Write).unwrap();
        let (window, messages) = mpsc::channel();
        window.send(9).unwrap();
        let mut feed = Recorder {
            every: Some(Duration::ZERO),
            empty: true,
            ..Recorder::default()
        };
        let ended = play(&mut playback, &mut feed, &messages, Duration::from_secs(90));
        assert!(matches!(ended, Ended::ServerGone(_)));
        assert_eq!(
            feed.told
                .iter()
                .map(|heard| heard.sounding)
                .collect::<Vec<_>>(),
            [1_764]
        );
        let order: Vec<u32> = written(&mut server)
            .into_iter()
            .map(|(command, _, _)| command)
            .skip_while(|command| *command != COMMAND_FLUSH_PLAYBACK_STREAM)
            .collect();
        assert_eq!(
            order[..3],
            [
                COMMAND_FLUSH_PLAYBACK_STREAM,
                u32::MAX,
                COMMAND_GET_PLAYBACK_LATENCY
            ],
            "emptied before the next block, and asked after it"
        );
        // A feed that keeps no time asks nothing.
        let (mut playback, mut server) = stream(&MUSIC, 1_764);
        server.shutdown(Shutdown::Write).unwrap();
        let (window, messages) = mpsc::channel();
        window.send(1).unwrap();
        let mut feed = Recorder::default();
        play(&mut playback, &mut feed, &messages, Duration::from_secs(90));
        assert!(written(&mut server).iter().all(|(command, _, _)| {
            ![COMMAND_FLUSH_PLAYBACK_STREAM, COMMAND_GET_PLAYBACK_LATENCY].contains(command)
        }));
    }
}
