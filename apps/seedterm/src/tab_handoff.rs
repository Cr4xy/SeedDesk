//! Tabs cross SeedTerm processes via one-use sockets in RENDEZVOUS (declared in
//! desktop/cooperation.rs); sender keeps the tab until receipt and retains the shell child +
//! clipboard Loan until reaped. Same-account peers are one principal, so checks guard against
//! broken or version-mismatched peers, not hostile ones.

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use seeddesk_wait::{receive_descriptor, send_descriptor};

use crate::pty::CarriedShell;

/// The directory below the runtime directory that the desktop shares between
/// every SeedTerm it launches. The desktop's cooperation declaration names
/// the same directory and [`SOCKET`].
pub const RENDEZVOUS: &str = "app/seedterm";

pub const SOCKET: &str = "tab.sock";

/// The form a drag offers its handoff in. What it carries is the name of the
/// offer's directory in [`RENDEZVOUS`], nothing else.
pub const HANDOFF_MIME: &str = "application/x-seedterm-tab-handoff";

/// What both ends say first, so that a SeedTerm speaking another version of
/// this exchange is refused at once instead of being misread.
const GREETING: &[u8; 8] = b"SDTERM\x00\x02";

/// The one byte the receiving SeedTerm answers once the tab is its own.
const TAKEN: u8 = b'T';

/// How long either end waits for the other at each step. A SeedTerm that has
/// gone quiet for this long is not going to finish; giving up leaves the tab
/// where it was.
const PATIENCE: Duration = Duration::from_secs(15);

/// Far more than a full scrollback of the widest window comes to.
const MAX_PART_BYTES: u64 = 512 * 1024 * 1024;

/// The longest token naming a carried shell's loan
/// ([`CarriedShell::content`]).
const MAX_CONTENT_BYTES: usize = 128;

/// The longest name an offer's directory has.
const MAX_NAME_BYTES: usize = 48;

#[must_use]
pub fn rendezvous() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty())?;
    let directory = Path::new(&runtime).join(RENDEZVOUS);
    (directory.is_absolute() && directory.is_dir()).then_some(directory)
}

/// Whether `name` is one an offer gives its directory: nothing that could
/// climb out of the shared directory or name another socket.
#[must_use]
pub fn is_offer_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.strip_prefix("tab-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
        })
}

/// Reach [`SOCKET`] in `directory` by a short name, however long the
/// directory's own is: a socket's address has room for only 107 bytes. The
/// directory is held open for the moment it is reached through.
fn within<T>(directory: &Path, reach: impl FnOnce(PathBuf) -> io::Result<T>) -> io::Result<T> {
    use std::os::fd::AsRawFd;
    let held = std::fs::File::open(directory)?;
    // descriptor-path: in-process this process binds or connects through its own held directory at once; no child ever receives the path
    reach(PathBuf::from(format!(
        "/proc/self/fd/{}/{SOCKET}",
        held.as_raw_fd()
    )))
}

/// A one-use socket a carried tab can be fetched from, for as long as its
/// drag lasts. Dropping it takes the socket and its directory away.
#[derive(Debug)]
pub struct Offer {
    directory: PathBuf,
    name: String,
    listener: UnixListener,
}

impl Offer {
    pub fn open(rendezvous: &Path) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        // SeedTerms share one PID namespace, so PID separates instances and NEXT separates this
        // instance's offers; the 16-try loop skips stale directories from recycled PIDs.
        let mut last = None;
        for _ in 0..16 {
            let name = format!(
                "tab-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let directory = rendezvous.join(&name);
            match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            }
            let listener = match within(&directory, UnixListener::bind) {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = std::fs::remove_dir(&directory);
                    return Err(error);
                }
            };
            listener.set_nonblocking(true)?;
            return Ok(Self {
                directory,
                name,
                listener,
            });
        }
        Err(last.unwrap_or_else(|| io::Error::other("no offer directory could be made")))
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn accept(&self) -> io::Result<Option<UnixStream>> {
        match self.listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                Ok(Some(stream))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl AsFd for Offer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.directory.join(SOCKET));
        let _ = std::fs::remove_dir(&self.directory);
    }
}

/// A tab as it travels: its shell's descriptors and state while it has a
/// running shell, and the rest of the tab as bytes ([`crate::app::Tab::carry`]).
pub struct Carried {
    pub shell: Option<CarriedShell>,
    pub tab: Vec<u8>,
}

/// Why the SeedTerm a tab was dropped from would not send it: words for the
/// person, said in the window the tab was dropped on.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

#[must_use]
pub fn refusal(error: &io::Error) -> Option<&str> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Refused>())
        .map(|refused| refused.0.as_str())
}

/// The longest refusal read: one notice's worth.
const MAX_REFUSAL_BYTES: u64 = 1024;

fn greet(stream: &mut UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(GREETING)?;
    let mut greeting = [0; GREETING.len()];
    stream.read_exact(&mut greeting)?;
    if &greeting != GREETING {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the other SeedTerm is a different version",
        ));
    }
    Ok(())
}

pub fn refuse(mut stream: UnixStream, reason: &str) -> io::Result<()> {
    greet(&mut stream)?;
    stream.write_all(&[2])?;
    let reason = &reason.as_bytes()[..reason.len().min(MAX_REFUSAL_BYTES as usize)];
    write_part(&mut stream, reason)
}

fn write_part(stream: &mut UnixStream, part: &[u8]) -> io::Result<()> {
    stream.write_all(&(part.len() as u64).to_le_bytes())?;
    stream.write_all(part)
}

fn read_part(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 8];
    stream.read_exact(&mut length)?;
    let length = u64::from_le_bytes(length);
    if length > MAX_PART_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the carried tab is larger than any tab can be",
        ));
    }
    let mut part = Vec::new();
    part.try_reserve_exact(usize::try_from(length).map_err(io::Error::other)?)
        .map_err(io::Error::other)?;
    Read::by_ref(stream).take(length).read_to_end(&mut part)?;
    if part.len() as u64 != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the carried tab arrived cut short",
        ));
    }
    Ok(part)
}

/// Sends carried and waits for the receiver's ack; returns Ok only once the receiver owns the tab,
/// so any Err means the tab never left.
pub fn send(mut stream: UnixStream, carried: &Carried) -> io::Result<()> {
    greet(&mut stream)?;
    match &carried.shell {
        Some(shell) => {
            stream.write_all(&[1])?;
            send_descriptor(&stream, shell.master.as_fd())?;
            send_descriptor(&stream, shell.process.as_fd())?;
            write_part(&mut stream, &shell.state)?;
            write_part(
                &mut stream,
                shell.content.as_deref().unwrap_or_default().as_bytes(),
            )?;
        }
        None => stream.write_all(&[0])?,
    }
    write_part(&mut stream, &carried.tab)?;
    stream.flush()?;
    let mut answer = [0];
    match stream.read(&mut answer)? {
        1 if answer[0] == TAKEN => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "the other SeedTerm did not take the tab",
        )),
    }
}

/// A tab that has arrived and is not yet this SeedTerm's: until its
/// [`Receipt::taken`], the SeedTerm it came from still has it.
pub struct Arrived {
    pub carried: Carried,
    pub receipt: Receipt,
}

/// The answer the SeedTerm a tab came from is waiting for. Dropping it
/// unanswered tells that SeedTerm to keep the tab.
pub struct Receipt {
    stream: UnixStream,
}

impl Receipt {
    /// Acknowledges ownership to the sender; if this returns Err, the sender may have timed out and
    /// kept the tab, so this receiver must not keep it.
    pub fn taken(mut self) -> io::Result<()> {
        self.stream.write_all(&[TAKEN])?;
        self.stream.flush()
    }
}

pub fn fetch(rendezvous: &Path, name: &str) -> io::Result<Arrived> {
    if !is_offer_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the drag did not name a tab",
        ));
    }
    let stream = within(&rendezvous.join(name), UnixStream::connect)?;
    receive(stream)
}

pub fn receive(mut stream: UnixStream) -> io::Result<Arrived> {
    greet(&mut stream)?;
    let mut has_shell = [0];
    stream.read_exact(&mut has_shell)?;
    let shell = match has_shell[0] {
        0 => None,
        1 => {
            let master: OwnedFd = receive_descriptor(&stream)?;
            let process: OwnedFd = receive_descriptor(&stream)?;
            let state = read_part(&mut stream)?;
            // Nothing else is ever this long, and a token that is not text
            // names nothing.
            let content = String::from_utf8(read_part(&mut stream)?)
                .ok()
                .filter(|token| !token.is_empty() && token.len() <= MAX_CONTENT_BYTES);
            Some(CarriedShell {
                master,
                process,
                state,
                content,
            })
        }
        2 => {
            let mut reason = Vec::new();
            Read::by_ref(&mut stream)
                .take(8 + MAX_REFUSAL_BYTES)
                .read_to_end(&mut reason)?;
            let reason = reason.get(8..).unwrap_or_default();
            return Err(io::Error::other(Refused(
                String::from_utf8_lossy(reason).into_owned(),
            )));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the carried tab arrived damaged",
            ))
        }
    };
    let tab = read_part(&mut stream)?;
    Ok(Arrived {
        carried: Carried { shell, tab },
        receipt: Receipt { stream },
    })
}

#[cfg(test)]
mod tests {
    use super::{fetch, is_offer_name, send, Carried, Offer};
    use crate::pty::CarriedShell;
    use std::os::fd::AsFd;

    #[test]
    fn only_an_offers_own_name_is_followed() {
        assert!(is_offer_name("tab-1234-5"));
        for name in [
            "",
            "tab-",
            "../tab-1",
            "tab-1/../../x",
            "tab-1/tab.sock",
            "owner-1",
            "tab-a",
        ] {
            assert!(!is_offer_name(name), "{name}");
        }
        assert!(!is_offer_name(&format!("tab-{}", "1".repeat(60))));
    }

    #[track_caller]
    fn accept_offer(offer: &Offer) -> std::os::unix::net::UnixStream {
        // The sender's loop learns of the connection by its listener being
        // readable; nothing here waits on anything but that.
        seeddesk_wait::ready(
            offer,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .unwrap();
        offer.accept().unwrap().expect("the other SeedTerm came")
    }

    #[test]
    fn a_tab_crosses_with_its_descriptors_and_is_let_go_of_only_once_taken() {
        let directory = seeddesk_app_storage::test_support::Directory::new("tab-handoff");
        let offer = Offer::open(&directory.path).unwrap();
        let socket = directory.path.join(offer.name()).join(super::SOCKET);
        assert!(socket.exists());
        let (master, other_end) = std::os::unix::net::UnixStream::pair().unwrap();
        let process = std::fs::File::open("/dev/null").unwrap();
        let carried = Carried {
            shell: Some(CarriedShell {
                master: master.as_fd().try_clone_to_owned().unwrap(),
                process: process.into(),
                state: b"shell state".to_vec(),
                content: Some("a loan's token".to_owned()),
            }),
            tab: b"the tab".to_vec(),
        };
        let rendezvous = directory.path.clone();
        let name = offer.name().to_owned();
        let receiver = std::thread::spawn(move || fetch(&rendezvous, &name));
        let stream = accept_offer(&offer);
        let sender = std::thread::spawn(move || send(stream, &carried));
        let arrived = receiver.join().unwrap().unwrap();
        assert_eq!(arrived.carried.tab, b"the tab");
        let shell = arrived.carried.shell.as_ref().unwrap();
        assert_eq!(shell.state, b"shell state");
        assert_eq!(shell.content.as_deref(), Some("a loan's token"));
        rustix::io::write(&shell.master, b"x").unwrap();
        let mut byte = [0];
        assert_eq!(rustix::io::read(&other_end, &mut byte), Ok(1));
        assert_eq!(&byte, b"x");
        arrived.receipt.taken().unwrap();
        sender.join().unwrap().expect("taken, and told so");
        drop(offer);
        assert!(!socket.exists(), "an offer leaves nothing behind");
        assert!(!socket.parent().unwrap().exists());
    }

    #[test]
    fn a_refusal_says_why_where_the_tab_was_dropped() {
        let directory = seeddesk_app_storage::test_support::Directory::new("tab-handoff");
        let offer = Offer::open(&directory.path).unwrap();
        let rendezvous = directory.path.clone();
        let name = offer.name().to_owned();
        let receiver = std::thread::spawn(move || fetch(&rendezvous, &name));
        let stream = accept_offer(&offer);
        super::refuse(stream, "Not yet.").unwrap();
        let Err(error) = receiver.join().unwrap() else {
            panic!("a refused tab arrived");
        };
        assert_eq!(super::refusal(&error), Some("Not yet."));
    }

    #[test]
    fn a_tab_that_is_never_taken_is_never_let_go_of() {
        let directory = seeddesk_app_storage::test_support::Directory::new("tab-handoff");
        let offer = Offer::open(&directory.path).unwrap();
        let rendezvous = directory.path.clone();
        let name = offer.name().to_owned();
        let receiver = std::thread::spawn(move || {
            // The tab arrives and is dropped unanswered, as by a SeedTerm
            // whose window closed while it arrived.
            drop(fetch(&rendezvous, &name).unwrap());
        });
        let stream = accept_offer(&offer);
        let carried = Carried {
            shell: None,
            tab: vec![7; 100_000],
        };
        let outcome = send(stream, &carried);
        receiver.join().unwrap();
        assert!(outcome.is_err(), "the tab stays with its SeedTerm");
    }
}
