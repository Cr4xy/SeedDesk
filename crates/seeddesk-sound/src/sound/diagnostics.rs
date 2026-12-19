//! Explicit sound setup tests. Levels come from captured PCM; a short output
//! test targets one reported channel. Neither test changes device gain.
use super::{
    connection::Closer,
    protocol::{self, DeviceInfo},
    recording::Recording,
    wire::{Payload, Reader},
    Channels, Client, Connection, DeviceKind, Playback, StreamSpec,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::Duration,
};

/// An exact device in one server's description, never a default-device alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub cookie: u32,
    pub index: u32,
    pub name: String,
}
impl Device {
    pub(crate) fn validate(
        &self,
        connection: &mut Connection,
        kind: DeviceKind,
    ) -> io::Result<DeviceInfo> {
        if server_cookie(connection)? != self.cookie {
            return Err(stale());
        }
        let command = match kind {
            DeviceKind::Input => protocol::COMMAND_GET_SOURCE_INFO_LIST,
            DeviceKind::Output => protocol::COMMAND_GET_SINK_INFO_LIST,
        };
        let tag = connection.request(command, &Payload::new())?;
        let reply = connection.await_answer(tag)?;
        let read = match kind {
            DeviceKind::Input => protocol::read_source,
            DeviceKind::Output => protocol::read_sink,
        };
        protocol::read_list(&reply.payload, connection.version(), read)?
            .into_iter()
            .find(|device| device.index == self.index && device.name == self.name)
            .ok_or_else(stale)
    }
}
pub(crate) fn stale() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "That sound device is no longer available. Choose it again.",
    )
}
/// The native server cookie follows its ordinary visible description fields.
pub fn server_cookie(connection: &mut Connection) -> io::Result<u32> {
    let tag = connection.request(protocol::COMMAND_GET_SERVER_INFO, &Payload::new())?;
    let reply = connection.await_answer(tag)?;
    let mut reader = Reader::over(&reply.payload);
    protocol::read_server(&mut reader)?;
    Ok(reader.u32()?)
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signal {
    pub peak: f32,
    pub rms: f32,
    pub frames: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Signal(Signal),
    Finished,
    Failed(String),
}
#[derive(Default)]
struct Shared {
    stopped: AtomicBool,
    closer: Mutex<Option<Closer>>,
}
impl Shared {
    fn install(&self, connection: &Connection) -> io::Result<()> {
        let mut closer = self.closer.lock().unwrap_or_else(PoisonError::into_inner);
        *closer = Some(connection.closer()?);
        if self.stopped.load(Ordering::Acquire) {
            closer.as_ref().unwrap().close();
        }
        Ok(())
    }
}
/// Dropping or stopping closes the socket immediately. Its worker finishes
/// cleanup without joining on the window thread. No stream reconnects.
pub struct Test {
    shared: Arc<Shared>,
}
impl Test {
    pub fn microphone(
        socket: PathBuf,
        device: Device,
        updates: impl Fn(Update) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start(
            move |shared, updates| {
                let mut connection = open(&socket)?;
                shared.install(&connection)?;
                let source = device.validate(&mut connection, DeviceKind::Input)?;
                if source.is_monitor() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Choose a microphone input to test.",
                    ));
                }
                let mut recording = Recording::create_named(
                    connection,
                    source.name.as_bytes(),
                    "Microphone test",
                    "test",
                )?;
                let mut meter = Meter::default();
                while !shared.stopped.load(Ordering::Acquire) {
                    if let Some(samples) = recording.read_samples()? {
                        if let Some(signal) = meter.push(&samples)? {
                            updates(Update::Signal(signal));
                        }
                    }
                }
                Ok(())
            },
            updates,
        )
    }
    pub fn speaker(
        socket: PathBuf,
        device: Device,
        position: u8,
        updates: impl Fn(Update) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start(
            move |shared, _| {
                let mut connection = open(&socket)?;
                shared.install(&connection)?;
                let output = device.validate(&mut connection, DeviceKind::Output)?;
                if !output.channel_map.contains(&position) {
                    return Err(stale());
                }
                let spec = StreamSpec {
                    rate: 48_000,
                    channels: Channels::Mono,
                    buffer: Duration::from_millis(60),
                    block: Duration::from_millis(20),
                    prebuffered: true,
                    name: "Speaker test",
                    role: Some("event"),
                };
                let mut playback =
                    Playback::create_targeted(connection, &spec, output.index, &[position])?;
                let samples = tone();
                let mut written = 0;
                while written < samples.len() && !shared.stopped.load(Ordering::Acquire) {
                    let size = playback
                        .wanted()
                        .min(samples.len() - written)
                        .min(16 * 1024);
                    if size > 0 {
                        playback.write(&samples[written..written + size])?;
                        written += size;
                    } else {
                        playback.listen()?;
                    }
                }
                if !shared.stopped.load(Ordering::Acquire) {
                    playback.drain()?;
                }
                Ok(())
            },
            updates,
        )
    }
    fn start(
        work: impl FnOnce(&Shared, &dyn Fn(Update)) -> io::Result<()> + Send + 'static,
        updates: impl Fn(Update) + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("sound-test".into())
            .spawn(move || {
                if worker.stopped.load(Ordering::Acquire) {
                    return;
                }
                let result = work(&worker, &updates);
                if let Some(closer) = worker
                    .closer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    closer.close();
                }
                if !worker.stopped.load(Ordering::Acquire) {
                    updates(match result {
                        Ok(()) => Update::Finished,
                        Err(error) => Update::Failed(error.to_string()),
                    });
                }
            })?;
        Ok(Self { shared })
    }
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(closer) = self
            .shared
            .closer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            closer.close();
        }
    }
}
impl Drop for Test {
    fn drop(&mut self) {
        self.stop();
    }
}
fn open(socket: &Path) -> io::Result<Connection> {
    Connection::open(
        socket,
        &Client {
            name: "Sound settings test",
            id: "org.seeddesk.Settings.SoundTest",
            icon: None,
        },
        protocol::PLAYBACK_VERSION,
        Duration::from_millis(100),
    )
}
#[derive(Default)]
struct Meter {
    peak: f32,
    squares: f64,
    samples: u64,
}
impl Meter {
    fn push(&mut self, pcm: &[u8]) -> io::Result<Option<Signal>> {
        if !pcm.len().is_multiple_of(4) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The microphone supplied incomplete samples.",
            ));
        }
        for sample in pcm.as_chunks::<2>().0 {
            let value = super::pcm::from_sixteen(i16::from_le_bytes([sample[0], sample[1]]));
            self.peak = self.peak.max(value.abs());
            self.squares += f64::from(value).powi(2);
            self.samples += 1;
        }
        // Stereo48k, at most ten updates a second. Silence still consists of
        // real captured zero samples, never a configured-volume proxy.
        if self.samples < 9_600 {
            return Ok(None);
        }
        let result = Signal {
            peak: self.peak,
            rms: (self.squares / self.samples as f64).sqrt() as f32,
            frames: self.samples / 2,
        };
        *self = Self::default();
        Ok(Some(result))
    }
}
fn tone() -> Vec<u8> {
    let frames = 24_000;
    (0..frames)
        .flat_map(|at| {
            let envelope = (at as f64 / 480.0)
                .min((frames - at) as f64 / 480.0)
                .min(1.0);
            super::pcm::sixteen(
                0.15 * envelope * (std::f64::consts::TAU * 440.0 * at as f64 / 48_000.0).sin(),
            )
            .to_le_bytes()
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stopping_before_or_after_socket_install_shuts_the_connection_down() {
        use std::io::Read;
        for stopped_before in [false, true] {
            let (connection, mut server) = super::super::connection::tests::opened(35, 35);
            super::super::connection::tests::written(&mut server);
            let shared = Arc::new(Shared::default());
            if stopped_before {
                shared.stopped.store(true, Ordering::Release);
            }
            shared.install(&connection).unwrap();
            drop(Test { shared });
            assert_eq!(server.read(&mut [0; 1]).unwrap(), 0);
        }
    }

    #[test]
    fn a_changed_server_cookie_refuses_the_old_device_before_source_lookup() {
        use std::io::Write;
        let (mut connection, mut server) = super::super::connection::tests::opened(35, 35);
        let mut description = Payload::new();
        for text in ["pulse", "17", "user", "host"] {
            description.string(text);
        }
        description.sample_spec(super::super::wire::SampleSpec {
            format: 3,
            channels: 2,
            rate: 48000,
        });
        description.string("output");
        description.string("source");
        description.u32(2);
        server
            .write_all(&super::super::connection::tests::server_packet(
                protocol::COMMAND_REPLY,
                2,
                &description,
            ))
            .unwrap();
        let old = Device {
            cookie: 1,
            index: 0,
            name: "source".into(),
        };
        assert_eq!(
            old.validate(&mut connection, DeviceKind::Input)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let requests = super::super::connection::tests::written(&mut server);
        assert!(!requests
            .iter()
            .any(|(command, _, _)| *command == protocol::COMMAND_GET_SOURCE_INFO_LIST));
    }
    #[test]
    fn meter_reports_captured_signal_and_silence_without_a_volume_setting() {
        let mut meter = Meter::default();
        assert!(meter.push(&[0; 9600]).unwrap().is_none());
        assert_eq!(
            meter.push(&[0; 9600]).unwrap().unwrap(),
            Signal {
                peak: 0.0,
                rms: 0.0,
                frames: 4800
            }
        );
        let samples = [i16::MIN.to_le_bytes(), 0_i16.to_le_bytes()]
            .concat()
            .repeat(4800);
        let signal = meter.push(&samples).unwrap().unwrap();
        assert_eq!(signal.peak, 1.0);
        assert!((signal.rms - 0.5_f32.sqrt()).abs() < 1e-6);
        assert!(meter.push(&[0; 3]).is_err());
    }
    #[test]
    fn output_tone_is_finite_faded_and_below_full_scale() {
        let sound = tone();
        assert_eq!(sound.len(), 48_000);
        assert_eq!(&sound[..2], &[0; 2]);
        assert!(sound
            .as_chunks::<2>()
            .0
            .iter()
            .all(|s| i16::from_le_bytes(*s).unsigned_abs() <= 4916));
    }
}
