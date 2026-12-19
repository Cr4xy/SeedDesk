//! Account-side uninstall support. Privileged host uninstall lives solely in
//! `root/controller/`; this binary runs only unprivileged account removal and
//! advisory discovery after root drops credentials.
use anyhow::{ensure, Context, Result};
use clap::Args;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "uninstall/account.rs"]
pub(crate) mod account;
#[path = "uninstall/advisory.rs"]
pub(crate) mod advisory;
#[path = "uninstall/dependents.rs"]
mod dependents;

const SOCKET: &str = "seeddesk-launcher.socket";
const CONFIG_LIMIT: u64 = 1024 * 1024;

#[derive(Args, Clone, Debug, Default)]
pub(crate) struct Options {
    /// Print the complete plan without changing anything.
    #[arg(long)]
    dry_run: bool,
    /// Only remove SeedDesk from the login screen and turn off its launcher.
    #[arg(long, conflicts_with = "purge")]
    disable: bool,
    /// Also remove the person's desktop state.
    #[arg(long, conflicts_with = "disable")]
    purge: bool,
    /// Confirm the printed plan without a terminal prompt.
    #[arg(long)]
    yes: bool,
}

trait Host {
    fn command(&mut self, program: &str, arguments: &[&str]) -> Result<String>;
}

struct SystemHost;

impl Host for SystemHost {
    fn command(&mut self, program: &str, arguments: &[&str]) -> Result<String> {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .current_dir("/")
            .stdin(Stdio::null());
        // Retain Rust's exec-error pipe until exec, then leave only stdio.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command
            .output()
            .with_context(|| format!("run {program} {}", arguments.join(" ")))?;
        ensure!(
            output.status.success(),
            "{program} {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        String::from_utf8(output.stdout).context("a host command returned unreadable text")
    }
}

struct Root<'a> {
    path: &'a Path,
    owner: fn(u32) -> bool,
}

impl Root<'_> {
    // Use O_NONBLOCK to avoid blocking on a substituted FIFO and O_NOFOLLOW to reject symlinks.
    fn directory(&self, absolute: &str) -> Result<Option<File>> {
        self.at(absolute)?;
        let mut directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.path)?;
        for part in Path::new(absolute).strip_prefix("/")?.components() {
            let name = std::ffi::CString::new(part.as_os_str().as_bytes())?;
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY
                        | libc::O_DIRECTORY
                        | libc::O_NOFOLLOW
                        | libc::O_NONBLOCK
                        | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(error)
                    .with_context(|| format!("open directory {absolute} without following links"));
            }
            directory = unsafe { File::from_raw_fd(fd) };
        }
        Ok(Some(directory))
    }

    fn regular(&self, absolute: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        self.read_regular(absolute, limit, false)
    }

    fn read_regular(&self, absolute: &str, limit: u64, protected: bool) -> Result<Option<Vec<u8>>> {
        if protected && !self.fence(absolute)? {
            return Ok(None);
        }
        let path = Path::new(absolute);
        self.at(absolute)?;
        let Some(parent) = self.directory(
            path.parent()
                .context("file has no parent")?
                .to_str()
                .context("invalid parent")?,
        )?
        else {
            return Ok(None);
        };
        let name =
            std::ffi::CString::new(path.file_name().context("file has no name")?.as_bytes())?;
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("read {absolute} without following links"));
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "{absolute} is not a regular file");
        if protected {
            ensure!(
                (self.owner)(metadata.uid()) && metadata.mode() & 0o022 == 0,
                "{absolute} is not a protected root-owned unit file"
            );
        }
        ensure!(
            metadata.len() <= limit,
            "{absolute} exceeds the inspection size limit"
        );
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "{absolute} exceeds the inspection size limit"
        );
        Ok(Some(bytes))
    }

    fn at(&self, absolute: &str) -> Result<PathBuf> {
        let path = Path::new(absolute);
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
            "cannot inspect an invalid absolute path: {absolute}"
        );
        Ok(self.path.join(path.strip_prefix("/")?))
    }

    fn fence(&self, absolute: &str) -> Result<bool> {
        crate::footprint::check_directory(
            self.path,
            Path::new(absolute)
                .parent()
                .context("path has no parent")?
                .to_str()
                .context("path is not readable")?,
            self.owner,
            false,
        )
    }
}

// Do not read root-private legacy login records in the unprivileged account phase.
fn running_logins(host: &mut impl Host) -> Result<bool> {
    for unit in [
        "seeddesk.service",
        "seeddesk-login.service",
        "seeddesk-restart.service",
        "seeddesk-background-work.service",
    ] {
        let state = host.command(
            seeddesk::SYSTEMCTL_PATH,
            &["show", "--property=ActiveState", "--value", "--", unit],
        )?;
        if !matches!(state.trim(), "inactive" | "failed") {
            return Ok(true);
        }
    }
    let launchers = host.command(
        seeddesk::SYSTEMCTL_PATH,
        &[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "seeddesk-launcher@*.service",
            "seeddesk-login@*.service",
        ],
    )?;
    for line in launchers.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(
            fields.len() >= 4
                && (fields[0].starts_with("seeddesk-launcher@")
                    || fields[0].starts_with("seeddesk-login@"))
                && fields[0].ends_with(".service"),
            "systemd could not describe a SeedDesk login or launcher"
        );
        if !matches!(fields[2], "inactive" | "failed") {
            return Ok(true);
        }
    }
    let logins = host.command(
        crate::preflight::host::LOGINCTL_PATH,
        &["list-sessions", "--no-legend", "--no-pager"],
    )?;
    for line in logins.lines() {
        let id = line
            .split_whitespace()
            .next()
            .context("logind could not describe a login")?;
        ensure!(
            seeddesk::login_session::valid_session_id(id),
            "logind returned an invalid login name"
        );
        let detail = host.command(
            crate::preflight::host::LOGINCTL_PATH,
            &[
                "show-session",
                id,
                "--property=Desktop",
                "--property=Service",
                "--no-pager",
            ],
        )?;
        if detail.lines().any(|line| {
            line.strip_prefix("Desktop=").is_some_and(|desktop| {
                desktop
                    .split(':')
                    .any(|name| name.eq_ignore_ascii_case("seeddesk"))
            }) || line == "Service=seeddesk-login"
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn same_filesystem(parent: &File, directory: &File) -> Result<bool> {
    if parent.metadata()?.dev() != directory.metadata()?.dev() {
        return Ok(false);
    }
    // Compare fdinfo mount IDs because bind mounts can share the parent's st_dev.
    fn mount_id(file: &File) -> Result<String> {
        let contents = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        Ok(contents
            .lines()
            .find_map(|line| line.strip_prefix("mnt_id:\t"))
            .context("could not check the removal filesystem boundary")?
            .to_owned())
    }
    Ok(mount_id(parent)? == mount_id(directory)?)
}

fn remove_at(
    parent: &File,
    name: &std::ffi::OsStr,
    absolute: &str,
    removed: &mut Vec<String>,
) -> Result<()> {
    remove_at_with(parent, name, absolute, removed, &mut |_, _, _| Ok(()))
}

fn remove_at_with(
    parent: &File,
    name: &std::ffi::OsStr,
    absolute: &str,
    removed: &mut Vec<String>,
    before_open: &mut impl FnMut(&File, &std::ffi::OsStr, &str) -> Result<()>,
) -> Result<()> {
    let name_c = std::ffi::CString::new(name.as_bytes())?;
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: the directory descriptor and NUL-terminated leaf are live;
    // AT_SYMLINK_NOFOLLOW observes the link itself, never its target.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name_c.as_ptr(),
            &mut metadata,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(error).with_context(|| format!("inspect {absolute} before removal"));
    }
    let is_directory = metadata.st_mode & libc::S_IFMT == libc::S_IFDIR;
    if is_directory {
        before_open(parent, name, absolute)?;
        ensure!(
            metadata.st_dev == parent.metadata()?.dev(),
            "Keep mounted subtree {absolute}; unmount it before uninstalling. Nothing inside it was removed"
        );
        // SAFETY: openat returns a newly owned descriptor. NOFOLLOW refuses a
        // directory replaced by a symlink between inspection and opening.
        let descriptor = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        ensure!(
            descriptor >= 0,
            "cannot safely open {absolute} for removal: {}",
            io::Error::last_os_error()
        );
        let directory = unsafe { File::from_raw_fd(descriptor) };
        let opened = directory.metadata()?;
        ensure!(
            opened.dev() == metadata.st_dev && opened.ino() == metadata.st_ino,
            "{absolute} changed before removal; its replacement was kept"
        );
        ensure!(
            same_filesystem(parent, &directory)?,
            "Keep mounted subtree {absolute}; unmount it before uninstalling"
        );
        // This proc link refers only to our pinned descriptor, never to a
        // user-selected symlink. Each child is again opened relative to it.
        // descriptor-path: in-process lists this process's own pinned directory
        let mut children = fs::read_dir(format!("/proc/self/fd/{descriptor}"))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        // Unlink `.lock` files strictly after every non-lock sibling so
        // held locks keep mutual exclusion until the files they guard are gone.
        children.sort_by(|a, b| {
            a.as_bytes()
                .ends_with(b".lock")
                .cmp(&b.as_bytes().ends_with(b".lock"))
                .then_with(|| a.cmp(b))
        });
        for child in children {
            let printed = child
                .to_str()
                .context("a removed SeedDesk path cannot be printed")?;
            remove_at_with(
                &directory,
                &child,
                &format!("{absolute}/{printed}"),
                removed,
                before_open,
            )?;
        }
        let current = directory.metadata()?;
        let mut named: libc::stat = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe {
                libc::fstatat(
                    parent.as_raw_fd(),
                    name_c.as_ptr(),
                    &mut named,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0
                && named.st_dev == current.dev()
                && named.st_ino == current.ino(),
            "{absolute} changed during removal; its replacement was left alone"
        );
    }
    // SAFETY: unlinkat never follows a leaf link; AT_REMOVEDIR removes only
    // the empty directory whose identity was reconfirmed above.
    let flags = if is_directory { libc::AT_REMOVEDIR } else { 0 };
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name_c.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("remove {absolute}"));
    }
    removed.push(absolute.to_owned());
    Ok(())
}

fn confirm(
    options: &Options,
    terminal: bool,
    input: &mut impl io::BufRead,
    output: &mut impl Write,
) -> Result<()> {
    if options.yes {
        return Ok(());
    }
    ensure!(
        terminal,
        "Nothing was changed. Confirmation needs a terminal; use --yes only after reviewing --dry-run."
    );
    write!(output, "Apply this uninstall plan? Type yes to continue: ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    ensure!(
        answer.trim() == "yes",
        "Nothing was changed; uninstall was not confirmed."
    );
    Ok(())
}
