//! The app-home assembly (`--seeddesk-app-home-assembly`): mounts every bind
//! below a sandboxed app's home before Bubblewrap runs.
//!
//! Every instance of an app shares its home, so a place inside it can change
//! between the broker's preparation ([`super::prepare_home_mount_points`]) and
//! Bubblewrap's lookup of it by name. The broker therefore hands Bubblewrap
//! only the bind of the home itself, and starts this mode in Bubblewrap's
//! place: in a user and mount namespace of its own, it mounts each of the
//! other binds onto its place, opened from the home without following a link,
//! then becomes Bubblewrap, whose bind of the home carries those mounts in.
//! The calls themselves are [`seeddesk_core::mount_assembly`]'s.

use super::*;
use seeddesk_core::mount_assembly::{self, Kind};

/// Early-dispatch CLI flag on the `seeddesk` binary that mounts the binds
/// below a sandboxed app's home, then becomes Bubblewrap
/// ([`run_app_home_assembly`]).
pub const APP_HOME_ASSEMBLY_ARGUMENT: &str = "--seeddesk-app-home-assembly";

/// One bind below the home: `source` is mounted at `place`, relative to the
/// home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssemblyEntry {
    pub(crate) kind: Kind,
    pub(crate) read_only: bool,
    pub(crate) source: PathBuf,
    pub(crate) place: PathBuf,
}

#[derive(Debug)]
pub(crate) struct HomeAssembly {
    pub(crate) home: PathBuf,
    pub(crate) entries: Vec<AssemblyEntry>,
    pub(crate) program: OsString,
    pub(crate) arguments: Vec<OsString>,
}

/// The arguments after [`APP_HOME_ASSEMBLY_ARGUMENT`] for `entries`:
/// `<home> {--folder|--file} {--ro|--rw} <source> <place> … --`, followed by
/// the program the caller appends.
pub(crate) fn home_assembly_arguments(home: &Path, entries: &[AssemblyEntry]) -> Vec<OsString> {
    let mut arguments = Vec::with_capacity(2 + 4 * entries.len());
    arguments.push(home.as_os_str().to_owned());
    for entry in entries {
        arguments.push(OsString::from(match entry.kind {
            Kind::Folder => "--folder",
            Kind::File => "--file",
        }));
        arguments.push(OsString::from(if entry.read_only {
            "--ro"
        } else {
            "--rw"
        }));
        arguments.push(entry.source.as_os_str().to_owned());
        arguments.push(entry.place.as_os_str().to_owned());
    }
    arguments.push(OsString::from("--"));
    arguments
}

pub(crate) fn parse_app_home_assembly_args(arguments: &[OsString]) -> Result<HomeAssembly> {
    let (home, mut rest) = arguments
        .split_first()
        .context("the app-home assembly needs the home folder")?;
    let home = PathBuf::from(home);
    ensure!(
        home.is_absolute(),
        "the app-home assembly needs an absolute home folder, not {}",
        home.display()
    );
    let mut entries = Vec::new();
    loop {
        let Some((first, after)) = rest.split_first() else {
            bail!("the app-home assembly's arguments lack '--' before the program");
        };
        if first == "--" {
            rest = after;
            break;
        }
        let [kind, access, source, place, after @ ..] = rest else {
            bail!("the app-home assembly's entry at {first:?} is incomplete");
        };
        let kind = match kind.to_str() {
            Some("--folder") => Kind::Folder,
            Some("--file") => Kind::File,
            _ => bail!("the app-home assembly does not know {kind:?}"),
        };
        let read_only = match access.to_str() {
            Some("--ro") => true,
            Some("--rw") => false,
            _ => bail!("the app-home assembly does not know {access:?}"),
        };
        let source = PathBuf::from(source);
        ensure!(
            source.is_absolute(),
            "the app-home assembly needs an absolute source, not {}",
            source.display()
        );
        let place = PathBuf::from(place);
        ensure!(
            mount_assembly::is_plain_relative(&place),
            "the app-home assembly's place {} must name something below the home by plain names",
            place.display()
        );
        entries.push(AssemblyEntry {
            kind,
            read_only,
            source,
            place,
        });
        rest = after;
    }
    let (program, arguments) = rest
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .context("the app-home assembly needs a program after '--'")?;
    Ok(HomeAssembly {
        home,
        entries,
        program: program.clone(),
        arguments: arguments.to_vec(),
    })
}

pub(crate) fn changed_while_starting(place: &Path) -> String {
    format!(
        "SeedDesk could not set up {} inside the app's home, because it changed while the app was starting. Close the app's other windows and start it again.",
        place.display()
    )
}

/// Process must still be single-threaded (CLONE_NEWUSER fails otherwise).
pub(crate) fn enter_assembly_namespace() -> Result<()> {
    mount_assembly::enter_namespace().context("enter the app-home assembly's namespace")
}

pub(crate) fn assemble_and_start(
    home: &Path,
    entries: &[AssemblyEntry],
    mut command: Command,
) -> i32 {
    let held = match mount_assembly::open_folder(home) {
        Ok(held) => held,
        Err(error) => {
            eprintln!(
                "SeedDesk could not open the app's home, because it changed while the app was starting. Close the app's other windows and start it again."
            );
            eprintln!("(open {}: {error})", home.display());
            return 1;
        }
    };
    for entry in entries {
        // Open each place after mounting prior entries so nested mounts resolve inside them.
        let mounted = mount_assembly::clone_path(&entry.source)
            .map_err(|error| format!("clone {}: {error}", entry.source.display()))
            .and_then(|tree| {
                let place = mount_assembly::open_beneath(&held, &entry.place)
                    .map_err(|error| format!("open the place: {error}"))?;
                mount_assembly::mount_onto(tree, place, entry.kind, entry.read_only)
                    .map_err(|error| format!("mount {}: {error}", entry.source.display()))
            });
        if let Err(error) = mounted {
            eprintln!("{}", changed_while_starting(&entry.place));
            eprintln!("({error})");
            return 1;
        }
    }
    if let Err(error) = mount_assembly::clear_ambient_capabilities() {
        eprintln!("SeedDesk could not start the app's sandbox: {error}");
        return 1;
    }
    let wall = match seeddesk_wait::kernel_wall::descriptor()
        .and_then(|descriptor| Ok(rustix::io::fcntl_dupfd_cloexec(&descriptor, 32)?))
    {
        Ok(wall) => wall,
        Err(error) => {
            eprintln!("SeedDesk could not start the app's sandbox: {error}");
            return 1;
        }
    };
    // SAFETY: `wall` is open at 32 or above, never equal to `BWRAP_SECCOMP`
    // (31), so `dup2` installs a non-close-on-exec copy at 31 for Bubblewrap's
    // `--add-seccomp-fd` and dropping `wall` closes only the temporary copy.
    if unsafe { libc::dup2(wall.as_raw_fd(), Slot::BWRAP_SECCOMP.number()) } < 0 {
        let error = io::Error::last_os_error();
        eprintln!("SeedDesk could not start the app's sandbox: {error}");
        return 1;
    }
    drop(wall);
    // `Command::exec` restores the signals Rust's runtime changed, among them
    // SIGPIPE, which it ignores and a raw `execv` would leave ignored for the
    // app. It keeps the environment and every inherited descriptor, such as
    // Bubblewrap's `--info-fd`, `--block-fd` and `--add-seccomp-fd` (the
    // kernel wall); the assembly's own close on the start.
    let error = command.exec();
    eprintln!(
        "SeedDesk could not start the app's sandbox {}: {error}",
        Path::new(command.get_program()).display()
    );
    1
}

/// The `seeddesk` binary's app-home assembly, chosen before any
/// initialization so the process is still single-threaded. Returns only when
/// it did not become Bubblewrap.
pub fn run_app_home_assembly(arguments: &[OsString]) -> i32 {
    let parsed = match parse_app_home_assembly_args(arguments) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("SeedDesk could not start the app's sandbox: {error:#}");
            return 1;
        }
    };
    if let Err(error) = enter_assembly_namespace() {
        eprintln!("SeedDesk could not start the app's sandbox: {error:#}");
        return 1;
    }
    let mut command = Command::new(&parsed.program);
    command.args(&parsed.arguments);
    assemble_and_start(&parsed.home, &parsed.entries, command)
}
