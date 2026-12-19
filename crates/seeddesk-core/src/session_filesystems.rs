//! The session's FUSE filesystems: network locations and the GVfs bridge.
//!
//! The broker mounts them itself, as the account, through the distribution's
//! setuid `fusermount3`. That helper mounts in the mount namespace of the
//! process that runs it, which for the broker is the session view every launch
//! shares, so a session's filesystems reach its programs and never the host.
//! The mount table of that view is the record of what is mounted: a broker
//! that replaced an earlier one finds every mount its predecessor made.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, IoSliceMut},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, SyncSender},
    thread,
};

use crate::spawner::{ChildCommand, ChildValue, Program, Slot};

pub const MAX_FILESYSTEMS: usize = 64;
/// The distribution's FUSE mount helper; `fuse3` is a host requirement.
pub const FUSERMOUNT: &str = "/usr/bin/fusermount3";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    List,
    /// Returns an O_PATH handle via SCM_RIGHTS for the caller to reference as /proc/<pid>/fd/<fd>.
    ShareUserSocket {
        source: PathBuf,
    },
    /// Mount a FUSE filesystem; the answer carries its `/dev/fuse` descriptor
    /// for the program that serves it.
    Mount {
        name: String,
        subtype: String,
        read_only: bool,
    },
    Unmount {
        name: String,
        identity: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mounted {
    pub name: String,
    /// The mount's identity in the session view's mount table.
    pub identity: u64,
    pub path: PathBuf,
    pub read_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub mounts: Vec<Mounted>,
    pub error: Option<String>,
    /// Always empty: a shared socket arrives as the answer's descriptor.
    pub shared_socket: Option<PathBuf>,
}

pub fn root(uid: u32) -> PathBuf {
    Path::new(crate::locations::SESSION_FILESYSTEMS_DIRECTORY).join(uid.to_string())
}

pub fn valid_name(name: &str) -> bool {
    name.len() == 32
        && name
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn valid_subtype(subtype: &str) -> bool {
    !subtype.is_empty()
        && subtype.len() <= 32
        && subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// What one request is answered with: the answer and, for a mount or a shared
/// socket, the one descriptor it hands over.
pub struct Reply {
    pub answer: Answer,
    pub descriptor: Option<OwnedFd>,
}

/// The operating system the filesystems are made in: production runs
/// `fusermount3` in the session view, tests a recording fake.
pub trait System {
    /// The current `/proc/self/mountinfo`.
    fn mount_table(&mut self) -> io::Result<String>;
    /// Mount a FUSE filesystem at `path`, returning its `/dev/fuse` device.
    fn mount(&mut self, path: &Path, options: &str) -> io::Result<OwnedFd>;
    fn unmount(&mut self, path: &Path) -> io::Result<()>;
    /// An `O_PATH` handle of one of the account's own Unix sockets.
    fn open_socket(&mut self, source: &Path) -> io::Result<OwnedFd>;
}

pub struct Filesystems<S> {
    root: PathBuf,
    system: S,
}

impl<S: System> Filesystems<S> {
    pub fn new(root: PathBuf, system: S) -> Self {
        Self { root, system }
    }

    pub fn handle(&mut self, operation: Operation) -> Reply {
        let unmount = matches!(operation, Operation::Unmount { .. });
        match self.apply(operation) {
            Ok((mounts, descriptor)) => Reply {
                answer: Answer {
                    mounts,
                    error: None,
                    shared_socket: None,
                },
                descriptor,
            },
            Err(error) => Reply {
                // A failed mutation stays failed; the list is only what the
                // mount table says now.
                answer: Answer {
                    mounts: self.listed().unwrap_or_default(),
                    error: Some(format!("{:#}", filesystem_error(unmount, error))),
                    shared_socket: None,
                },
                descriptor: None,
            },
        }
    }

    fn listed(&mut self) -> io::Result<Vec<Mounted>> {
        Ok(listed(&self.system.mount_table()?, &self.root))
    }

    fn apply(&mut self, operation: Operation) -> io::Result<(Vec<Mounted>, Option<OwnedFd>)> {
        match operation {
            Operation::List => Ok((self.listed()?, None)),
            Operation::Mount {
                name,
                subtype,
                read_only,
            } => {
                if !valid_name(&name) || !valid_subtype(&subtype) {
                    return Err(invalid("invalid filesystem name or type"));
                }
                let mounted = self.listed()?;
                if mounted.iter().any(|mount| mount.name == name) {
                    return Err(invalid(
                        "This folder is already mounted. Disconnect it before connecting again.",
                    ));
                }
                if mounted.len() >= MAX_FILESYSTEMS {
                    return Err(invalid(
                        "Too many remote folders are connected. Disconnect one first.",
                    ));
                }
                let path = self.root.join(&name);
                // Any other filesystem on the folder, FUSE or not, is someone
                // else's: never mount over it.
                if identity_in(&self.system.mount_table()?, &path).is_some() {
                    return Err(invalid(
                        "Another filesystem occupies this folder. It has been left alone.",
                    ));
                }
                mount_point(&path)?;
                let mut options = format!("nosuid,nodev,fsname=seeddesk-fuse,subtype={subtype}");
                if read_only {
                    options.push_str(",ro");
                }
                let device = self.system.mount(&path, &options).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("connect the filesystem to its session folder: {error}"),
                    )
                })?;
                let mounts = self.listed()?;
                if !mounts.iter().any(|mount| mount.name == name) {
                    return Err(invalid(
                        "the mounted filesystem is missing from the mount table",
                    ));
                }
                Ok((mounts, Some(device)))
            }
            Operation::Unmount { name, identity } => {
                if !valid_name(&name) {
                    return Err(invalid("invalid filesystem name"));
                }
                let path = self.root.join(&name);
                match identity_in(&self.system.mount_table()?, &path) {
                    Some(actual) if actual == identity => {
                        self.system.unmount(&path)?;
                    }
                    Some(_) => {
                        return Err(invalid(
                            "The filesystem in this folder has changed. It has been left alone.",
                        ))
                    }
                    // Already gone, as after a helper that ended on its own.
                    None => {}
                }
                match fs::remove_dir(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                Ok((self.listed()?, None))
            }
            Operation::ShareUserSocket { source } => {
                if !source.is_absolute() || source.as_os_str().len() > 4096 {
                    return Err(invalid(
                        "The user socket must have an absolute path of at most 4096 bytes.",
                    ));
                }
                let socket = self.system.open_socket(&source)?;
                // descriptor-path: in-process this process's own metadata of
                // the handle it just opened.
                let metadata = fs::metadata(format!("/proc/self/fd/{}", socket.as_raw_fd()))?;
                if !std::os::unix::fs::FileTypeExt::is_socket(&metadata.file_type())
                    // SAFETY: getuid has no preconditions.
                    || metadata.uid() != unsafe { libc::getuid() }
                {
                    return Err(invalid(
                        "Only this user's Unix sockets can be shared with the session.",
                    ));
                }
                Ok((self.listed()?, Some(socket)))
            }
        }
    }
}

/// The account's own empty directory to mount on: `fusermount3` mounts only
/// on a directory its caller may write.
fn mount_point(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_dir() || fs::read_dir(path)?.next().is_some() {
                return Err(invalid(
                    "The session folder for this connection is not empty. It has been left alone.",
                ));
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        }
        Err(error) => Err(error),
    }
}

/// The FUSE mounts directly below `root`, newest layer per folder.
fn listed(table: &str, root: &Path) -> Vec<Mounted> {
    let Some(root) = root.to_str() else {
        return Vec::new();
    };
    let mut layers = BTreeMap::new();
    for row in table.lines().filter_map(MountRow::parse) {
        let Some(name) = row
            .point
            .strip_prefix(root)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|name| valid_name(name))
        else {
            continue;
        };
        // The last row of a folder is its visible layer.
        layers.insert(name.to_owned(), row);
    }
    layers
        .into_iter()
        .filter(|(_, row)| row.filesystem.starts_with("fuse."))
        .take(MAX_FILESYSTEMS)
        .map(|(name, row)| Mounted {
            path: Path::new(root).join(&name),
            name,
            identity: row.identity,
            read_only: row.options.split(',').any(|option| option == "ro"),
        })
        .collect()
}

/// The identity of the visible mount at `path`. A hidden lower layer never
/// stands for a foreign layer above it.
fn identity_in(table: &str, path: &Path) -> Option<u64> {
    let path = path.to_str()?;
    table
        .lines()
        .rev()
        .filter_map(MountRow::parse)
        .find(|row| row.point == path)
        .map(|row| row.identity)
}

struct MountRow<'a> {
    identity: u64,
    point: &'a str,
    options: &'a str,
    filesystem: &'a str,
}

impl<'a> MountRow<'a> {
    /// One `/proc/self/mountinfo` row. Every folder this module names is a
    /// generated ASCII name, so no row it matches carries escapes.
    fn parse(line: &'a str) -> Option<Self> {
        let (fields, tail) = line.split_once(" - ")?;
        let fields: Vec<&str> = fields.split(' ').collect();
        Some(Self {
            identity: fields.first()?.parse().ok()?,
            point: fields.get(4)?,
            options: fields.get(5)?,
            filesystem: tail.split(' ').next()?,
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn filesystem_error(unmount: bool, error: io::Error) -> anyhow::Error {
    let busy = error.raw_os_error() == Some(libc::EBUSY);
    let error = anyhow::Error::new(error);
    if unmount && busy {
        error.context(
            "Could not disconnect. Close files and terminals using this folder, then try again",
        )
    } else {
        error
    }
}

pub struct SessionView {
    machine_temporary: Option<OwnedFd>,
}

impl System for SessionView {
    fn mount_table(&mut self) -> io::Result<String> {
        fs::read_to_string("/proc/self/mountinfo")
    }

    fn mount(&mut self, path: &Path, options: &str) -> io::Result<OwnedFd> {
        // libfuse's protocol: fusermount3 opens /dev/fuse, mounts it and sends
        // the device back over the socket `_FUSE_COMMFD` names.
        let (ours, theirs) = UnixStream::pair()?;
        let mut launch = ChildCommand::new(Program::path(FUSERMOUNT));
        launch
            .args(["-o", options, "--"])
            .arg(path)
            .inherit(theirs.as_fd(), Slot::FUSE_COMMUNICATION)
            .env("_FUSE_COMMFD", ChildValue::number(Slot::FUSE_COMMUNICATION))
            .current_dir("/");
        let mut prepared = launch.prepare()?;
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let child = prepared.spawn()?;
        drop(launch);
        drop(theirs);
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(helper_failure(&output.stderr));
        }
        receive_descriptor(&ours)
    }

    fn unmount(&mut self, path: &Path) -> io::Result<()> {
        let mut command = Command::new(FUSERMOUNT);
        command
            .args(["-u", "--"])
            .arg(path)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let output = crate::descriptor_limit::for_child(&mut command).output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(helper_failure(&output.stderr))
        }
    }

    fn open_socket(&mut self, source: &Path) -> io::Result<OwnedFd> {
        crate::spawner::open_user_socket(source, self.machine_temporary.as_ref())
    }
}

/// `fusermount3`'s own words, bounded; a busy folder keeps its errno so the
/// person is told to close what uses it.
fn helper_failure(stderr: &[u8]) -> io::Error {
    let text: String = String::from_utf8_lossy(stderr)
        .chars()
        .filter(|c| !c.is_control())
        .take(384)
        .collect();
    if text.contains("Device or resource busy") {
        io::Error::from_raw_os_error(libc::EBUSY)
    } else if text.is_empty() {
        io::Error::other("fusermount3 failed")
    } else {
        io::Error::other(text)
    }
}

fn receive_descriptor(socket: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0_u8; 1];
    let mut vectors = [IoSliceMut::new(&mut byte)];
    let mut control = [0_u64; 8];
    // SAFETY: a zeroed msghdr is valid; every pointer set below outlives the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = vectors.as_mut_ptr().cast();
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control) as _;
    // SAFETY: the message describes live buffers of the stated sizes.
    let received =
        unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut descriptors = Vec::new();
    // SAFETY: the kernel filled the control buffer; the CMSG macros walk it
    // within msg_controllen.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                let count = ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize)
                    / std::mem::size_of::<libc::c_int>();
                for index in 0..count {
                    descriptors.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(
                        data.add(index),
                    )));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 || descriptors.len() != 1 {
        return Err(io::Error::other(
            "fusermount3 handed back no single FUSE device",
        ));
    }
    Ok(descriptors.pop().unwrap())
}

struct Work {
    operation: Operation,
    connection: OwnedFd,
}

pub struct SessionFilesystems {
    work: SyncSender<Work>,
}

impl SessionFilesystems {
    /// A session that mounts nothing, for the headless session harness: it
    /// has no namespace of its own to mount into, so every request is
    /// answered as unavailable.
    #[cfg(any(test, feature = "harness-clock"))]
    pub fn unavailable() -> Self {
        let (work, _refused) = mpsc::sync_channel(1);
        Self { work }
    }

    pub fn start(uid: u32, _gid: u32) -> Result<Self> {
        crate::spawner::prepare_session().context("prepare the installed session namespace")?;
        let mut filesystems = Filesystems::new(
            root(uid),
            SessionView {
                machine_temporary: crate::spawner::machine_temporary()?,
            },
        );
        let (work, receiver) = mpsc::sync_channel::<Work>(16);
        thread::Builder::new()
            .name("session-filesystems".into())
            .spawn(move || {
                for work in receiver {
                    let reply = filesystems.handle(work.operation);
                    if let Ok(body) = serde_json::to_vec(&reply.answer) {
                        let _ = match &reply.descriptor {
                            Some(descriptor) => {
                                crate::desktop_service::answer_call_with_descriptor(
                                    &work.connection,
                                    &body,
                                    descriptor,
                                )
                            }
                            None => crate::desktop_service::answer_call(&work.connection, &body),
                        };
                    }
                }
            })
            .context("start session filesystem worker")?;
        Ok(Self { work })
    }

    /// Queue one request. A descriptor a caller offered is refused upstream
    /// by the generation's policy; none is ever used here.
    pub fn request(&self, operation: Operation, _descriptor: Option<OwnedFd>, connection: OwnedFd) {
        if let Err(error) = self.work.try_send(Work {
            operation,
            connection,
        }) {
            let work = match error {
                mpsc::TrySendError::Full(work) | mpsc::TrySendError::Disconnected(work) => work,
            };
            let answer = Answer {
                mounts: Vec::new(),
                shared_socket: None,
                error: Some(
                    "Too many filesystem operations are waiting. Try again shortly.".into(),
                ),
            };
            if let Ok(body) = serde_json::to_vec(&answer) {
                let _ = crate::desktop_service::answer_call(&work.connection, &body);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::OpenOptionsExt, net::UnixListener};

    const NAME: &str = "0123456789abcdef0123456789abcdef";

    struct Fake {
        table: String,
        next: u64,
        busy: bool,
        options: Vec<String>,
        unmounted: Vec<PathBuf>,
    }

    impl Fake {
        fn new(table: &str) -> Self {
            Self {
                table: table.to_owned(),
                next: 40,
                busy: false,
                options: Vec::new(),
                unmounted: Vec::new(),
            }
        }
    }

    impl System for Fake {
        fn mount_table(&mut self) -> io::Result<String> {
            Ok(self.table.clone())
        }
        fn mount(&mut self, path: &Path, options: &str) -> io::Result<OwnedFd> {
            self.next += 1;
            let flags = if options.split(',').any(|o| o == "ro") {
                "ro"
            } else {
                "rw"
            };
            self.table.push_str(&format!(
                "{} 30 0:{} / {} {flags},nosuid,nodev - fuse.sshfs seeddesk-fuse {flags}\n",
                self.next,
                self.next,
                path.display()
            ));
            self.options.push(options.to_owned());
            let (read, _write) = io::pipe()?;
            Ok(read.into())
        }
        fn unmount(&mut self, path: &Path) -> io::Result<()> {
            if self.busy {
                return Err(io::Error::from_raw_os_error(libc::EBUSY));
            }
            let point = format!(" {} ", path.display());
            self.table = self
                .table
                .lines()
                .filter(|line| !line.contains(&point))
                .map(|line| format!("{line}\n"))
                .collect();
            self.unmounted.push(path.to_owned());
            Ok(())
        }
        fn open_socket(&mut self, source: &Path) -> io::Result<OwnedFd> {
            Ok(fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
                .open(source)?
                .into())
        }
    }

    #[test]
    fn the_list_is_the_visible_fuse_layer_of_each_session_folder() {
        let root = Path::new("/run/seeddesk-filesystems/1000");
        let table = format!(
            "20 1 0:5 / /run/seeddesk-filesystems/1000 rw - tmpfs seeddesk-filesystems rw\n\
             31 20 0:11 / {root}/{NAME} ro,nosuid,nodev - fuse.gvfs seeddesk-fuse ro\n\
             32 20 0:12 / {root}/{other} rw,nosuid,nodev - fuse.sshfs seeddesk-fuse rw\n\
             33 32 0:13 / {root}/{other} rw - tmpfs foreign rw\n\
             34 20 0:14 / {root}/not-a-name rw - fuse.sshfs seeddesk-fuse rw\n\
             35 1 0:15 / /elsewhere/{NAME} rw - fuse.sshfs seeddesk-fuse rw\n",
            root = root.display(),
            other = "fedcba9876543210fedcba9876543210",
        );
        assert_eq!(
            listed(&table, root),
            [Mounted {
                name: NAME.into(),
                identity: 31,
                path: root.join(NAME),
                read_only: true,
            }]
        );
        // A foreign layer stacked on a mount is what that folder's identity is.
        assert_eq!(
            identity_in(&table, &root.join("fedcba9876543210fedcba9876543210")),
            Some(33)
        );
        assert_eq!(identity_in(&table, &root.join("missing")), None);
    }

    #[test]
    fn a_mount_hands_over_its_device_and_appears_in_the_list() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let mut filesystems = Filesystems::new(root.clone(), Fake::new(""));
        let reply = filesystems.handle(Operation::Mount {
            name: NAME.into(),
            subtype: "gvfs".into(),
            read_only: true,
        });
        assert_eq!(reply.answer.error, None);
        assert!(reply.descriptor.is_some());
        assert_eq!(reply.answer.mounts.len(), 1);
        assert!(reply.answer.mounts[0].read_only);
        assert_eq!(
            filesystems.system.options,
            ["nosuid,nodev,fsname=seeddesk-fuse,subtype=gvfs,ro"]
        );
        let folder = fs::metadata(root.join(NAME)).unwrap();
        assert_eq!(folder.mode() & 0o777, 0o700);
        for operation in [
            Operation::Mount {
                name: NAME.into(),
                subtype: "sshfs".into(),
                read_only: false,
            },
            Operation::Mount {
                name: "../escape".into(),
                subtype: "sshfs".into(),
                read_only: false,
            },
            Operation::Mount {
                name: "fedcba9876543210fedcba9876543210".into(),
                subtype: "ssh fs".into(),
                read_only: false,
            },
        ] {
            let reply = filesystems.handle(operation);
            assert!(reply.answer.error.is_some() && reply.descriptor.is_none());
            assert_eq!(reply.answer.mounts.len(), 1);
        }
        assert_eq!(filesystems.system.options.len(), 1);
    }

    #[test]
    fn a_folder_that_is_not_empty_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join(NAME)).unwrap();
        seeddesk_atomic_file::write(directory.path().join(NAME).join("kept"), b"x").unwrap();
        let mut filesystems = Filesystems::new(directory.path().to_owned(), Fake::new(""));
        let reply = filesystems.handle(Operation::Mount {
            name: NAME.into(),
            subtype: "sshfs".into(),
            read_only: false,
        });
        assert!(reply.answer.error.unwrap().contains("not empty"));
        assert!(filesystems.system.options.is_empty());
    }

    #[test]
    fn a_folder_another_filesystem_occupies_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(NAME);
        fs::create_dir(&path).unwrap();
        seeddesk_atomic_file::write(path.join("kept"), b"x").unwrap();
        let table = format!("40 1 0:40 / {} rw - tmpfs foreign rw\n", path.display());
        let mut filesystems = Filesystems::new(directory.path().to_owned(), Fake::new(&table));
        let reply = filesystems.handle(Operation::Mount {
            name: NAME.into(),
            subtype: "sshfs".into(),
            read_only: false,
        });
        assert!(reply
            .answer
            .error
            .unwrap()
            .contains("Another filesystem occupies this folder"));
        assert!(reply.descriptor.is_none() && filesystems.system.options.is_empty());
        assert_eq!(fs::read(path.join("kept")).unwrap(), b"x");
    }

    #[test]
    fn an_unmount_needs_the_exact_identity_and_a_busy_one_keeps_its_mount() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_owned();
        let mut filesystems = Filesystems::new(root.clone(), Fake::new(""));
        let mount = filesystems
            .handle(Operation::Mount {
                name: NAME.into(),
                subtype: "sshfs".into(),
                read_only: false,
            })
            .answer
            .mounts
            .remove(0);
        let changed = filesystems.handle(Operation::Unmount {
            name: NAME.into(),
            identity: mount.identity + 1,
        });
        assert!(changed.answer.error.unwrap().contains("has changed"));
        filesystems.system.busy = true;
        let busy = filesystems.handle(Operation::Unmount {
            name: NAME.into(),
            identity: mount.identity,
        });
        let error = busy.answer.error.unwrap();
        assert!(error.starts_with(
            "Could not disconnect. Close files and terminals using this folder, then try again"
        ));
        assert_eq!(busy.answer.mounts, std::slice::from_ref(&mount));
        filesystems.system.busy = false;
        let done = filesystems.handle(Operation::Unmount {
            name: NAME.into(),
            identity: mount.identity,
        });
        assert_eq!(done.answer.error, None);
        assert!(done.answer.mounts.is_empty());
        assert_eq!(filesystems.system.unmounted, [root.join(NAME)]);
        assert!(!root.join(NAME).exists());
        // A mount that already ended is simply gone.
        let gone = filesystems.handle(Operation::Unmount {
            name: NAME.into(),
            identity: mount.identity,
        });
        assert_eq!(gone.answer.error, None);
    }

    #[test]
    fn only_the_accounts_own_socket_is_shared_and_as_a_handle() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("agent");
        let _listener = UnixListener::bind(&socket).unwrap();
        let file = directory.path().join("file");
        seeddesk_atomic_file::write(&file, b"x").unwrap();
        let mut filesystems = Filesystems::new(directory.path().to_owned(), Fake::new(""));
        let shared = filesystems.handle(Operation::ShareUserSocket {
            source: socket.clone(),
        });
        assert_eq!(shared.answer.error, None);
        let handle = shared.descriptor.unwrap();
        // The handle names the socket: connecting through it reaches it.
        // descriptor-path: in-process the test connects through its own handle.
        std::os::unix::net::UnixStream::connect(format!("/proc/self/fd/{}", handle.as_raw_fd()))
            .unwrap();
        for source in [
            file,
            PathBuf::from("relative/agent"),
            PathBuf::from(format!("/{}", "x".repeat(4096))),
        ] {
            let refused = filesystems.handle(Operation::ShareUserSocket { source });
            assert!(refused.answer.error.is_some() && refused.descriptor.is_none());
        }
    }

    #[test]
    fn names_are_single_opaque_components() {
        assert!(valid_name("0123456789abcdef0123456789abcdef"));
        for name in [
            "",
            "..",
            "/tmp",
            "0123456789abcdef0123456789abcde/",
            "0123456789abcdef0123456789abcdeF",
        ] {
            assert!(!valid_name(name));
        }
    }
}
