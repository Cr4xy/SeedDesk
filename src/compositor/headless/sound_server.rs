//! A sound server of a headless session's own.
//!
//! The desktop generation reads the machine's sound server over PulseAudio's
//! native protocol at `/run/user/<uid>/pulse/native`, which the seal gives
//! every test a private copy of. [`SoundServer`] answers there with the few
//! commands the generation's sound host sends — authentication, its name, a
//! subscription, the default output and input, a source by index, and the
//! streams reading a source — for one output and one microphone of its own,
//! and tells the host when a program starts or stops recording, exactly as a
//! real server's subscription does. It is started before the session, because
//! the host joins the server the moment the generation starts.
//!
//! It runs on a thread of the test process and decides nothing by time: every
//! answer is to a command, and every notification follows a test's own call.

use super::*;
use std::os::unix::net::UnixListener;

const COMMAND_ERROR: u32 = 0;
const COMMAND_REPLY: u32 = 2;
const COMMAND_AUTH: u32 = 8;
const COMMAND_SET_CLIENT_NAME: u32 = 9;
const COMMAND_GET_SINK_INFO: u32 = 21;
const COMMAND_GET_SOURCE_INFO: u32 = 23;
const COMMAND_GET_SOURCE_OUTPUT_INFO_LIST: u32 = 32;
const COMMAND_SUBSCRIBE: u32 = 35;
const COMMAND_SUBSCRIBE_EVENT: u32 = 66;

/// PulseAudio protocol v19: first with source-stream running state, before newer unused fields.
const VERSION: u32 = 19;

const ERROR_NO_ENTITY: u32 = 5;
const ERROR_NOT_SUPPORTED: u32 = 19;

const INVALID_INDEX: u32 = u32::MAX;
const CONTROL_CHANNEL: u32 = u32::MAX;
const HEADER_BYTES: usize = 20;

const EVENT_SOURCE_OUTPUT: u32 = 0x0003;
const EVENT_NEW: u32 = 0x0000;
const EVENT_REMOVE: u32 = 0x0020;

const TAG_U32: u8 = b'L';
const TAG_STRING: u8 = b't';
const TAG_STRING_NULL: u8 = b'N';
const TAG_TRUE: u8 = b'1';
const TAG_FALSE: u8 = b'0';
const TAG_PROPLIST: u8 = b'P';
const TAG_SAMPLE_SPEC: u8 = b'a';
const TAG_CHANNEL_MAP: u8 = b'm';
const TAG_CVOLUME: u8 = b'v';
const TAG_USEC: u8 = b'U';

/// The volume the protocol calls a hundred percent.
const NORMAL_VOLUME: u32 = 0x0001_0000;

const SINK_INDEX: u32 = 1;
const MONITOR_INDEX: u32 = 2;
const MICROPHONE_INDEX: u32 = 3;

pub(super) struct SoundMachine {
    /// The output's own description, which is what the bar names it by.
    pub(super) output_label: String,
    pub(super) output_percent: u32,
    pub(super) microphone_label: String,
    /// The source each recording program is reading, by stream index.
    recordings: BTreeMap<u32, u32>,
    next_stream: u32,
}

struct Shared {
    machine: Mutex<SoundMachine>,
    /// Notifications waiting to go to every subscribed client.
    events: Mutex<Vec<(u32, u32)>>,
    /// Whether the server turns every client away, as a server past its
    /// client limit does: it accepts each connection and closes it at once.
    turning_away: AtomicBool,
    /// Whether the server stops at a question about the recording streams.
    holding_lists: AtomicBool,
    stop: AtomicBool,
}

pub(super) struct SoundServer {
    shared: Arc<Shared>,
    wake: UnixStream,
    thread: Option<thread::JoinHandle<()>>,
}

impl SoundServer {
    pub(super) fn start(output_label: &str, output_percent: u32) -> Self {
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let directory = PathBuf::from(format!("/run/user/{uid}/pulse"));
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&directory)
            .expect("make the sound server's directory");
        let listener =
            UnixListener::bind(directory.join("native")).expect("listen as the sound server");
        listener
            .set_nonblocking(true)
            .expect("a nonblocking sound server listener");
        let shared = Arc::new(Shared {
            machine: Mutex::new(SoundMachine {
                output_label: output_label.to_owned(),
                output_percent,
                microphone_label: "Headless microphone".to_owned(),
                recordings: BTreeMap::new(),
                next_stream: 1,
            }),
            events: Mutex::new(Vec::new()),
            turning_away: AtomicBool::new(false),
            holding_lists: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let (wake, woken) = UnixStream::pair().expect("a sound server wake-up pair");
        woken
            .set_nonblocking(true)
            .expect("a nonblocking sound server wake-up");
        let serving = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("headless-sound-server".to_owned())
            .spawn(move || serve(&listener, &woken, &serving))
            .expect("start the sound server");
        Self {
            shared,
            wake,
            thread: Some(thread),
        }
    }

    pub(super) fn start_recording(&self) -> u32 {
        let stream = {
            let mut machine = self.shared.machine.lock().expect("the sound machine");
            let stream = machine.next_stream;
            machine.next_stream += 1;
            machine.recordings.insert(stream, MICROPHONE_INDEX);
            stream
        };
        self.notify(EVENT_SOURCE_OUTPUT | EVENT_NEW, stream);
        stream
    }

    pub(super) fn stop_recording(&self, stream: u32) {
        self.shared
            .machine
            .lock()
            .expect("the sound machine")
            .recordings
            .remove(&stream);
        self.notify(EVENT_SOURCE_OUTPUT | EVENT_REMOVE, stream);
    }

    /// Closes every client, and from then on accepts and closes each new one,
    /// as PulseAudio and pipewire-pulse turn away a client past their limit.
    pub(super) fn turn_away(&self) {
        self.shared.turning_away.store(true, Ordering::SeqCst);
        let _ = (&self.wake).write_all(&[1]);
    }

    /// Until [`Self::release_recording_lists`], stops at a client's question
    /// about the recording streams, as a busy server does: the client is told
    /// that a stream began or ended, and not yet what is recording. Whatever
    /// it asks after that waits too, since a server answers in order.
    pub(super) fn hold_recording_lists(&self) {
        self.shared.holding_lists.store(true, Ordering::SeqCst);
    }

    pub(super) fn release_recording_lists(&self) {
        self.shared.holding_lists.store(false, Ordering::SeqCst);
        let _ = (&self.wake).write_all(&[1]);
    }

    fn notify(&self, event: u32, index: u32) {
        self.shared
            .events
            .lock()
            .expect("the sound server's notifications")
            .push((event, index));
        let _ = (&self.wake).write_all(&[1]);
    }
}

impl Drop for SoundServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = (&self.wake).write_all(&[1]);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl HeadlessSession {
    /// Where the bar's microphone button stands once it says that the one
    /// program [`SoundServer`] has recording is recording, and the notice's
    /// foreground copy is up.
    ///
    /// The copy alone does not say so. The desktop's sound host asks the
    /// server on a thread of its own, and until it has heard which streams
    /// record, the same button wears the amber "unsure" dot and the same copy.
    /// The answer then changes the notice's pixels with no input and no step
    /// of the clock, so a frame taken before it is no baseline for a later one.
    pub(super) fn recording_notice(&mut self) -> Option<Rect> {
        let (label, button) = super::system_status::status_button(self, "Microphone")?;
        let shown = label == "Microphone: Headless microphone · 1 application recording"
            && !self
                .runtime
                .wayland
                .desktop_appearance
                .foreground
                .is_empty();
        shown.then_some(button)
    }

    /// Waits for [`Self::recording_notice`]. Every comparison of the notice's
    /// pixels across frames starts here.
    #[track_caller]
    pub(super) fn wait_for_recording_notice(&mut self) -> Rect {
        let mut button = None;
        self.wait_for("the bar to show the recording", |session| {
            button = session.recording_notice();
            button.is_some()
        });
        button.expect("the wait found the notice")
    }
}

struct Client {
    stream: UnixStream,
    incoming: Vec<u8>,
    outgoing: Vec<u8>,
    subscribed: bool,
}

fn serve(listener: &UnixListener, woken: &UnixStream, shared: &Shared) {
    let mut clients: Vec<Client> = Vec::new();
    while !shared.stop.load(Ordering::SeqCst) {
        loop {
            match listener.accept() {
                Ok((stream, _)) if shared.turning_away.load(Ordering::SeqCst) => drop(stream),
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(true)
                        .expect("a nonblocking sound client");
                    clients.push(Client {
                        stream,
                        incoming: Vec::new(),
                        outgoing: Vec::new(),
                        subscribed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("the sound server's listener failed: {error}"),
            }
        }
        if shared.turning_away.load(Ordering::SeqCst) {
            clients.clear();
        }
        let events = std::mem::take(&mut *shared.events.lock().expect("notifications"));
        clients.retain_mut(|client| {
            for (event, index) in &events {
                if client.subscribed {
                    let mut payload = Payload::default();
                    payload.u32(*event);
                    payload.u32(*index);
                    client.send(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &payload);
                }
            }
            client.pump(shared)
        });
        let mut watched = vec![
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: woken.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        watched.extend(clients.iter().map(|client| libc::pollfd {
            fd: client.stream.as_raw_fd(),
            events: libc::POLLIN
                | if client.outgoing.is_empty() {
                    0
                } else {
                    libc::POLLOUT
                },
            revents: 0,
        }));
        // SAFETY: every descriptor is owned by an object alive for the call.
        unsafe {
            libc::poll(
                watched.as_mut_ptr(),
                libc::nfds_t::try_from(watched.len()).expect("a few descriptors"),
                -1,
            )
        };
        let mut drained = [0_u8; 64];
        while matches!((&*woken).read(&mut drained), Ok(read) if read > 0) {}
    }
}

impl Client {
    /// Reads, answers every whole command, and writes; answers whether the
    /// client is still connected.
    fn pump(&mut self, shared: &Shared) -> bool {
        loop {
            let mut chunk = [0_u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(read) => self.incoming.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        while self.incoming.len() >= HEADER_BYTES {
            let length = usize::try_from(u32::from_be_bytes(
                self.incoming[..4].try_into().expect("four bytes"),
            ))
            .expect("a packet length");
            if self.incoming.len() < HEADER_BYTES + length {
                break;
            }
            let packet = self.incoming[HEADER_BYTES..HEADER_BYTES + length].to_vec();
            if shared.holding_lists.load(Ordering::SeqCst)
                && Reader(&packet).u32() == COMMAND_GET_SOURCE_OUTPUT_INFO_LIST
            {
                break;
            }
            self.incoming.drain(..HEADER_BYTES + length);
            self.answer(&packet, shared);
        }
        while !self.outgoing.is_empty() {
            match self.stream.write(&self.outgoing) {
                Ok(0) => return false,
                Ok(written) => {
                    self.outgoing.drain(..written);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    fn answer(&mut self, packet: &[u8], shared: &Shared) {
        let mut reader = Reader(packet);
        let command = reader.u32();
        let tag = reader.u32();
        let machine = shared.machine.lock().expect("the sound machine");
        let mut reply = Payload::default();
        match command {
            COMMAND_AUTH => reply.u32(VERSION),
            COMMAND_SET_CLIENT_NAME => reply.u32(1),
            COMMAND_SUBSCRIBE => self.subscribed = true,
            COMMAND_GET_SINK_INFO => {
                let index = reader.u32();
                let name = reader.string();
                if index != SINK_INDEX && name.as_deref() != Some("@DEFAULT_SINK@") {
                    drop(machine);
                    return self.refuse(tag, ERROR_NO_ENTITY);
                }
                let volume = machine.output_percent * NORMAL_VOLUME / 100;
                reply.u32(SINK_INDEX);
                reply.string("headless_output");
                reply.string(&machine.output_label);
                reply.stereo();
                reply.u32(INVALID_INDEX);
                reply.cvolume(&[volume, volume]);
                reply.boolean(false);
                reply.u32(MONITOR_INDEX);
                reply.string("headless_output.monitor");
            }
            COMMAND_GET_SOURCE_INFO => {
                let index = reader.u32();
                let name = reader.string();
                let source = if name.as_deref() == Some("@DEFAULT_SOURCE@") {
                    MICROPHONE_INDEX
                } else {
                    index
                };
                match source {
                    MICROPHONE_INDEX => {
                        reply.source(
                            MICROPHONE_INDEX,
                            "headless_microphone",
                            &machine.microphone_label,
                        );
                        reply.u32(INVALID_INDEX);
                        reply.null();
                    }
                    MONITOR_INDEX => {
                        reply.source(
                            MONITOR_INDEX,
                            "headless_output.monitor",
                            "Monitor of the output",
                        );
                        reply.u32(SINK_INDEX);
                        reply.string("headless_output");
                    }
                    _ => {
                        drop(machine);
                        return self.refuse(tag, ERROR_NO_ENTITY);
                    }
                }
            }
            COMMAND_GET_SOURCE_OUTPUT_INFO_LIST => {
                for (stream, source) in &machine.recordings {
                    reply.u32(*stream);
                    reply.string("Recording");
                    reply.u32(INVALID_INDEX);
                    reply.u32(INVALID_INDEX);
                    reply.u32(*source);
                    reply.stereo();
                    reply.usec();
                    reply.usec();
                    reply.string("speex-float-1");
                    reply.string("protocol-native.c");
                    reply.empty_proplist();
                    reply.boolean(false);
                }
            }
            _ => {
                drop(machine);
                return self.refuse(tag, ERROR_NOT_SUPPORTED);
            }
        }
        drop(machine);
        self.send(COMMAND_REPLY, tag, &reply);
    }

    fn refuse(&mut self, tag: u32, error: u32) {
        let mut payload = Payload::default();
        payload.u32(error);
        self.send(COMMAND_ERROR, tag, &payload);
    }

    fn send(&mut self, command: u32, tag: u32, payload: &Payload) {
        let mut body = Payload::default();
        body.u32(command);
        body.u32(tag);
        body.0.extend_from_slice(&payload.0);
        let length = u32::try_from(body.0.len()).expect("a small packet");
        self.outgoing.extend_from_slice(&length.to_be_bytes());
        self.outgoing
            .extend_from_slice(&CONTROL_CHANNEL.to_be_bytes());
        self.outgoing.extend_from_slice(&[0; 12]);
        self.outgoing.extend_from_slice(&body.0);
    }
}

#[derive(Default)]
struct Payload(Vec<u8>);

impl Payload {
    fn u32(&mut self, value: u32) {
        self.0.push(TAG_U32);
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn string(&mut self, text: &str) {
        self.0.push(TAG_STRING);
        self.0.extend_from_slice(text.as_bytes());
        self.0.push(0);
    }

    fn null(&mut self) {
        self.0.push(TAG_STRING_NULL);
    }

    fn boolean(&mut self, value: bool) {
        self.0.push(if value { TAG_TRUE } else { TAG_FALSE });
    }

    /// Forty-eight kilohertz, two channels of 16-bit samples, front left and
    /// front right.
    fn stereo(&mut self) {
        self.0.push(TAG_SAMPLE_SPEC);
        self.0.extend_from_slice(&[3, 2]);
        self.0.extend_from_slice(&48_000_u32.to_be_bytes());
        self.0.push(TAG_CHANNEL_MAP);
        self.0.extend_from_slice(&[2, 1, 2]);
    }

    fn cvolume(&mut self, channels: &[u32]) {
        self.0.push(TAG_CVOLUME);
        self.0
            .push(u8::try_from(channels.len()).expect("a few channels"));
        for channel in channels {
            self.0.extend_from_slice(&channel.to_be_bytes());
        }
    }

    fn usec(&mut self) {
        self.0.push(TAG_USEC);
        self.0.extend_from_slice(&0_u64.to_be_bytes());
    }

    fn empty_proplist(&mut self) {
        self.0.push(TAG_PROPLIST);
        self.null();
    }

    /// The front of one source's description, up to its mute: what every
    /// version states in the same order.
    fn source(&mut self, index: u32, name: &str, description: &str) {
        let volume = NORMAL_VOLUME;
        self.u32(index);
        self.string(name);
        self.string(description);
        self.stereo();
        self.u32(INVALID_INDEX);
        self.cvolume(&[volume, volume]);
        self.boolean(false);
    }
}

/// A command's arguments, read in order. A client that sends something else
/// is a test failing, so this panics rather than refusing.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, count: usize) -> &[u8] {
        let (taken, rest) = self.0.split_at(count);
        self.0 = rest;
        taken
    }

    fn u32(&mut self) -> u32 {
        assert_eq!(
            self.take(1),
            [TAG_U32],
            "a sound client sent no number where one belongs"
        );
        u32::from_be_bytes(self.take(4).try_into().expect("four bytes"))
    }

    fn string(&mut self) -> Option<String> {
        match self.take(1)[0] {
            TAG_STRING_NULL => None,
            TAG_STRING => {
                let end = self
                    .0
                    .iter()
                    .position(|byte| *byte == 0)
                    .expect("a whole string");
                let text = String::from_utf8(self.take(end).to_vec()).expect("text");
                self.take(1);
                Some(text)
            }
            other => panic!(
                "a sound client sent {:?} where a string belongs",
                char::from(other)
            ),
        }
    }
}
