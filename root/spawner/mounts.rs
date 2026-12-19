//! Namespace recipes for one login's session view. Every root mount target
//! is generated and protected here.
use super::{
    policy::{cpath, protected, Account},
    sys,
    wire::{self, invalid, Packet, Writer},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub const FILESYSTEM_ROOT: &str = "/run/seeddesk-filesystems";

static IN_FIXED_WORKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn directory(path: &Path, mode: u32) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(mode))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = protected(path)?;
    if !m.is_dir() {
        return Err(invalid("mount recipe directory was replaced"));
    }
    Ok(())
}

/// Where the session view shows the session's own X11 directory, and how
/// that directory is made: an empty sticky tmpfs, which only the view holds
/// and which therefore ends with it. Sockets need inodes, not blocks.
const VIEW_X11_DIRECTORY: &str = "/tmp/.X11-unix";

const VIEW_X11_OPTIONS: &str = "mode=1777,size=64k,nr_inodes=4096";

/// Where the session view keeps every launch's private runtime directory:
/// one tmpfs the account owns, made by root only because a mount needs it.
/// The path is short on purpose: each launch's runtime directory below it is
/// its `XDG_RUNTIME_DIR`, and the sockets programs bind there must fit a
/// 108-byte Unix socket address. The empty mountpoint is root's.
pub const VIEW_LAUNCHES: &str = "/run/seeddesk/launches";

fn view_launches_options(uid: u32, gid: u32) -> String {
    format!("mode=0700,uid={uid},gid={gid},size=10%,nr_inodes=262144")
}

/// The session view's fixed recipe, run in a fresh copy of the spawner's
/// namespace: receive later session mounts (FUSE) as a slave, show the
/// session's private temporary directory at `/tmp`, then give it an empty
/// X11 directory of its own. Mounts made here never reach the spawner's
/// namespace, the machine or any launch namespace.
fn view_recipe(
    temporary: &Path,
    (uid, gid): (u32, u32),
    mut mount: impl FnMut(Option<&Path>, &Path, Option<&str>, u64, Option<&str>) -> io::Result<()>,
) -> io::Result<()> {
    mount(
        None,
        Path::new("/"),
        None,
        (sys::MS_REC | sys::MS_SLAVE) as _,
        None,
    )?;
    mount(
        Some(temporary),
        Path::new("/tmp"),
        None,
        (sys::MS_BIND | sys::MS_REC) as _,
        None,
    )?;
    mount(
        Some(Path::new("seeddesk-x11")),
        Path::new(VIEW_X11_DIRECTORY),
        Some("tmpfs"),
        (sys::MS_NOSUID | sys::MS_NODEV | sys::MS_NOEXEC) as _,
        Some(VIEW_X11_OPTIONS),
    )?;
    mount(
        Some(Path::new("seeddesk-launches")),
        Path::new(VIEW_LAUNCHES),
        Some("tmpfs"),
        (sys::MS_NOSUID | sys::MS_NODEV) as _,
        Some(&view_launches_options(uid, gid)),
    )
}

fn session_view(session: &OwnedFd, temporary: &Path, account: &Account) -> io::Result<OwnedFd> {
    directory(Path::new(VIEW_LAUNCHES), 0o755)?;
    let packet = transfer(session, &[], || {
        sys::checked(unsafe { sys::unshare(sys::CLONE_NEWNS) })?;
        view_recipe(temporary, (account.uid, account.gid), mount)?;
        Ok(Packet {
            body: Vec::new(),
            fds: vec![namespace()?],
        })
    })?;
    packet
        .fds
        .into_iter()
        .next()
        .ok_or_else(|| invalid("session view recipe returned no namespace"))
}

fn mount(
    source: Option<&Path>,
    target: &Path,
    kind: Option<&str>,
    flags: u64,
    options: Option<&str>,
) -> io::Result<()> {
    let source = source.map(cpath).transpose()?;
    let target = cpath(target)?;
    let kind = kind
        .map(std::ffi::CString::new)
        .transpose()
        .map_err(|_| invalid("invalid mount kind"))?;
    let options = options
        .map(std::ffi::CString::new)
        .transpose()
        .map_err(|_| invalid("invalid mount options"))?;
    sys::checked(unsafe {
        sys::mount(
            source.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            target.as_ptr(),
            kind.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            flags as _,
            options
                .as_ref()
                .map_or(std::ptr::null(), |s| s.as_ptr().cast()),
        )
    })
}

pub fn namespace() -> io::Result<OwnedFd> {
    Ok(File::open("/proc/self/ns/mnt")?.into())
}

fn transfer<F: FnOnce() -> io::Result<Packet>>(
    session: &OwnedFd,
    keep: &[i32],
    operation: F,
) -> io::Result<Packet> {
    if IN_FIXED_WORKER.load(std::sync::atomic::Ordering::Relaxed) {
        let result = operation();
        // Namespace recipes return to the held session before touching their
        // source storage or reporting a delta. No additional child can outlive
        // the worker's deadline.
        sys::checked(unsafe { sys::setns(session.as_raw_fd(), sys::CLONE_NEWNS) })?;
        return result;
    }
    // The service is single-threaded. Children do fixed recipes and never exec.
    let (mut parent, mut child) = UnixStream::pair()?;
    let pid = unsafe { sys::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        drop(parent);
        let mut keep = keep.to_vec();
        keep.push(child.as_raw_fd());
        // In particular, never retain another launch's readiness writer
        // through namespace work; only this fixed recipe's handles survive.
        let result = super::spawn::close_except(&keep).and_then(|_| operation());
        let mut response = Writer::default();
        let (body, fds) = match result {
            Ok(packet) => {
                response.byte(0);
                response.0.extend(packet.body);
                (response.0, packet.fds)
            }
            Err(e) => {
                response.byte(1);
                response.bytes(e.to_string().as_bytes());
                (response.0, Vec::new())
            }
        };
        let _ = wire::send(
            &mut child,
            &body,
            &fds.iter().map(AsRawFd::as_raw_fd).collect::<Vec<_>>(),
        );
        unsafe { sys::_exit(0) }
    }
    drop(child);
    // The recipe's child answers or ends (its end of the stream closes); one
    // held back by a busy machine is awaited, one that does neither is given
    // up once its group was free for five seconds.
    let result = super::free_time::receive(
        &mut parent,
        pid,
        "login.mounts",
        Duration::from_secs(5),
        "a mount namespace recipe",
    );
    if result.is_err() {
        unsafe {
            sys::kill(pid, sys::SIGKILL);
        }
    }
    let mut status = 0;
    // Fixed namespace recipes cannot wait on a FUSE filesystem: all targets
    // are protected service storage, and sources are namespace/socket handles.
    unsafe {
        sys::waitpid(pid, &raw mut status, 0);
    }
    let packet = result?;
    let mut reader = wire::Reader(&packet.body);
    if reader.byte()? != 0 {
        return Err(io::Error::other(
            String::from_utf8_lossy(reader.bytes()?).into_owned(),
        ));
    }
    Ok(Packet {
        body: reader.0.to_vec(),
        fds: packet.fds,
    })
}

/// What a login's preparation hands its supervisor: the view it is born
/// into, the session's private `/tmp` and the machine `/tmp` and X11
/// directory the view hides.
pub struct SessionView {
    /// The session view: a slave copy of the preparing process's namespace
    /// with the private `/tmp`, an X11 directory of its own and the launch
    /// tmpfs. It lasts as long as a process of the login is in it.
    pub view: OwnedFd,
    /// The private `/tmp`, as a directory the account may read.
    pub temporary: OwnedFd,
    /// O_PATH handles of the machine `/tmp` and `/tmp/.X11-unix`: what the
    /// account reaches machine display reservations, aliases and an SSH agent
    /// socket through.
    pub machine_temporary: OwnedFd,
    pub machine_x11: OwnedFd,
    pub nonce: String,
}

/// Prepare one login's session view in a namespace of the calling process's
/// own, which no other program shares: the account's filesystem folder, the
/// private `/tmp` and the view itself. Run it in a process that ends once the
/// login's programs are born; only the view outlives it.
pub fn prepare_session(account: &Account) -> io::Result<SessionView> {
    sys::checked(unsafe { sys::unshare(sys::CLONE_NEWNS) })?;
    mount(
        None,
        Path::new("/"),
        None,
        (sys::MS_REC | sys::MS_SLAVE) as _,
        None,
    )?;
    let base = Path::new(FILESYSTEM_ROOT);
    directory(base, 0o711)?;
    let root = base.join(account.uid.to_string());
    directory(&root, 0o755)?;
    if identity(&root)?.is_some() {
        return Err(invalid(
            "The session filesystem folder is already occupied outside this session. It was left alone.",
        ));
    }
    mount_filesystem_root(&root, account)?;
    let machine_x11_path = Path::new("/tmp/.X11-unix");
    super::runtime::verify_x11(Path::new("/tmp"))?;
    super::runtime::verify_x11(machine_x11_path)?;
    let machine_x11 = super::policy::open_directory(machine_x11_path)?;
    let machine_temporary = super::policy::open_directory(Path::new("/tmp"))?;
    let mut entropy = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let nonce: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
    let wrapper = PathBuf::from(format!("/tmp/.seeddesk-session-{nonce}"));
    fs::DirBuilder::new().mode(0o700).create(&wrapper)?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    let temp = wrapper.join("tmp");
    fs::DirBuilder::new().mode(0o1777).create(&temp)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o1777))?;
    directory(&temp.join(".X11-unix"), 0o711)?;
    let temporary: OwnedFd = File::open(&temp)?.into();
    let view = session_view(&namespace()?, &temp, account)?;
    // Only now, with the private `/tmp` bound into the view, may the account
    // own its wrapper. Nothing empties or removes it at logout: the wrapper
    // and what the session left in it stay on the host `/tmp` until the
    // host's own `/tmp` cleanup, usually at boot. Because the wrapper is the
    // account's and not sticky, the account may remove even root's `tmp`.
    let name = cpath(Path::new(&format!(".seeddesk-session-{nonce}")))?;
    sys::checked(unsafe {
        sys::fchownat(
            machine_temporary.as_raw_fd(),
            name.as_ptr(),
            account.uid,
            account.gid,
            0x100, // AT_SYMLINK_NOFOLLOW
        )
    })?;
    Ok(SessionView {
        view,
        temporary,
        machine_temporary,
        machine_x11,
        nonce,
    })
}

/// The session's filesystem folder: the account's own tmpfs, on which the
/// desktop mounts each session filesystem through the distribution's
/// fusermount3, which mounts only on a folder its caller owns.
fn mount_filesystem_root(root: &Path, account: &Account) -> io::Result<()> {
    mount(
        Some(Path::new("seeddesk-filesystems")),
        root,
        Some("tmpfs"),
        (sys::MS_NOSUID | sys::MS_NODEV) as _,
        Some(&format!(
            "mode=0700,uid={},gid={},size=1m,nr_inodes=256",
            account.uid, account.gid
        )),
    )?;
    mount(None, root, None, sys::MS_SHARED as _, None)
}

pub fn identity(path: &Path) -> io::Result<Option<u64>> {
    identity_in(&fs::read_to_string("/proc/self/mountinfo")?, path)
}

fn identity_in(table: &str, path: &Path) -> io::Result<Option<u64>> {
    // All paths passed here are generated ASCII names, with no mountinfo escapes.
    // Preserve the legacy last-row rule for stacked mounts: the hidden original
    // must never authorise removal of a foreign layer above it.
    for line in table.lines().rev() {
        let fields: Vec<_> = line.split(' ').collect();
        if fields.get(4)
            == Some(
                &path
                    .to_str()
                    .ok_or_else(|| invalid("non-UTF8 fixed mount target"))?,
            )
        {
            return fields[0]
                .parse()
                .map(Some)
                .map_err(|_| invalid("invalid mount identity"));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_view_hides_the_machine_tmp_and_x11_directory_only_in_its_own_copy() {
        let mut steps = Vec::new();
        view_recipe(
            Path::new("/tmp/.seeddesk-session-n/tmp"),
            (1000, 1001),
            |source, target, kind, flags, options| {
                steps.push((
                    source.map(Path::to_path_buf),
                    target.to_path_buf(),
                    kind.map(str::to_owned),
                    flags,
                    options.map(str::to_owned),
                ));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            steps,
            [
                (
                    None,
                    PathBuf::from("/"),
                    None,
                    (sys::MS_REC | sys::MS_SLAVE),
                    None
                ),
                (
                    Some(PathBuf::from("/tmp/.seeddesk-session-n/tmp")),
                    PathBuf::from("/tmp"),
                    None,
                    (sys::MS_BIND | sys::MS_REC),
                    None
                ),
                (
                    Some(PathBuf::from("seeddesk-x11")),
                    PathBuf::from("/tmp/.X11-unix"),
                    Some("tmpfs".to_owned()),
                    (sys::MS_NOSUID | sys::MS_NODEV | sys::MS_NOEXEC),
                    Some("mode=1777,size=64k,nr_inodes=4096".to_owned())
                ),
                (
                    Some(PathBuf::from("seeddesk-launches")),
                    PathBuf::from("/run/seeddesk/launches"),
                    Some("tmpfs".to_owned()),
                    (sys::MS_NOSUID | sys::MS_NODEV),
                    Some("mode=0700,uid=1000,gid=1001,size=10%,nr_inodes=262144".to_owned())
                ),
            ]
        );
        // The first failure stops the recipe: no view with the machine's
        // X11 directory under a private /tmp, or with no private /tmp.
        let mut calls = 0;
        assert!(view_recipe(Path::new("/t"), (1, 1), |_, _, _, _, _| {
            calls += 1;
            if calls == 2 {
                Err(io::Error::from_raw_os_error(1))
            } else {
                Ok(())
            }
        })
        .is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn stacked_mounts_use_the_last_identity_in_both_orders() {
        let target = Path::new("/run/seeddesk-filesystems/1000/mount-1");
        let owned =
            "31 1 0:11 / /run/seeddesk-filesystems/1000/mount-1 rw - fuse.sshfs seeddesk-fuse rw\n";
        let foreign = "32 1 0:12 / /run/seeddesk-filesystems/1000/mount-1 rw - tmpfs foreign rw\n";
        assert_eq!(
            identity_in(&format!("{owned}{foreign}"), target).unwrap(),
            Some(32)
        );
        assert_ne!(
            identity_in(&format!("{owned}{foreign}"), target).unwrap(),
            Some(31)
        );
        assert_eq!(
            identity_in(&format!("{foreign}{owned}"), target).unwrap(),
            Some(31)
        );
        assert_eq!(identity_in(owned, Path::new("/unrelated")).unwrap(), None);
    }
}
