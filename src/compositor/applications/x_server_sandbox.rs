//! The sandbox every launch's X server runs in.
//!
//! An X server reads everything its X11 clients send it, and it is a large
//! program written long before anyone sandboxed one. Each launch's server is
//! therefore started inside a Bubblewrap sandbox of its own, which holds only
//! what an X server needs to draw:
//!
//! - new user, process, IPC, host-name and network namespaces, every
//!   capability dropped, and the sandbox ended with the process the broker
//!   started;
//! - the system's programs and libraries (`/usr`) read-only, which include
//!   the keyboard data and the `xkbcomp` the server runs to compile a keymap,
//!   the managed X server itself read-only, and from `/etc` only the loader
//!   cache and the font and graphics driver configuration, plus a
//!   `/etc/passwd` holding the account's own entry and nothing else, which
//!   the server needs to let that user's clients in;
//! - the graphics devices Flatpak's `--device=dri` gives an application, each
//!   only when the machine has it, except that display (primary) nodes under
//!   `/dev/dri` stay visible on a read-only `nodev` mount and cannot be opened
//!   while render nodes keep device access, together with the read-only device
//!   topology Mesa and the vendor drivers read to identify them;
//! - private, empty in-memory `/tmp` and `/run`, from which the server is
//!   given its home, its caches and its runtime directory. A compiled keymap
//!   is written into that runtime directory, because the compiled-keymap
//!   directory below `/usr` is read-only.
//!
//! It has no home folder, no `/run/user` and no socket of the session. What
//! connects it to anything arrives as an inherited descriptor: its Wayland
//! connection, its listening X sockets (`-listenfd`), the broker's client
//! hand-over socket (`-handofffd`), its readiness pipe (`-displayfd`) and its
//! window manager's connection (`-wm`). Core-protocol fonts a person adds
//! from their home folder with `xset fp+` are therefore not found; fonts
//! installed on the system are.
//!
//! The broker still tracks the process it started, which is Bubblewrap:
//! ending that process ends the whole sandbox, and the server's exit status
//! is the sandbox's.

use super::application_gpu_access::gpu_bind_arguments;
use super::application_lifecycle::XServerDescriptors;
use super::*;
use crate::spawner::{ChildCommand, ChildValue, LaunchChild, Program, Stream as LaunchStream};
use seeddesk_core::sandbox::USER_NAMESPACE_EXEC;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, PoisonError};

/// The Bubblewrap every X server sandbox is started with: the host package's
/// one exact path, as for sandboxed applications.
const BUBBLEWRAP_PATH: &str = "/usr/bin/bwrap";

/// The top-level directories a merged `/usr` turns into links.
const SYSTEM_ALIASES: [&str; 4] = ["/bin", "/lib", "/lib64", "/sbin"];

/// What the server reads from `/etc` besides the graphics drivers'
/// configuration ([`gpu_bind_arguments`]): the loader's cache, the font
/// configuration and the distribution's driver alternatives.
const READ_ONLY_SYSTEM_CONFIGURATION: [&str; 4] = [
    "/etc/ld.so.cache",
    "/etc/alternatives",
    "/etc/fonts",
    "/var/cache/fontconfig",
];

const SANDBOX_HOME: &str = "/tmp";
/// Where the graphics drivers keep their caches, inside the private `/tmp`.
const SANDBOX_CACHE: &str = "/tmp/cache";
/// The server's runtime directory, inside its private `/run`. Its compiled
/// keymaps are written here.
const SANDBOX_RUNTIME: &str = "/run/x-server";

/// The machine an X server sandbox is built from: where its device nodes and
/// its system directories are looked up. Tests name directories of their
/// own.
pub(super) struct XServerSandboxHost<'a> {
    pub(super) bubblewrap: &'a Path,
    pub(super) userns_exec: &'a Path,
    pub(super) dev_root: &'a Path,
    pub(super) system_root: &'a Path,
}

impl XServerSandboxHost<'static> {
    pub(super) fn machine() -> Self {
        Self {
            bubblewrap: Path::new(BUBBLEWRAP_PATH),
            userns_exec: Path::new(USER_NAMESPACE_EXEC),
            dev_root: Path::new("/dev"),
            system_root: Path::new("/"),
        }
    }
}

pub(super) struct ConfinedXServerStart {
    pub(super) launch: ChildCommand<'static>,
    pub(super) descriptors: XServerDescriptors,
    pub(super) server: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) destination: PathBuf,
}

type StartRequest = (
    ConfinedXServerStart,
    std::sync::mpsc::SyncSender<Result<LaunchChild>>,
);

/// Starts the X server sandbox from a single broker-lived thread. Linux triggers bwrap
/// --die-with-parent when the spawning thread exits, so spawning from short-lived worker threads
/// would prematurely kill the sandbox.
pub(super) fn start_confined_x_server(start: ConfinedXServerStart) -> Result<LaunchChild> {
    static STARTER: Mutex<Option<std::sync::mpsc::Sender<StartRequest>>> = Mutex::new(None);
    let (reply, answer) = std::sync::mpsc::sync_channel(1);
    {
        let mut starter = STARTER.lock().unwrap_or_else(PoisonError::into_inner);
        if starter.is_none() {
            let (sender, requests) = std::sync::mpsc::channel::<StartRequest>();
            thread::Builder::new()
                .name("seeddesk-x-servers".to_owned())
                .spawn(move || {
                    for (start, reply) in requests {
                        let _ = reply.send(start_in_this_thread(start));
                    }
                })
                .context("start the thread X servers are started from")?;
            *starter = Some(sender);
        }
        starter
            .as_ref()
            .expect("the starter was set immediately above")
            .send((start, reply))
            .map_err(|_| anyhow!("the thread X servers are started from has ended"))?;
    }
    answer
        .recv()
        .map_err(|_| anyhow!("the thread X servers are started from has ended"))?
}

fn start_in_this_thread(start: ConfinedXServerStart) -> Result<LaunchChild> {
    let ConfinedXServerStart {
        launch,
        descriptors,
        server,
        runtime,
        destination,
    } = start;
    let account = sandbox_account_file()?;
    let mut launch: ChildCommand<'_> = launch;
    descriptors.hand_over(&mut launch);
    confine_x_server_launch(
        &mut launch,
        &server,
        &XServerSandboxHost::machine(),
        account.as_fd(),
    )?;
    let child = crate::spawner::spawn(
        &launch,
        &runtime,
        &destination,
        crate::spawner::Streams {
            input: LaunchStream::Null,
            output: LaunchStream::Null,
            error: LaunchStream::Inherit,
        },
    )
    .context("start the X server's sandbox")?;
    // The server holds its own copies now; the broker's close here, before
    // anything waits for the server to say it is ready.
    drop(launch);
    drop(descriptors);
    drop(account);
    Ok(child)
}

/// Wraps server launch in Bubblewrap while preserving arguments, inherited fds, and environment;
/// bwrap passes them through and overrides sandbox-specific variables itself.
pub(super) fn confine_x_server_launch(
    launch: &mut ChildCommand<'_>,
    server: &Path,
    host: &XServerSandboxHost<'_>,
    account: BorrowedFd<'_>,
) -> Result<()> {
    ensure!(
        is_executable_file(host.bubblewrap),
        "the X server runs in a sandbox, and Bubblewrap is not installed at {}",
        host.bubblewrap.display()
    );
    let mut prefix = Vec::<OsString>::new();
    let program = if is_executable_file(host.userns_exec) {
        // The host package's entry lets this account's Bubblewrap make a user
        // namespace where the distribution restricts that.
        prefix.push(host.bubblewrap.as_os_str().to_owned());
        host.userns_exec
    } else {
        host.bubblewrap
    };
    prefix.extend(x_server_sandbox_arguments(server, host)?);
    let mut arguments = prefix.into_iter().map(ChildValue::from).collect::<Vec<_>>();
    // The account's own entry, from an anonymous file the sandbox copies, so
    // the server can name the one user its local access is limited to.
    arguments.push(ChildValue::from("--ro-bind-data"));
    arguments.push(ChildValue::opened_number(account)?);
    arguments.push(ChildValue::from("/etc/passwd"));
    arguments.push(ChildValue::from("--"));
    arguments.push(ChildValue::from(server));
    launch.set_program(Program::path(program));
    launch.insert_args(0, arguments)?;
    Ok(())
}

/// Synthesizes a single-line /etc/passwd for the server UID. Xwayland resolves local client access
/// via getpwuid(getuid()) and refuses all clients without an entry, while host /etc/passwd must
/// stay hidden and lacks directory/systemd-homed accounts.
pub(super) fn sandbox_account_entry(user: &str, uid: u32, gid: u32) -> Result<String> {
    ensure!(
        !user.is_empty()
            && !user
                .chars()
                .any(|character| character == ':' || character.is_control()),
        "the account's name cannot stand in a passwd entry"
    );
    Ok(format!(
        "{user}:x:{uid}:{gid}::{SANDBOX_HOME}:/usr/sbin/nologin\n"
    ))
}

/// An anonymous file holding [`sandbox_account_entry`] for this process's
/// account, positioned at its start for Bubblewrap to read.
fn sandbox_account_file() -> Result<OwnedFd> {
    use std::io::{Seek as _, Write as _};
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let account = seeddesk_core::authentication::identity::by_uid(uid)?;
    let entry = sandbox_account_entry(&account.user, account.uid, account.gid)?;
    // SAFETY: the name is a valid C string; the call creates a descriptor.
    let fd =
        unsafe { libc::memfd_create(c"seeddesk-x-server-account".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).context("hold the X server's account entry");
    }
    // SAFETY: memfd_create returned a new descriptor that nothing else owns.
    let mut file = fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.write_all(entry.as_bytes())
        .and_then(|()| file.rewind())
        .context("hold the X server's account entry")?;
    Ok(OwnedFd::from(file))
}

pub(super) fn x_server_sandbox_arguments(
    server: &Path,
    host: &XServerSandboxHost<'_>,
) -> Result<Vec<OsString>> {
    let mut args = Vec::<OsString>::with_capacity(96);
    let push = |args: &mut Vec<OsString>, s: &str| args.push(OsString::from(s));
    let push_path = |args: &mut Vec<OsString>, p: &Path| args.push(p.as_os_str().to_owned());

    for flag in [
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--cap-drop",
        "ALL",
    ] {
        push(&mut args, flag);
    }

    for flag in [
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/run",
    ] {
        push(&mut args, flag);
    }
    push(&mut args, "--perms");
    push(&mut args, "0700");
    push(&mut args, "--dir");
    push(&mut args, SANDBOX_RUNTIME);

    push(&mut args, "--ro-bind");
    push(&mut args, "/usr");
    push(&mut args, "/usr");
    for alias in SYSTEM_ALIASES {
        let path = host.system_root.join(alias.trim_start_matches('/'));
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)
                .with_context(|| format!("read the system link {}", path.display()))?;
            push(&mut args, "--symlink");
            push_path(&mut args, &target);
            push(&mut args, alias);
        } else if metadata.is_dir() {
            push(&mut args, "--ro-bind");
            push(&mut args, alias);
            push(&mut args, alias);
        }
    }
    for path in READ_ONLY_SYSTEM_CONFIGURATION {
        push(&mut args, "--ro-bind-try");
        push(&mut args, path);
        push(&mut args, path);
    }

    push(&mut args, "--ro-bind");
    push_path(&mut args, server);
    push_path(&mut args, server);

    args.extend(gpu_bind_arguments(host.dev_root));

    for (name, value) in [
        ("HOME", SANDBOX_HOME),
        ("XDG_CACHE_HOME", SANDBOX_CACHE),
        ("XDG_RUNTIME_DIR", SANDBOX_RUNTIME),
    ] {
        push(&mut args, "--setenv");
        push(&mut args, name);
        push(&mut args, value);
    }
    push(&mut args, "--chdir");
    push(&mut args, "/");
    Ok(args)
}

fn is_executable_file(path: &Path) -> bool {
    use rustix::fs::{accessat, Access, AtFlags, CWD};
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
        && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

/// Whether an X server's drawing came up on the graphics card, judged once
/// its window manager is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum XAcceleration {
    Accelerated,
    /// The machine has no graphics card the desktop renders on, so the server
    /// draws in software as expected.
    NoGraphicsCard,
    /// The machine has a graphics card, and the server could not draw on it.
    Unavailable,
}

impl XAcceleration {
    /// Judges acceleration from GPU presence and DRI3 support. Xwayland advertises DRI3 only when
    /// its glamor GPU renderer initializes; without it all X11 apps fall back to software.
    pub(super) fn judge(graphics_card: bool, offers_dri3: bool) -> Self {
        match (offers_dri3, graphics_card) {
            (true, _) => Self::Accelerated,
            (false, false) => Self::NoGraphicsCard,
            (false, true) => Self::Unavailable,
        }
    }

    /// The verdict's name in the journal.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Accelerated => "accelerated",
            Self::NoGraphicsCard => "no_graphics_card",
            Self::Unavailable => "unavailable",
        }
    }
}

pub(super) fn x_acceleration_unavailable_notice() -> DesktopEvent {
    DesktopEvent::OperationalNotice {
        summary: "X11 programs run without graphics acceleration".to_owned(),
        body: "The display server for older X11 programs could not use this computer's graphics card, so those programs draw in software and can be slow. Wayland programs and the desktop itself are not affected. The X server's own message in the session journal says why.".to_owned(),
    }
}

#[cfg(test)]
#[path = "x_server_sandbox_tests.rs"]
mod tests;
