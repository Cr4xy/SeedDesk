//! Default-input microphone capture in 48 kHz 16-bit stereo (`Microphone` capped in memory;
//! `Stream` unbounded block-by-block). Pins the input chosen at start—never migrating if unplugged,
//! ending instead—and opens a visible server capture stream.
use super::{
    connection::Closer,
    protocol::{self, COMMAND_GET_SERVER_INFO, COMMAND_GET_SOURCE_INFO_LIST},
    recording::Recording,
    wire::{Payload, Reader},
    Client, Connection,
};
use std::{
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread::JoinHandle,
    time::Duration,
};

#[derive(Debug)]
pub enum Refusal {
    /// The server names no default input, or only a speaker's monitor.
    NoMicrophone,
    Failed(io::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Captured {
    /// Captured 48 kHz 16-bit little-endian stereo PCM frames.
    pub bytes: Vec<u8>,
    /// Whether capture stopped automatically because it reached its
    /// `most_bytes` ceiling.
    pub limit_reached: bool,
}

#[derive(Default)]
struct Shared {
    stopped: AtomicBool,
    limit_reached: AtomicBool,
    closer: Mutex<Option<Closer>>,
    /// The microphone's blocks are arriving. Written while the closer is held.
    streaming: AtomicBool,
}

impl Shared {
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(closer) = self
            .closer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            // What was said before the stop and has arrived is still read; a
            // question not answered yet is given up at once.
            if self.streaming.load(Ordering::Acquire) {
                closer.finish();
            } else {
                closer.close();
            }
        }
    }

    fn stream(&self) {
        let _held = self.closer.lock().unwrap_or_else(PoisonError::into_inner);
        self.streaming.store(true, Ordering::Release);
    }
}

/// The most that is read after a stop, in bytes: what a server holds back for
/// a program that is slow to take it. One that keeps sending is not heard out.
const AFTER_STOP: usize = 4 * 48_000 * 4;
/// How many reads in a row may bring nothing after a stop before that is all.
const QUIET_READS: usize = 2;

/// Drop the duplicated socket handle as soon as capture ends so the sound
/// server observes stream closure immediately.
fn close(shared: &Shared) {
    if let Some(closer) = shared
        .closer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        closer.close();
    }
}

pub struct Microphone {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<Result<Vec<u8>, Refusal>>>,
}

impl Microphone {
    /// Starts recording the default input on a worker thread under stream `name`, keeping at most
    /// `most_bytes` of PCM and closing the stream immediately when that ceiling is reached so the
    /// microphone is not held open.
    #[must_use]
    pub fn record(socket: PathBuf, client: Client, name: &'static str, most_bytes: usize) -> Self {
        Self::spawn(socket, client, name, most_bytes, None)
    }

    /// Start recording like [`Microphone::record`], invoking `on_limit` once
    /// after closing the capture stream if the recording reaches `most_bytes`
    /// before being stopped.
    #[must_use]
    pub fn record_with_limit(
        socket: PathBuf,
        client: Client,
        name: &'static str,
        most_bytes: usize,
        on_limit: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self::spawn(socket, client, name, most_bytes, Some(Box::new(on_limit)))
    }

    fn spawn(
        socket: PathBuf,
        client: Client,
        name: &'static str,
        most_bytes: usize,
        on_limit: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        let handle = std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || capture(&worker, &socket, &client, name, most_bytes, on_limit))
            .ok();
        Self {
            shared,
            worker: handle,
        }
    }

    /// Stops recording and returns captured 48 kHz 16-bit little-endian stereo frames.
    /// # Errors: When no microphone could be recorded, or the server failed before a stop was
    /// requested.
    pub fn finish(self) -> Result<Vec<u8>, Refusal> {
        self.finish_captured().map(|captured| captured.bytes)
    }

    /// Stops recording and returns captured 48 kHz 16-bit LE stereo frames plus whether
    /// `most_bytes` stopped capture.
    /// # Errors: When no microphone could be recorded, or the server failed before a stop was
    /// requested.
    pub fn finish_captured(mut self) -> Result<Captured, Refusal> {
        self.stop();
        let bytes = match self.worker.take() {
            Some(worker) => worker.join().unwrap_or_else(|_| {
                Err(Refusal::Failed(io::Error::other(
                    "the microphone reader stopped badly",
                )))
            }),
            None => Err(Refusal::Failed(io::Error::other(
                "the microphone reader could not be started",
            ))),
        }?;
        Ok(Captured {
            bytes,
            limit_reached: self.shared.limit_reached.load(Ordering::Acquire),
        })
    }

    fn stop(&self) {
        self.shared.stop();
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture(
    shared: &Shared,
    socket: &std::path::Path,
    client: &Client,
    name: &str,
    most_bytes: usize,
    on_limit: Option<Box<dyn FnOnce() + Send>>,
) -> Result<Vec<u8>, Refusal> {
    let result = capture_stream(shared, socket, client, name, most_bytes);
    // Even before `finish` runs.
    close(shared);
    match result {
        Ok((captured, reached_limit)) => {
            if reached_limit {
                shared.limit_reached.store(true, Ordering::Release);
                if !shared.stopped.load(Ordering::Acquire) {
                    if let Some(on_limit) = on_limit {
                        on_limit();
                    }
                }
            }
            Ok(captured)
        }
        Err(refusal) => Err(refusal),
    }
}

fn capture_stream(
    shared: &Shared,
    socket: &std::path::Path,
    client: &Client,
    name: &str,
    most_bytes: usize,
) -> Result<(Vec<u8>, bool), Refusal> {
    let mut captured = Vec::new();
    let end = read_blocks(shared, socket, client, name, &mut |samples| {
        let room = most_bytes.saturating_sub(captured.len());
        captured.extend_from_slice(&samples[..samples.len().min(room)]);
        if captured.len() >= most_bytes {
            Taken::Enough
        } else {
            Taken::More
        }
    });
    match end {
        End::Stopped => Ok((captured, false)),
        End::Enough => Ok((captured, true)),
        End::Refused(refusal) => Err(refusal),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    More,
    Enough,
}

#[derive(Debug)]
pub enum End {
    /// It was stopped ([`Stream::stop`], or the [`Stream`] was dropped).
    Stopped,
    Enough,
    Refused(Refusal),
}

/// One recording of the default microphone handed on as it arrives, from
/// [`Stream::record`] until [`Stream::stop`]. Nothing of it is kept here, so
/// it may go on for hours.
pub struct Stream {
    shared: Arc<Shared>,
}

impl Stream {
    /// Records the default input on a worker thread as stream `name`, passing 48 kHz 16-bit LE
    /// stereo blocks to `take` and calling `ended` once on that thread after the stream closes.
    /// # Errors: When the worker thread could not be started (`ended` is not called).
    pub fn record(
        socket: PathBuf,
        client: Client,
        name: &'static str,
        mut take: impl FnMut(&[u8]) -> Taken + Send + 'static,
        ended: impl FnOnce(End) + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                let end = read_blocks(&worker, &socket, &client, name, &mut take);
                close(&worker);
                ended(end);
            })?;
        Ok(Self { shared })
    }

    /// End the recording now. Nothing waits: `ended` is called once the
    /// stream is closed.
    pub fn stop(&self) {
        self.shared.stop();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Stream").finish_non_exhaustive()
    }
}

fn read_blocks(
    shared: &Shared,
    socket: &std::path::Path,
    client: &Client,
    name: &str,
    take: &mut dyn FnMut(&[u8]) -> Taken,
) -> End {
    let mut recording = match open(shared, socket, client, name) {
        Ok(Some(recording)) => recording,
        Ok(None) => return End::Stopped,
        // Closing the socket is how a stop reaches a question the server has
        // not answered yet, too.
        Err(_) if shared.stopped.load(Ordering::Acquire) => return End::Stopped,
        Err(refusal) => return End::Refused(refusal),
    };
    shared.stream();
    while !shared.stopped.load(Ordering::Acquire) {
        match recording.read_samples() {
            Ok(Some(samples)) => {
                if take(&samples) == Taken::Enough {
                    return End::Enough;
                }
            }
            Ok(None) => {}
            // Ending the connection is how a stop reaches a blocked read, and
            // everything sent before that has been read.
            Err(_) if shared.stopped.load(Ordering::Acquire) => return End::Stopped,
            Err(error) => return End::Refused(Refusal::Failed(error)),
        }
    }
    let mut left = AFTER_STOP;
    let mut quiet = 0;
    while left > 0 && quiet < QUIET_READS {
        match recording.read_samples() {
            Ok(Some(samples)) => {
                quiet = 0;
                left = left.saturating_sub(samples.len());
                if take(&samples) == Taken::Enough {
                    return End::Enough;
                }
            }
            Ok(None) => quiet += 1,
            Err(_) => break,
        }
    }
    End::Stopped
}

/// The default microphone's stream, or nothing when it was stopped before
/// there was one.
fn open(
    shared: &Shared,
    socket: &std::path::Path,
    client: &Client,
    name: &str,
) -> Result<Option<Recording>, Refusal> {
    let mut connection = Connection::open(
        socket,
        client,
        protocol::PLAYBACK_VERSION,
        Duration::from_millis(100),
    )
    .map_err(Refusal::Failed)?;
    {
        let mut closer = shared.closer.lock().unwrap_or_else(PoisonError::into_inner);
        *closer = Some(connection.closer().map_err(Refusal::Failed)?);
        if shared.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
    }
    let source = default_microphone(&mut connection)?;
    Recording::create_named(connection, source.as_bytes(), name, "production")
        .map(Some)
        .map_err(Refusal::Failed)
}

/// The name of the server's default input, when it is a microphone rather
/// than the monitor of something playing.
fn default_microphone(connection: &mut Connection) -> Result<String, Refusal> {
    let tag = connection
        .request(COMMAND_GET_SERVER_INFO, &Payload::new())
        .map_err(Refusal::Failed)?;
    let reply = connection.await_answer(tag).map_err(Refusal::Failed)?;
    let server = protocol::read_server(&mut Reader::over(&reply.payload))
        .map_err(|error| Refusal::Failed(io::Error::other(error.to_string())))?;
    let name = server.default_source.ok_or(Refusal::NoMicrophone)?;
    let tag = connection
        .request(COMMAND_GET_SOURCE_INFO_LIST, &Payload::new())
        .map_err(Refusal::Failed)?;
    let reply = connection.await_answer(tag).map_err(Refusal::Failed)?;
    let sources = protocol::read_list(&reply.payload, connection.version(), protocol::read_source)
        .map_err(|error| Refusal::Failed(io::Error::other(error.to_string())))?;
    match sources.iter().find(|source| source.name == name) {
        Some(source) if !source.is_monitor() => Ok(name),
        _ => Err(Refusal::NoMicrophone),
    }
}

#[cfg(test)]
#[path = "microphone_tests.rs"]
mod tests;
