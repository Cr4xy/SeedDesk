//! A sound server with one microphone, for the tests of programs that record
//! it: real native-protocol conversations over a socket of its own, and
//! samples exactly when the test sends them.

use super::{
    protocol::{self, COMMAND_REPLY},
    recording::RATE,
    wire::{header, Payload, SampleSpec, HEADER_BYTES, INVALID_INDEX, NORMAL_VOLUME},
};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Has {
    Microphone,
    Nothing,
    OnlyAMonitor,
}

/// The server. Dropping it ends it and removes its socket.
pub struct FakeMicrophone {
    directory: PathBuf,
    socket: PathBuf,
    opened: mpsc::Receiver<UnixStream>,
    refused: mpsc::Receiver<()>,
    ended: Arc<AtomicBool>,
    recording: Option<UnixStream>,
}

impl FakeMicrophone {
    #[must_use]
    pub fn start() -> Self {
        Self::with(Has::Microphone)
    }

    #[must_use]
    pub fn without_one() -> Self {
        Self::with(Has::Nothing)
    }

    #[must_use]
    pub fn only_a_monitor() -> Self {
        Self::with(Has::OnlyAMonitor)
    }

    fn with(has: Has) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (directory, listener) = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let directory =
                std::env::temp_dir().join(format!("sd-fake-mic-{}-{sequence}", std::process::id()));
            match std::fs::create_dir(&directory) {
                Ok(()) => {
                    let listener = UnixListener::bind(directory.join("s"))
                        .expect("bind the fake microphone's socket");
                    break (directory, listener);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("make the fake microphone's directory: {error}"),
            }
        };
        let socket = directory.join("s");
        let (send, opened) = mpsc::channel();
        let (send_refused, refused) = mpsc::channel();
        let ended = Arc::new(AtomicBool::new(false));
        let ending = Arc::clone(&ended);
        std::thread::Builder::new()
            .name("fake-microphone".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if ending.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(mut stream) = stream else { return };
                    match converse(&mut stream, has) {
                        // A client that leaves before it records is nobody.
                        Ok(true) => {
                            let _ = send.send(stream);
                        }
                        Ok(false) => {
                            let _ = send_refused.send(());
                        }
                        Err(_) => {}
                    }
                }
            })
            .expect("start the fake microphone");
        Self {
            directory,
            socket,
            opened,
            refused,
            ended,
            recording: None,
        }
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn wait_until_recorded(&mut self) {
        self.recording = Some(self.opened.recv().expect("a program records"));
    }

    pub fn wait_until_refused(&mut self) {
        self.refused.recv().expect("a program asks for one");
    }

    /// Whether any program has opened a recording since the last was waited
    /// for.
    pub fn is_recorded(&mut self) -> bool {
        self.opened.try_recv().is_ok()
    }

    /// Send `samples` (whole 16-bit stereo frames) to the active recording.
    pub fn say(&mut self, samples: &[u8]) {
        let stream = self.recording.as_mut().expect("somebody records");
        stream
            .write_all(&header(samples.len(), 4))
            .and_then(|()| stream.write_all(samples))
            .expect("the samples are taken");
    }

    pub fn go_away(&mut self) {
        let stream = self.recording.take().expect("somebody records");
        stream
            .shutdown(std::net::Shutdown::Both)
            .expect("the recording ends");
    }

    pub fn wait_until_closed(&mut self) {
        let mut stream = self.recording.take().expect("somebody records");
        let mut drain = [0u8; 256];
        while matches!(stream.read(&mut drain), Ok(read) if read > 0) {}
    }
}

impl Drop for FakeMicrophone {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Release);
        // The listener's wait ends with one last connection.
        let _ = UnixStream::connect(&self.socket);
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn read_request(stream: &mut UnixStream) -> std::io::Result<()> {
    let mut head = [0u8; HEADER_BYTES];
    stream.read_exact(&mut head)?;
    let length = u32::from_be_bytes(head[..4].try_into().expect("four bytes")) as usize;
    stream.read_exact(&mut vec![0u8; length])
}

fn reply(tag: u32, body: &Payload) -> Vec<u8> {
    let mut packet = Payload::new();
    packet.u32(COMMAND_REPLY);
    packet.u32(tag);
    packet.append(body);
    packet.framed()
}

const SPEC: SampleSpec = SampleSpec {
    format: 3,
    channels: 2,
    rate: RATE,
};

/// Everything a program asks before its samples arrive, in order. Answers
/// whether it opened a recording.
fn converse(stream: &mut UnixStream, has: Has) -> std::io::Result<bool> {
    read_request(stream)?;
    let mut version = Payload::new();
    version.u32(protocol::PLAYBACK_VERSION);
    stream.write_all(&reply(0, &version))?;

    read_request(stream)?;
    stream.write_all(&reply(1, &Payload::new()))?;

    read_request(stream)?;
    let mut server = Payload::new();
    server.string("fake");
    server.string("1.0");
    server.string("tester");
    server.string("host");
    server.sample_spec(SPEC);
    server.string("sink0");
    if has == Has::Nothing {
        server.no_string();
    } else {
        server.string("mic0");
    }
    server.u32(0);
    stream.write_all(&reply(2, &server))?;
    if has == Has::Nothing {
        return Ok(false);
    }

    read_request(stream)?;
    let mut source = Payload::new();
    source.u32(1);
    source.string("mic0");
    source.string("Test Microphone");
    source.sample_spec(SPEC);
    source.channel_map(&[1, 2]);
    source.u32(0);
    source.cvolume(&[NORMAL_VOLUME; 2]);
    source.boolean(false);
    if has == Has::OnlyAMonitor {
        source.u32(3);
        source.string("sink0");
    } else {
        source.u32(INVALID_INDEX);
        source.no_string();
    }
    source.usec(0);
    source.string("fake");
    source.u32(0);
    source.open_property_list();
    source.close_property_list();
    source.usec(0);
    source.byte(b'V');
    for byte in NORMAL_VOLUME.to_be_bytes() {
        source.byte(byte);
    }
    source.u32(0);
    source.u32(65_536);
    source.u32(INVALID_INDEX);
    source.u32(0);
    source.no_string();
    source.u8(0);
    stream.write_all(&reply(3, &source))?;
    if has == Has::OnlyAMonitor {
        return Ok(false);
    }

    read_request(stream)?;
    let mut created = Payload::new();
    created.u32(4);
    created.u32(7);
    created.u32(RATE * 4 * 2);
    created.u32(1920);
    created.sample_spec(SPEC);
    created.channel_map(&[1, 2]);
    created.u32(8);
    created.string("mic0");
    created.boolean(false);
    created.usec(10_000);
    created.byte(b'f');
    created.u8(1);
    created.open_property_list();
    created.close_property_list();
    stream.write_all(&reply(4, &created))?;
    Ok(true)
}
