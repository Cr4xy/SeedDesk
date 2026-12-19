//! One sandbox for running an external program on a file nobody vouches for:
//! a picture an application handed over, an archive, a document to preview.
//!
//! The program runs inside bubblewrap, a declared runtime requirement, with no
//! network and no other namespace shared with its caller, no capabilities, a
//! cleared environment, a session of its own and SeedDesk's kernel wall
//! ([`seeddesk_wait::kernel_wall`], refusing kernel keyring calls, `io_uring`,
//! file-opening/reading watches, `POSIX_FADV_DONTNEED` page eviction, socket
//! families outside local/IPv4/IPv6/netlink and non-native
//! architectures), and it dies with the process that started bubblewrap. It sees only the installed system read-only —
//! `/usr`, the host's `/bin`, `/lib` and `/lib64` aliases, the loader's cache
//! and the `/etc/alternatives` links Debian-family hosts resolve some system
//! libraries through — private `/proc`, `/dev` and `/tmp`, at most one
//! read-write directory its caller names, its inputs and any read-only
//! directories its caller hands it. Each input is a read-only view of exactly
//! the object its caller opened, at `/input/<name>` under a name the caller
//! chooses: bubblewrap binds what the descriptor points at and closes the
//! descriptor before the program starts, so the program holds nothing on the
//! input's own, possibly writable, host mount and cannot change the input. A
//! check inside the sandbox ([`CHANGED`]) compares every place bound from a
//! descriptor with the object the caller holds, and the program starts only
//! when all of them match. A
//! read-only directory is handed over the same way, at a path its caller
//! chooses, for reference data the program reads beside its inputs, such as
//! the person's own file-type definitions. A read-only data file
//! ([`ToolSandbox::read_only_data`]) lies on top of a file inside one of those
//! directories: the program sees exactly the bytes its caller gave, read-only,
//! at that path, copied by bubblewrap before the program starts, in place of
//! the file the directory holds there. The path must already exist in that
//! directory, or bubblewrap refuses to start and nothing runs. Its own root is
//! read-only, so it
//! writes only in that one directory and its private `/tmp` and `/dev`. No
//! home directory, `/run`, host `/tmp` or other host path is visible beyond
//! what its caller hands it, so a name inside the input, such as a playlist
//! entry or a linked resource, reaches nothing, and nothing can be fetched.
//!
//! Everything that makes the sandbox is in bubblewrap's argument vector, so a
//! launcher that rebuilds a command from its program, arguments and
//! environment, as the Mutator's contained runner does, keeps all of it.
//! Handing over descriptors ([`ToolSandbox::input`],
//! [`ToolSandbox::read_only_directory`], [`ToolSandbox::read_only_data`],
//! [`ToolSandbox::held_output_directory`]), the kernel wall
//! ([`seeddesk_wait::kernel_wall`])
//! and resource limits
//! ([`ToolSandbox::limit`]) act between fork and exec instead; a caller whose
//! launcher places descriptors itself names them with
//! [`ToolSandbox::placed_input`] and [`ToolSandbox::placed_kernel_wall`].
//!
//! Resource limits are each caller's own: this crate imposes none, so no
//! caller inherits another's bound on the person's content.

use std::{
    ffi::{OsStr, OsString},
    io,
    os::fd::{AsFd, AsRawFd, OwnedFd, RawFd},
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus},
};

/// Bubblewrap, a declared runtime requirement (`application-sandbox`).
pub const BUBBLEWRAP: &str = "/usr/bin/bwrap";

/// Must match USER_NAMESPACE_EXEC in src/locations.conf and
/// seeddesk_core::sandbox::namespace_command.
pub const USER_NAMESPACE_EXEC: &str = "/usr/lib/seeddesk/userns/seeddesk-userns-exec";

/// Host paths the program sees read-only, at the same name, when they exist.
/// A symbolic link is recreated as the same link rather than bound, so merged
/// `/usr` hosts keep their aliases into `/usr`.
const SYSTEM: [&str; 3] = ["/bin", "/lib", "/lib64"];

/// Single files and directories of `/etc` the dynamic loader needs.
const LOADER: [&str; 2] = ["/etc/ld.so.cache", "/etc/alternatives"];

/// The shell that checks the bound places inside, part of the `/usr` every
/// sandbox shows.
const SHELL: &str = "/usr/bin/sh";

const INPUTS: &str = "/input";

/// Top-level names the sandbox itself provides, which a writable directory
/// may not replace.
const RESERVED: [&str; 9] = [
    "usr", "bin", "lib", "lib64", "etc", "proc", "dev", "tmp", "input",
];

/// Line written to stderr by the pre-exec check when a descriptor-bound path no longer matches its
/// held object. Shares stderr with the sandboxed program, so it only chooses user-facing failure
/// text.
pub const CHANGED: &str =
    "SeedDesk: a file or folder this program was given was changed before it could start, so it was not started.";

/// The exit status beside [`CHANGED`], for callers that keep no standard error.
const CHANGED_STATUS: i32 = 77;

pub fn changed(status: ExitStatus) -> bool {
    status.code() == Some(CHANGED_STATUS)
}

/// Verifies dev:ino of finished bwrap mounts (some bwrap versions resolve /proc fd paths late);
/// also compiled into SDScheduler as held_places_check.inc.
const CHECK: &str = include_str!("held_places_check.sh");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    /// The object `descriptor` points at, as the check inside a sandbox
    /// compares it with the place bound from that descriptor.
    pub fn of_descriptor(descriptor: impl std::os::fd::AsFd) -> io::Result<Self> {
        Ok(Self::of(&rustix::fs::fstat(descriptor)?))
    }

    fn of(status: &rustix::fs::Stat) -> Self {
        Self {
            device: status.st_dev,
            inode: status.st_ino,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    /// Bytes of virtual address space.
    AddressSpace,
    /// Seconds of processor time.
    Cpu,
    /// Bytes in any one file the program writes.
    FileSize,
    /// Bytes of a core dump; zero writes none.
    CoreDump,
}

impl Resource {
    fn kernel(self) -> rustix::process::Resource {
        use rustix::process::Resource as Kernel;
        match self {
            Self::AddressSpace => Kernel::As,
            Self::Cpu => Kernel::Cpu,
            Self::FileSize => Kernel::Fsize,
            Self::CoreDump => Kernel::Core,
        }
    }
}

#[derive(Debug)]
enum Writable {
    /// By its host path, which bubblewrap resolves again when it starts.
    Named(PathBuf),
    Held(RawFd, Identity),
}

/// How one program is run on untrusted input. Build it, then take the
/// [`Command`] it describes with [`ToolSandbox::command`]; the caller owns
/// spawning, waiting, cancellation and reaping as for any child.
#[derive(Debug)]
pub struct ToolSandbox {
    program: PathBuf,
    arguments: Vec<OsString>,
    environment: Vec<(OsString, OsString)>,
    /// Each input's descriptor number in bubblewrap, the object it points at
    /// and its name inside.
    inputs: Vec<(RawFd, Identity, OsString)>,
    directories: Vec<(RawFd, Identity, PathBuf)>,
    data: Vec<(RawFd, PathBuf)>,
    /// The duplicates this sandbox hands over itself.
    handed_over: Vec<OwnedFd>,
    writable: Vec<(Writable, PathBuf)>,
    /// Extra bubblewrap mount arguments emitted directly before `--remount-ro /`.
    extra_mounts: Vec<OsString>,
    /// Descriptor number a caller's own launcher places the kernel wall at.
    placed_kernel_wall: Option<RawFd>,
    limits: Vec<(Resource, u64)>,
    scratch: Option<u64>,
}

impl ToolSandbox {
    /// `program` is an absolute path inside the visible system, such as
    /// `/usr/bin/ffmpeg`.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            arguments: Vec::new(),
            environment: Vec::new(),
            inputs: Vec::new(),
            directories: Vec::new(),
            data: Vec::new(),
            handed_over: Vec::new(),
            writable: Vec::new(),
            extra_mounts: Vec::new(),
            placed_kernel_wall: None,
            limits: Vec::new(),
            scratch: None,
        }
    }

    pub fn arg(&mut self, argument: impl AsRef<OsStr>) -> &mut Self {
        self.arguments.push(argument.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for argument in arguments {
            self.arg(argument);
        }
        self
    }

    /// Set one variable in the program's otherwise empty environment.
    /// Bubblewrap adds `PWD`, and a program given anything by descriptor may
    /// see what the system's `sh` adds, such as bash's `SHLVL` and `_`.
    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.environment
            .push((name.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Mounts file read-only at /input/<name> (single component, host path hidden) via a duped fd
    /// kept until Command is dropped. Nothing re-resolves the host path; bwrap refuses unlinked
    /// files and the pre-exec check refuses object mismatches ([`CHANGED`]).
    pub fn input(&mut self, file: &impl AsFd, name: impl AsRef<OsStr>) -> io::Result<PathBuf> {
        let inside = input_path(name.as_ref())?;
        let duplicate = rustix::io::fcntl_dupfd_cloexec(file, 3)?;
        let identity = Identity::of(&rustix::fs::fstat(&duplicate)?);
        self.inputs
            .push((duplicate.as_raw_fd(), identity, name.as_ref().to_owned()));
        self.handed_over.push(duplicate);
        Ok(inside)
    }

    /// [`ToolSandbox::input`] for a launcher that places `file`'s descriptor
    /// at `number` in bubblewrap itself, as the Mutator's contained runner
    /// does for a spawner slot.
    pub fn placed_input(
        &mut self,
        number: RawFd,
        file: &impl AsFd,
        name: impl AsRef<OsStr>,
    ) -> io::Result<PathBuf> {
        let inside = input_path(name.as_ref())?;
        let identity = Identity::of(&rustix::fs::fstat(file)?);
        self.inputs
            .push((number, identity, name.as_ref().to_owned()));
        Ok(inside)
    }

    /// Name `number` for `--add-seccomp-fd` without adding a fork-to-exec hook,
    /// for a launcher that places [`seeddesk_wait::kernel_wall::descriptor`] at
    /// that descriptor slot itself.
    pub fn placed_kernel_wall(&mut self, number: RawFd) -> &mut Self {
        self.placed_kernel_wall = Some(number);
        self
    }

    /// Emit `arguments`, in order, directly before the final `--remount-ro /`
    /// without requiring the caller to rebuild the finished [`Command`] and
    /// lose its fork-to-exec hooks.
    pub fn mounts_before_remount<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for argument in arguments {
            self.extra_mounts.push(argument.as_ref().to_owned());
        }
        self
    }

    /// Give the program `directory`, a directory the caller opened, read-only
    /// at `inside`, an absolute path below a new top-level name, such as
    /// `/data/home/mime`. As with an input, the program sees the very object
    /// the caller opened, through a private duplicate of its descriptor, and
    /// the program does not start on any other ([`CHANGED`]). Everything below
    /// the directory is visible to the program, so hand over only the
    /// directory it needs.
    pub fn read_only_directory(
        &mut self,
        directory: &impl AsFd,
        inside: impl Into<PathBuf>,
    ) -> io::Result<&mut Self> {
        let status = rustix::fs::fstat(directory)?;
        if !rustix::fs::FileType::from_raw_mode(status.st_mode).is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a read-only directory of a sandboxed program must be a directory",
            ));
        }
        let duplicate = rustix::io::fcntl_dupfd_cloexec(directory, 3)?;
        self.directories
            .push((duplicate.as_raw_fd(), Identity::of(&status), inside.into()));
        self.handed_over.push(duplicate);
        Ok(self)
    }

    /// Target at inside must already exist in that read-only directory, or bwrap refuses to start.
    pub fn read_only_data(
        &mut self,
        bytes: &[u8],
        inside: impl Into<PathBuf>,
    ) -> io::Result<&mut Self> {
        use std::io::{Seek, Write};
        let memory =
            rustix::fs::memfd_create("seeddesk-sandbox-data", rustix::fs::MemfdFlags::CLOEXEC)?;
        let mut file = std::fs::File::from(memory);
        file.write_all(bytes)?;
        // Bubblewrap copies from the descriptor's position to its end.
        file.rewind()?;
        // Kept at 3 or above, so the child's standard streams never take its
        // number.
        let duplicate = rustix::io::fcntl_dupfd_cloexec(&file, 3)?;
        self.data.push((duplicate.as_raw_fd(), inside.into()));
        self.handed_over.push(duplicate);
        Ok(self)
    }

    /// Mounts host read-write at inside (a new top-level name, used as working directory).
    /// Bubblewrap re-resolves host and follows links there at start, so use only in non-renameable
    /// private paths; otherwise use [`ToolSandbox::held_output_directory`].
    pub fn output_directory(
        &mut self,
        host: impl Into<PathBuf>,
        inside: impl Into<PathBuf>,
    ) -> &mut Self {
        self.writable
            .push((Writable::Named(host.into()), inside.into()));
        self
    }

    /// Fd-pinned variant of [`ToolSandbox::output_directory`] for directories beside other people's
    /// files. Dupes directory's fd and verifies the mounted object inside the sandbox before launch
    /// ([`CHANGED`]).
    pub fn held_output_directory(
        &mut self,
        directory: &impl AsFd,
        inside: impl Into<PathBuf>,
    ) -> io::Result<&mut Self> {
        let status = rustix::fs::fstat(directory)?;
        if !rustix::fs::FileType::from_raw_mode(status.st_mode).is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the writable directory of a sandboxed program must be a directory",
            ));
        }
        let duplicate = rustix::io::fcntl_dupfd_cloexec(directory, 3)?;
        self.writable.push((
            Writable::Held(duplicate.as_raw_fd(), Identity::of(&status)),
            inside.into(),
        ));
        self.handed_over.push(duplicate);
        Ok(self)
    }

    /// Bound `resource` for bubblewrap and the program at `maximum`, or at
    /// the caller's own lower limit, which is never raised.
    pub fn limit(&mut self, resource: Resource, maximum: u64) -> &mut Self {
        self.limits.push((resource, maximum));
        self
    }

    /// Caps in-memory /tmp and /dev/shm at bytes each (the rest of /dev takes no files). Without
    /// this, the kernel allows each memory-backed directory up to half of machine memory.
    pub fn scratch_limit(&mut self, bytes: u64) -> &mut Self {
        self.scratch = Some(bytes);
        self
    }

    /// The command that runs the program in its sandbox. Refused, with the
    /// reason, when bubblewrap or the program is not installed or the
    /// writable directory is unusable; there is no unsandboxed alternative.
    pub fn command(self) -> io::Result<Command> {
        self.command_with_launcher(launcher())
    }

    fn command_with_launcher(self, mut command: Command) -> io::Result<Command> {
        let Self {
            program,
            arguments,
            environment,
            inputs,
            directories,
            data,
            handed_over,
            writable,
            extra_mounts,
            placed_kernel_wall,
            limits,
            scratch,
        } = self;
        for executable in [Path::new(BUBBLEWRAP), &program] {
            if !executable.is_absolute() || !executable.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{} is not installed", executable.display()),
                ));
            }
        }
        let mut names = std::collections::BTreeSet::new();
        if !inputs.iter().all(|(_, _, name)| names.insert(name)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "two inputs of a sandboxed program share one name",
            ));
        }
        if writable.len() > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a sandboxed program has at most one writable directory",
            ));
        }
        read_only_destinations(
            directories.iter().map(|(_, _, inside)| inside.as_path()),
            writable.first().map(|(_, inside)| inside.as_path()),
        )?;
        data_destinations(
            data.iter().map(|(_, inside)| inside.as_path()),
            directories.iter().map(|(_, _, inside)| inside.as_path()),
        )?;
        let (kernel_wall_fd, kernel_wall_placeholder) = match placed_kernel_wall {
            Some(number) => (number, None),
            None => {
                let wall = seeddesk_wait::kernel_wall::descriptor()?;
                let placeholder = rustix::io::fcntl_dupfd_cloexec(&wall, 3)?;
                (placeholder.as_raw_fd(), Some(placeholder))
            }
        };
        let kernel_wall_arg = kernel_wall_fd.to_string();
        command.env_clear().args([
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--add-seccomp-fd",
            kernel_wall_arg.as_str(),
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/usr",
            "/usr",
        ]);
        for path in SYSTEM {
            let Ok(metadata) = std::fs::symlink_metadata(path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                command
                    .arg("--symlink")
                    .arg(std::fs::read_link(path)?)
                    .arg(path);
            } else if metadata.is_dir() {
                command.args(["--ro-bind", path, path]);
            }
        }
        for path in LOADER {
            if Path::new(path).exists() {
                command.args(["--ro-bind", path, path]);
            }
        }
        command.args(["--proc", "/proc", "--dev", "/dev"]);
        match scratch {
            None => {
                command.args(["--tmpfs", "/tmp"]);
            }
            // bwrap only sizes its own tmpfs mounts, so /dev/shm becomes one and /dev takes no
            // files.
            Some(bytes) => {
                let bytes = bytes.to_string();
                command
                    .args(["--size", &bytes, "--tmpfs", "/tmp"])
                    .args(["--size", &bytes, "--tmpfs", "/dev/shm"])
                    .args(["--remount-ro", "/dev"]);
            }
        }
        let mut held: Vec<(PathBuf, Identity)> = Vec::new();
        let inputs = inputs
            .into_iter()
            .map(|(number, identity, name)| (number, identity, Path::new(INPUTS).join(name)));
        for (number, identity, inside) in inputs.chain(directories) {
            command
                .arg("--ro-bind-fd")
                .arg(number.to_string())
                .arg(&inside);
            held.push((inside, identity));
        }
        // Must follow the enclosing directory bind and precede --remount-ro /.
        for (number, inside) in data {
            command
                .arg("--ro-bind-data")
                .arg(number.to_string())
                .arg(inside);
        }
        let mut start = PathBuf::from("/");
        for (host, inside) in writable {
            writable_place(&inside)?;
            match host {
                Writable::Named(host) => {
                    named_writable_directory(&host, &inside)?;
                    command.arg("--bind").arg(host).arg(&inside);
                }
                Writable::Held(number, identity) => {
                    command
                        .arg("--bind-fd")
                        .arg(number.to_string())
                        .arg(&inside);
                    held.push((inside.clone(), identity));
                }
            }
            start = inside;
        }
        command.args(extra_mounts);
        // The sandbox's own root takes no files: the program writes only its
        // private /tmp and /dev and the one directory its caller gave it.
        command.args(["--remount-ro", "/", "--clearenv"]);
        for (name, value) in environment {
            command.arg("--setenv").arg(name).arg(value);
        }
        command.arg("--chdir").arg(start).arg("--");
        check_held_places(&mut command, &held);
        command.arg(program).args(arguments);
        hand_over(&mut command, handed_over);
        if let Some(placeholder) = kernel_wall_placeholder {
            install_kernel_wall(&mut command, placeholder);
        }
        limit_command(&mut command, &limits);
        descriptor_limit::for_child(&mut command);
        Ok(command)
    }
}

/// Probes whether a sandbox can start on this host. Callers use this after a failure to distinguish
/// bubblewrap setup errors (returning bwrap's reason) from program input refusals.
pub fn sandbox_starts() -> io::Result<()> {
    sandbox_starts_within(&seeddesk_wait::Forever)
}

/// [`sandbox_starts`], answering by the time `bound` passes: a caller with a
/// deadline of its own asks this, so a probe that hangs cannot outlast it.
pub fn sandbox_starts_within(bound: &impl seeddesk_wait::Bound) -> io::Result<()> {
    sandbox_probe(bound, ToolSandbox::command)
}

fn sandbox_probe(
    bound: &impl seeddesk_wait::Bound,
    launch: impl FnOnce(ToolSandbox) -> io::Result<Command>,
) -> io::Result<()> {
    use seeddesk_wait::{bounded_output, Bounded, Output};
    // Keep the file named until bwrap exits (unlinked fds cannot be bound) and bind a real ro input
    // so older bwrap isn't missed.
    let input = ProbeInput::new().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not prepare the sandbox's test input: {error}"),
        )
    })?;
    let mut sandbox = ToolSandbox::new("/usr/bin/sh");
    sandbox.args([
        "-c",
        r#"IFS= read -r value < "$1" && [ "$value" = 'SeedDesk sandbox input' ] || {
               echo 'the sandbox could not read its test input' >&2; exit 1;
           }
           if (true >> "$1") 2>/dev/null; then
               echo 'the sandbox could write its read-only test input' >&2; exit 1;
           fi"#,
        "sandbox-probe",
    ]);
    let inside = sandbox.input(&input.file, "probe")?;
    sandbox.arg(inside);
    let mut command = launch(sandbox)?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    // Bubblewrap's reason is one line; a longer one is not a reason.
    let (status, reason) = match bounded_output(&mut command, Output::Stderr, 4096, bound)? {
        Bounded::Finished { status, output } => (status, output),
        Bounded::TooLong => return Err(io::Error::other("the sandbox could not start")),
        Bounded::TimedOut => return Err(io::Error::other("the sandbox did not start in time")),
    };
    if status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&reason);
    Err(io::Error::other(match reason.trim() {
        "" => format!("the sandbox could not start ({status})"),
        reason => format!("the sandbox could not start: {reason}"),
    }))
}

/// A small, exclusively created named file, removed on every probe exit.
/// Only this process opens it for writing, before handing a read-only copy
/// to bubblewrap. No temporary-file dependency reaches every sandbox caller.
struct ProbeInput {
    path: PathBuf,
    file: std::fs::File,
}

impl ProbeInput {
    fn new() -> io::Result<Self> {
        use std::{
            io::{Read, Write},
            os::unix::fs::OpenOptionsExt,
        };
        let mut nonce = [0; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let path = std::env::temp_dir().join(format!(
            "seeddesk-sandbox-probe-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        // Install cleanup before either writing or reopening can fail.
        let mut input = Self { path, file: writer };
        input.file.write_all(b"SeedDesk sandbox input\n")?;
        input.file = std::fs::File::open(&input.path)?;
        Ok(input)
    }
}

impl Drop for ProbeInput {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Starts bubblewrap through the AppArmor user-namespace exception when executable by this user;
/// otherwise launches bubblewrap directly (as for non-desktop accounts or hosts without the
/// exception).
fn launcher() -> Command {
    launcher_through(Path::new(USER_NAMESPACE_EXEC))
}

fn launcher_through(entry: &Path) -> Command {
    use rustix::fs::{accessat, Access, AtFlags, CWD};
    if entry.is_file() && accessat(CWD, entry, Access::EXEC_OK, AtFlags::EACCESS).is_ok() {
        let mut command = Command::new(entry);
        command.arg(BUBBLEWRAP);
        command
    } else {
        Command::new(BUBBLEWRAP)
    }
}

fn input_path(name: &OsStr) -> io::Result<PathBuf> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(single)), None) if single == name => {
            Ok(Path::new(INPUTS).join(name))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{}: an input's name is one path component",
                Path::new(name).display()
            ),
        )),
    }
}

/// Refuses read-only directory destinations bubblewrap cannot mount in the sandbox root: must be
/// absolute plain-name paths under top-level names not reserved or writable, with none at or below
/// another's read-only mount.
fn read_only_destinations<'a>(
    destinations: impl Iterator<Item = &'a Path> + Clone,
    writable: Option<&Path>,
) -> io::Result<()> {
    for (index, inside) in destinations.clone().enumerate() {
        let refused = |reason: &str| {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: {reason}", inside.display()),
            ))
        };
        let mut components = inside.components();
        let (Some(Component::RootDir), Some(Component::Normal(top))) =
            (components.next(), components.next())
        else {
            return refused(
                "a read-only directory's place is an absolute path, such as /data/mime",
            );
        };
        if !components.all(|component| matches!(component, Component::Normal(_))) {
            return refused("a read-only directory's place is made of plain names");
        }
        if RESERVED.iter().any(|reserved| top == OsStr::new(reserved))
            || writable.is_some_and(|writable| writable.starts_with(Path::new("/").join(top)))
        {
            return refused("the sandbox already provides this directory");
        }
        if destinations
            .clone()
            .take(index)
            .any(|earlier| earlier.starts_with(inside) || inside.starts_with(earlier))
        {
            return refused("two read-only directories share this place");
        }
    }
    Ok(())
}

/// Refuses read-only data file places that do not lie on a file inside one
/// of the read-only directories: each is an absolute path of plain names
/// strictly below the place of one of them, and no two share a place.
fn data_destinations<'a>(
    places: impl Iterator<Item = &'a Path> + Clone,
    directories: impl Iterator<Item = &'a Path> + Clone,
) -> io::Result<()> {
    for (index, inside) in places.clone().enumerate() {
        let refused = |reason: &str| {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: {reason}", inside.display()),
            ))
        };
        let mut components = inside.components();
        if components.next() != Some(Component::RootDir)
            || !components.all(|component| matches!(component, Component::Normal(_)))
        {
            return refused("a read-only data file's place is an absolute path of plain names");
        }
        if !directories
            .clone()
            .any(|directory| inside != directory && inside.starts_with(directory))
        {
            return refused("a read-only data file lies inside one of the read-only directories");
        }
        if places.clone().take(index).any(|earlier| earlier == inside) {
            return refused("two read-only data files share this place");
        }
    }
    Ok(())
}

fn writable_place(inside: &Path) -> io::Result<()> {
    let refused = |reason: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: {reason}", inside.display()),
        ))
    };
    let mut components = inside.components();
    let (Some(Component::RootDir), Some(Component::Normal(name)), None) =
        (components.next(), components.next(), components.next())
    else {
        return refused("a writable directory is a new top-level name, such as /output");
    };
    if RESERVED.iter().any(|reserved| name == OsStr::new(reserved)) {
        return refused("the sandbox already provides this directory");
    }
    Ok(())
}

/// Refuses host writable paths that are not absolute, real directories since bubblewrap follows
/// links at the source; cannot prevent the path from changing after this check.
fn named_writable_directory(host: &Path, inside: &Path) -> io::Result<()> {
    if !host.is_absolute() || !std::fs::symlink_metadata(host)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{}: its host directory must be an absolute, real directory",
                inside.display()
            ),
        ));
    }
    Ok(())
}

/// Prepends [`CHECK`] before the program in command to verify each held mount matches its
/// descriptor's object; on mismatch nothing starts, the sandbox writes [`CHANGED`], and exits with
/// [`changed`] status.
pub fn check_held_places(command: &mut Command, held: &[(PathBuf, Identity)]) {
    if held.is_empty() {
        return;
    }
    command
        .args([SHELL, "-c", CHECK, "check"])
        .arg(held.len().to_string());
    for (inside, identity) in held {
        command
            .arg(inside)
            .arg(format!("{}:{}", identity.device, identity.inode));
    }
}

fn hand_over(command: &mut Command, opened: Vec<OwnedFd>) {
    if opened.is_empty() {
        return;
    }
    // SAFETY: the closure keeps every descriptor alive and performs only
    // async-signal-safe fcntl calls, without allocation or parent-side changes.
    // Nothing between fork and exec moves a descriptor at or above 3.
    unsafe {
        command.pre_exec(move || {
            for file in &opened {
                rustix::io::fcntl_setfd(file, rustix::io::FdFlags::empty())?;
            }
            Ok(())
        });
    }
}

fn install_kernel_wall(command: &mut Command, mut placeholder: OwnedFd) {
    // SAFETY: `kernel_wall::descriptor` and `dup3` allocate nothing and perform
    // only async-signal-safe system calls. Placing a fresh sealed memfd onto
    // `placeholder` on every spawn leaves offset at 0 and clears close-on-exec,
    // so the same `Command` can be spawned repeatedly and precedes `RLIMIT_FSIZE`.
    unsafe {
        command.pre_exec(move || {
            let fresh = seeddesk_wait::kernel_wall::descriptor()?;
            rustix::io::dup3(&fresh, &mut placeholder, rustix::io::DupFlags::empty())?;
            drop(fresh);
            Ok(())
        });
    }
}

/// Bound `command`'s process, and whatever it executes, by `limits`. A limit
/// the caller already has lower is kept; none is ever raised.
pub fn limit_command(command: &mut Command, limits: &[(Resource, u64)]) {
    if limits.is_empty() {
        return;
    }
    let limits = limits
        .iter()
        .map(|&(resource, maximum)| (resource.kernel(), maximum))
        .collect::<Vec<_>>();
    // SAFETY: only getrlimit and setrlimit run between fork and exec, over a
    // vector allocated here, before the fork; nothing is allocated there.
    unsafe {
        command.pre_exec(move || {
            use rustix::process::{getrlimit, setrlimit, Rlimit};
            for &(resource, maximum) in &limits {
                let existing = getrlimit(resource);
                let maximum = existing.maximum.map_or(maximum, |limit| limit.min(maximum));
                let current = existing.current.map_or(maximum, |limit| limit.min(maximum));
                setrlimit(
                    resource,
                    Rlimit {
                        current: Some(current),
                        maximum: Some(maximum),
                    },
                )?;
            }
            Ok(())
        });
    }
}

pub mod descriptor_limit;
pub mod file_type;

#[cfg(test)]
mod tests;
