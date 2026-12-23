//! A live owner window. Only rendezvous files live in the session runtime;
//! document requests and tabs stay in memory and vanish with the process.
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_ui::notepad_owner::{self, Delivery};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub const MUTATOR_OWNER: &str = "Mutator";

/// Whether `item` in `owner`'s window came from Mutator's Changes list.
/// Only Changes sends paged comparisons to that window; text links and
/// inline repair patches share the window without being Changes diffs.
pub fn is_mutator_changes(owner: Option<&str>, item: Option<&crate::app::snapshot::Item>) -> bool {
    owner == Some(MUTATOR_OWNER) && matches!(item, Some(crate::app::snapshot::Item::Paged(_)))
}

pub type Request = notepad_owner::Request<crate::app::snapshot::Item>;

pub struct Received {
    pub path: Option<Vec<u8>>,
    pub prepared: Option<crate::app::snapshot::PreparedItem>,
    pub activation: Option<String>,
    pub from_changes: bool,
}

impl From<Request> for Received {
    fn from(request: Request) -> Self {
        let from_changes =
            is_mutator_changes(Some(request.owner.as_str()), request.comparison.as_ref());
        Self {
            path: request.path,
            prepared: request.comparison.map(crate::app::snapshot::Item::prepare),
            activation: request.activation,
            from_changes,
        }
    }
}

pub fn path(bytes: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

pub enum Started {
    Forwarded,
    Window(Owner),
}

pub struct Owner {
    owner: String,
    path: PathBuf,
    listener: UnixListener,
    identity: (u64, u64),
    token: String,
    incoming: Vec<Incoming>,
    wake: crate::wake::Wake,
    #[cfg(test)]
    ready: Vec<Received>,
    source: Option<(
        seeddesk_app_window::shell::calloop::RegistrationToken,
        Arc<AtomicBool>,
    )>,
}
struct Incoming {
    stream: UnixStream,
    task: Option<seeddesk_app_storage::saved::OperationTask<Received>>,
}

const ELECTION: LockPurpose = LockPurpose::named("notepad_owner_rendezvous");
/// Beside the socket: the token of the window that bound it last, which its
/// cleanup must find unchanged before it removes the socket. A filesystem can
/// give a newly bound socket the inode number a closed window's socket just
/// freed, so the inode alone does not tell the two windows' sockets apart.
const OWNER_TOKEN: &str = "owner.token";

fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn election(directory: &Path) -> io::Result<HeldLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join("election.lock"))?;
    HeldLock::exclusive_for(file, ELECTION)
}

pub fn start(request: &Request) -> Result<Started, Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("Notepad needs the session runtime directory for an owner window.")?;
    start_in_runtime(&runtime, request)
}

fn start_in_runtime(
    runtime: &Path,
    request: &Request,
) -> Result<Started, Box<dyn std::error::Error>> {
    // SeedDesk mounts only this declared subtree across private launches.
    // A rendezvous beside it belongs to just one launch, even though every
    // launch sees the same XDG_RUNTIME_DIR pathname.
    start_at(&runtime.join(notepad_owner::RENDEZVOUS), request)
}

pub(crate) fn start_at(
    directory: &Path,
    request: &Request,
) -> Result<Started, Box<dyn std::error::Error>> {
    let directory = notepad_owner::directory(directory, &request.owner);
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    let path = directory.join(notepad_owner::SOCKET);
    // A window that closes while it is being handed the item has taken
    // nothing, and this launch becomes the window that shows it instead.
    for _ in 0..2 {
        let guard = election(&directory)?;
        if let Some(stream) = notepad_owner::connect(&directory)? {
            // A live listener is established before the election is released.
            // Never hold election while waiting for its window to receive.
            drop(guard);
            match notepad_owner::send(stream, request, Duration::from_secs(30))? {
                Delivery::Delivered => return Ok(Started::Forwarded),
                Delivery::WindowGone => continue,
            }
        }
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let metadata = fs::symlink_metadata(&path)?;
        let identity = (metadata.dev(), metadata.ino());
        let token = new_token()?;
        seeddesk_atomic_file::write(directory.join(OWNER_TOKEN), &token)?;
        drop(guard);
        return Ok(Started::Window(Owner {
            owner: request.owner.clone(),
            path,
            listener,
            identity,
            token,
            incoming: Vec::new(),
            wake: Default::default(),
            #[cfg(test)]
            ready: Vec::new(),
            source: None,
        }));
    }
    Err("Notepad could not deliver this item to its owner window.".into())
}

impl Owner {
    pub fn on_loop<D: 'static>(
        &mut self,
        handle: &seeddesk_app_window::shell::calloop::LoopHandle<'static, D>,
    ) -> io::Result<()> {
        use seeddesk_app_window::shell::calloop::{generic::Generic, Interest, Mode, PostAction};
        let paused = Arc::new(AtomicBool::new(false));
        let noticed = Arc::clone(&paused);
        let source = handle
            .insert_source(
                Generic::new(self.listener.try_clone()?, Interest::READ, Mode::Level),
                move |_, _, _| {
                    noticed.store(true, Ordering::Relaxed);
                    Ok(PostAction::Disable)
                },
            )
            .map_err(|error| io::Error::other(error.error))?;
        self.source = Some((source, paused));
        Ok(())
    }

    /// What a reader rings once the item it read is ready to be shown.
    pub fn set_wake(&mut self, wake: crate::wake::Wake) {
        self.wake = wake;
    }

    /// A full inbox waits for its admitted readers instead of spinning on a
    /// still-readable listener. Resume accepting as soon as a slot is free.
    pub fn resume<D>(&self, handle: &seeddesk_app_window::shell::calloop::LoopHandle<'_, D>) {
        if self.incoming.len() < 16 {
            if let Some((source, paused)) = &self.source {
                if paused.swap(false, Ordering::Relaxed) {
                    let _ = handle.enable(source);
                }
            }
        }
    }

    pub fn receiving(&self) -> bool {
        !self.incoming.is_empty()
    }

    pub fn name(&self) -> &str {
        &self.owner
    }

    /// Drain the ordered inbox without waiting for senders or parsing a patch
    /// on the window thread. The listener wakes the window when a sender
    /// arrives; only an admitted read needs to be checked for completion.
    pub fn poll(&mut self) -> Vec<Received> {
        for _ in self.incoming.len()..16 {
            let Ok((mut stream, _)) = self.listener.accept() else {
                break;
            };
            let Ok(cancel) = stream.try_clone() else {
                continue;
            };
            let owner = self.owner.clone();
            let task = seeddesk_app_storage::saved::OperationTask::start(
                move || {
                    let read = (|| -> Result<Request, Box<dyn std::error::Error>> {
                        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
                        let mut bytes = Vec::new();
                        stream.read_to_end(&mut bytes)?;
                        let request: Request = serde_json::from_slice(&bytes)?;
                        if request.owner != owner {
                            return Err("The request belongs to a different owner.".into());
                        }
                        Ok(request)
                    })();
                    // The sender waits only to learn the item was taken, and a
                    // launch that forwarded it stands on the desktop until it has
                    // ended, so the answer goes before the item is prepared.
                    let _ = stream.write_all(&[u8::from(read.is_ok())]);
                    read.map(Received::from).map_err(|error| error.to_string())
                },
                self.wake.ringer(),
            );
            if let Ok(task) = task {
                self.incoming.push(Incoming {
                    stream: cancel,
                    task: Some(task),
                });
            }
        }
        let mut requests = Vec::new();
        #[cfg(test)]
        requests.append(&mut self.ready);
        while let Some(result) = self
            .incoming
            .first()
            .and_then(|incoming| incoming.task.as_ref())
            .and_then(|task| task.poll())
        {
            self.incoming.remove(0);
            requests.extend(result.ok());
        }
        requests
    }

    #[cfg(test)]
    fn finish_incoming(&mut self) -> Vec<Received> {
        self.incoming
            .drain(..)
            .filter_map(|mut incoming| incoming.task.take().unwrap().finish_for_test().ok())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn accept_and_finish_for_test(&mut self) {
        let mut drained = self.poll();
        drained.extend(self.finish_incoming());
        self.ready.extend(drained);
    }

    #[cfg(test)]
    pub(crate) fn queue_for_test(&mut self, request: Received) {
        self.ready.push(request);
    }

    #[cfg(test)]
    pub(crate) fn socket_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

struct SocketCleanup {
    path: PathBuf,
    identity: (u64, u64),
    token: String,
}
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        if let Some(directory) = self.path.parent() {
            if let Ok(_guard) = election(directory) {
                // A later launch may already have replaced a stale socket,
                // even with one the inode number of this window's. Cleanup of
                // this window removes only the socket it bound, which its
                // token still names.
                let token = directory.join(OWNER_TOKEN);
                if fs::symlink_metadata(&self.path)
                    .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.identity)
                    && fs::read_to_string(&token).is_ok_and(|current| current == self.token)
                {
                    let _ = fs::remove_file(&self.path);
                    let _ = fs::remove_file(&token);
                }
            }
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        seeddesk_app_storage::owned_work::retire(SocketCleanup {
            path: std::mem::take(&mut self.path),
            identity: self.identity,
            token: std::mem::take(&mut self.token),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_launches_find_the_same_owner_through_the_declared_subtree() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("np");
        let first = scratch.join("a");
        let second = scratch.join("b");
        let shared = scratch.join("shared");
        fs::create_dir_all(&shared).unwrap();
        for runtime in [&first, &second] {
            fs::create_dir_all(runtime.join("app")).unwrap();
            // Model the launcher's two mounts of the same declared subtree.
            // Everything beside it remains private to each launch.
            std::os::unix::fs::symlink(&shared, runtime.join("app/seeddesk-notepad")).unwrap();
        }
        let request = Request {
            owner: "Mutator".into(),
            ..Default::default()
        };
        let Started::Window(owner) = start_in_runtime(&first, &request).unwrap() else {
            panic!("first window")
        };
        let relative = owner.path.strip_prefix(&first).unwrap().to_owned();
        let mut sender = UnixStream::connect(second.join(&relative)).unwrap();
        serde_json::to_writer(&mut sender, &request).unwrap();
        sender.shutdown(Shutdown::Write).unwrap();
        // Consume the ready request synchronously, avoiding polling races.
        let (mut stream, _) = owner.listener.accept().unwrap();
        let received: Request = serde_json::from_reader(&mut stream).unwrap();
        assert_eq!(received.owner, request.owner);
        stream.write_all(&[1]).unwrap();
        let mut ack = [0];
        sender.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [1]);
        drop(owner);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert!(!second.join(relative).exists());
    }

    #[test]
    fn a_window_closing_while_handed_an_item_leaves_this_launch_to_show_it() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-gone");
        let request = Request {
            owner: "Mutator".into(),
            ..Default::default()
        };
        let directory = notepad_owner::directory(&scratch.path, &request.owner);
        fs::create_dir_all(&directory).unwrap();
        let closing = UnixListener::bind(directory.join(notepad_owner::SOCKET)).unwrap();
        let started = std::thread::scope(|scope| {
            scope.spawn(move || {
                let (mut stream, _) = closing.accept().unwrap();
                // Gone before the sender hears anything back.
                drop(closing);
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
            });
            start_at(&scratch.path, &request).unwrap()
        });
        let Started::Window(owner) = started else {
            panic!("this launch becomes the window")
        };
        drop(owner);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
    }

    #[test]
    fn owners_are_separate_and_later_requests_reach_the_live_window() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("notepad-owner");
        let request = Request {
            owner: "Mutator / arbitrary ✓".into(),
            ..Default::default()
        };
        let Started::Window(mut owner) = start_at(&scratch.path, &request).unwrap() else {
            panic!("first window")
        };
        let other = Request {
            owner: "Other".into(),
            ..Default::default()
        };
        let Started::Window(_other) = start_at(&scratch.path, &other).unwrap() else {
            panic!("separate owner")
        };
        // An ordinary sender's complete request is readable before poll: no
        // sleeps, thread schedules, or deadlines decide delivery.
        let mut sender = UnixStream::connect(&owner.path).unwrap();
        serde_json::to_writer(
            &mut sender,
            &Request {
                path: Some(b"/tmp/caf\xe9".to_vec()),
                ..request
            },
        )
        .unwrap();
        sender.shutdown(Shutdown::Write).unwrap();
        let mut received = owner.poll();
        received.extend(owner.finish_incoming());
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0].path.as_deref(),
            Some(b"/tmp/caf\xe9".as_slice())
        );
        let mut ack = [0];
        sender.read_exact(&mut ack).unwrap();
        assert_eq!(ack, [1]);
        drop(owner);
        let Started::Window(reopened) = start_at(
            &scratch.path,
            &Request {
                owner: "Mutator / arbitrary ✓".into(),
                ..Default::default()
            },
        )
        .unwrap() else {
            panic!("new session")
        };
        assert!(reopened.incoming.is_empty());
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert!(reopened.path.exists());
        drop(reopened);
        drop(_other);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
    }

    /// Filesystems may immediately reuse a freed inode for the next socket; verifies cleanup spares
    /// that live window's socket while still removing its own.
    #[test]
    fn a_closed_windows_cleanup_spares_a_later_socket_that_reuses_its_inode() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("notepad-reuse");
        let request = Request {
            owner: "Reused inode".into(),
            ..Default::default()
        };
        let Started::Window(live) = start_at(&scratch.path, &request).unwrap() else {
            panic!("the window")
        };
        let path = live.path.clone();
        drop(SocketCleanup {
            path: path.clone(),
            identity: live.identity,
            token: "a closed window's".into(),
        });
        assert!(path.exists(), "a closed window removed the live socket");
        drop(live);
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
        assert!(!path.exists());
    }
}
