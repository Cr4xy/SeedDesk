//! A bounded first-packet witness, present only in fault and native test builds.
//!
//! FFmpeg alone inherits the stats writer. The observer keeps draining after its
//! one publication, and its owner can wake and join it without packet progress.

use super::*;
use seeddesk::process_facts::{self, ProcessReference};
use serde::{Deserialize, Serialize};

const MAX_PACKET_LINE: usize = 96;
const MAX_RECEIPT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn at(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    ordinal: u64,
    pts: i64,
    bytes: u64,
}

#[derive(Serialize)]
struct Receipt<'a> {
    version: u32,
    session: &'a Option<String>,
    recorder: ProcessReference,
    encoder: ProcessReference,
    video: FileIdentity,
    stats: FileIdentity,
    receipt: FileIdentity,
    result: PacketResult,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum PacketResult {
    Encoded { packet: Packet },
    Unavailable { reason: &'static str },
}

struct Binding {
    session: Option<String>,
    recorder: ProcessReference,
    encoder: ProcessReference,
    video: FileIdentity,
    stats: FileIdentity,
}

/// Owns all descriptors before there is a child. In particular, dropping a
/// failed spawn closes the only stats writer; its receipt stays in unfinished.
pub(super) struct Pending {
    reader: File,
    writer: File,
    wake_reader: File,
    wake_writer: File,
    receipt: CaptureScratch,
    video: FileIdentity,
    stats: FileIdentity,
}

impl Pending {
    /// The receipt is `video`'s companion `receipt`, one name for each
    /// encoder a recording starts.
    pub(super) fn new(video: &CaptureScratch, receipt: &str) -> Result<Self> {
        Self::prepare(&video.file, video.companion(receipt)?)
    }

    fn prepare(video: &File, receipt: CaptureScratch) -> Result<Self> {
        let (reader, writer) = pipe()?;
        let (wake_reader, wake_writer) = pipe()?;
        let stats = FileIdentity::of(&writer)?;
        Ok(Self {
            reader,
            writer,
            wake_reader,
            wake_writer,
            receipt,
            video: FileIdentity::of(video)?,
            stats,
        })
    }

    pub(super) fn configure<'a>(&'a self, command: &mut ChildCommand<'a>) {
        command
            .arg("-stats_enc_post:v:0")
            .arg(ChildValue::path(Slot::ENCODER_STATISTICS))
            .args(["-stats_enc_post_fmt:v:0", "{n} {pts} {size}"]);
        self.inherit_writer(command);
    }

    /// Only the encoder's launch hands the writer over, so no unrelated
    /// subprocess inherits it. Pending retains it through spawn.
    fn inherit_writer<'a>(&'a self, command: &mut ChildCommand<'a>) {
        command.inherit(self.writer.as_fd(), Slot::ENCODER_STATISTICS);
    }

    /// Retain the unreaped Child throughout observation. Admission failure
    /// retires it before removing this pending receipt. `video` is the slot
    /// the encoder's launch handed the video over at.
    pub(super) fn attach(self, mut child: Child, video: Slot) -> Result<Encoder> {
        let stats = self.stats;
        // No parent writer may survive spawn, including on an admission error.
        drop(self.writer);
        let admitted = (|| {
            let recorder = live_reference(std::process::id())?;
            let encoder = live_reference(child.id())?;
            let child_fd =
                |slot: Slot| PathBuf::from(format!("/proc/{}/fd/{}", child.id(), slot.number()));
            anyhow::ensure!(
                FileIdentity::at(&child_fd(video))? == self.video
                    && FileIdentity::at(&child_fd(Slot::ENCODER_STATISTICS))? == stats,
                "the encoder did not inherit the observed descriptors"
            );
            anyhow::ensure!(
                live_reference(child.id())? == encoder,
                "the encoder birth changed during admission"
            );
            let session = env::var(seeddesk::diagnostics::RUN_ID_ENV)
                .ok()
                .filter(|value| uuid::Uuid::parse_str(value).is_ok());
            let binding = Binding {
                session,
                recorder,
                encoder,
                video: self.video,
                stats,
            };
            let receipt_writer = self.receipt.file.try_clone()?;
            thread::Builder::new()
                .name("seeddesk-encoder-observation".to_owned())
                .spawn(move || drain(self.reader, self.wake_reader, receipt_writer, binding))
                .context("start the encoder packet observer")
        })();
        match admitted {
            Ok(worker) => Ok(Encoder {
                child,
                observation: Observation {
                    wake: self.wake_writer,
                    worker: Some(worker),
                    _receipt: self.receipt,
                },
            }),
            Err(error) => {
                // Receipt custody outlives the failed child's entire lifetime.
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}

/// Fault-build ownership also covers early returns after spawn. Retire the
/// encoder before waking the reader or removing its receipt.
pub(super) struct Encoder {
    child: Child,
    observation: Observation,
}

impl std::ops::Deref for Encoder {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for Encoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Encoder {
    pub(super) fn finish_observation(&mut self) -> Result<()> {
        self.observation.finish(false)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Observation {
    wake: File,
    worker: Option<thread::JoinHandle<Result<()>>>,
    _receipt: CaptureScratch,
}

impl Observation {
    /// Called after waiting for the exact encoder. A wake also permits the
    /// cancellation path to join while an encoder has not written any packet.
    fn finish(&mut self, cancelled: bool) -> Result<()> {
        let Some(worker) = self.worker.take() else {
            bail!("the encoder observer was already retired");
        };
        let wake = if cancelled {
            self.wake.write_all(&[1])
        } else {
            Ok(())
        };
        let result = worker
            .join()
            .map_err(|_| anyhow::anyhow!("the encoder observer panicked"))?;
        // A reader which already reached EOF has closed its wake descriptor.
        if let Err(error) = wake {
            if error.kind() != io::ErrorKind::BrokenPipe {
                return Err(error).context("wake the encoder observer");
            }
        }
        result
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.finish(true);
        }
    }
}

fn live_reference(pid: u32) -> Result<ProcessReference> {
    process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)?
        .filter(|reference| reference.start_ticks > 0)
        .context("the observed process birth is unavailable")
}

fn pipe() -> io::Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: fds has room for both fresh descriptors, owned here on success.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned these new, exclusively owned descriptors.
    let (reader, writer) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    // Only the read end is nonblocking. FFmpeg retains its ordinary writes.
    // SAFETY: reader remains open across both calls.
    let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer))
}

fn packet(line: &[u8]) -> Result<Packet> {
    anyhow::ensure!(line.len() <= MAX_PACKET_LINE, "packet receipt is oversized");
    let text = std::str::from_utf8(line)?;
    let mut fields = text.split_ascii_whitespace();
    let ordinal = fields
        .next()
        .context("packet ordinal is missing")?
        .parse()?;
    let pts = fields
        .next()
        .context("packet timestamp is missing")?
        .parse()?;
    let bytes = fields.next().context("packet length is missing")?.parse()?;
    anyhow::ensure!(fields.next().is_none(), "packet receipt has extra fields");
    Ok(Packet {
        ordinal,
        pts,
        bytes,
    })
}

fn publish(file: &mut File, binding: &Binding, result: PacketResult) -> Result<()> {
    let mut bytes = serde_json::to_vec(&Receipt {
        version: 1,
        session: &binding.session,
        recorder: binding.recorder,
        encoder: binding.encoder,
        video: binding.video,
        stats: binding.stats,
        receipt: FileIdentity::of(file)?,
        result,
    })?;
    bytes.push(b'\n');
    anyhow::ensure!(bytes.len() <= MAX_RECEIPT, "packet receipt is oversized");
    // One fixed publication, no per-packet filesystem output or fsync.
    file.write_all(&bytes)?;
    Ok(())
}

fn drain(mut reader: File, mut wake: File, mut receipt: File, binding: Binding) -> Result<()> {
    let mut line = Vec::with_capacity(MAX_PACKET_LINE);
    let mut published = false;
    let mut failure = None;
    let mut buffer = [0; 4096];
    loop {
        // Check cancellation every read so continuous child output cannot starve owner cancel.
        match wake.read(&mut [0]) {
            Ok(_) => bail!("the encoder observer was cancelled"),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error).context("read encoder observer cancellation"),
        }
        match reader.read(&mut buffer) {
            Ok(0) => {
                if let Some(error) = failure {
                    return Err(error);
                }
                if !line.is_empty() || !published {
                    publish(
                        &mut receipt,
                        &binding,
                        PacketResult::Unavailable {
                            reason: if line.is_empty() {
                                "no_packet"
                            } else {
                                "partial_packet"
                            },
                        },
                    )?;
                    bail!("the encoder left no complete positive packet receipt");
                }
                return Ok(());
            }
            Ok(count) => {
                if published || failure.is_some() {
                    continue;
                }
                for byte in &buffer[..count] {
                    if *byte == b'\n' {
                        match packet(&line) {
                            Ok(packet) if packet.bytes > 0 => {
                                let result = publish(
                                    &mut receipt,
                                    &binding,
                                    PacketResult::Encoded { packet },
                                );
                                #[cfg(all(test, feature = "harness-clock"))]
                                let result =
                                    result.and_then(|()| native_tests::encoded_packet(&line));
                                match result {
                                    Ok(()) => published = true,
                                    Err(error) => failure = Some(error),
                                }
                            }
                            Ok(_) => {}
                            Err(error) => {
                                let _ = publish(
                                    &mut receipt,
                                    &binding,
                                    PacketResult::Unavailable {
                                        reason: "invalid_packet",
                                    },
                                );
                                failure = Some(error);
                            }
                        }
                        line.clear();
                        if published || failure.is_some() {
                            break;
                        }
                    } else if line.len() < MAX_PACKET_LINE {
                        line.push(*byte);
                    } else {
                        let _ = publish(
                            &mut receipt,
                            &binding,
                            PacketResult::Unavailable {
                                reason: "oversized_packet",
                            },
                        );
                        failure = Some(anyhow::anyhow!("packet receipt is oversized"));
                        line.clear();
                        break;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [
                    libc::pollfd {
                        fd: reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: both descriptors remain open and fds has two entries.
                if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error).context("wait for an encoder packet or cancellation");
                    }
                }
                anyhow::ensure!(
                    fds[0].revents & (libc::POLLNVAL | libc::POLLERR) == 0,
                    "the encoder packet descriptor became unavailable"
                );
            }
            Err(error) => return Err(error).context("read the encoder packet observer"),
        }
    }
}

#[cfg(test)]
#[path = "encoder_observation_tests.rs"]
mod tests;
