//! The chat-sandbox assembly (`--seeddesk-chat-sandbox-assembly`): mounts every
//! chat-sandbox bind whose destination lies strictly below a chat-writable or
//! person-shared folder, before Bubblewrap runs.
//!
//! A chat's processes can write its directory or worktree, its private Git
//! directories, its provider state, its tool state and its agent cache; another
//! chat, or this chat's other sandbox, may hold a shared folder of the person's
//! writable as well. A place below any of those folders can therefore change
//! between SeedDesk's checks and Bubblewrap's lookup of it by name, where
//! Bubblewrap 0.9.0 follows links and creates what is missing. Bubblewrap is
//! therefore never handed these binds — files and folders, read-only and
//! writable alike. The host plans them here ([`ChatSandboxAssembly`]) and
//! starts the Mutator's own executable in Bubblewrap's place, which clones
//! every source and then mounts each one in a user and mount namespace of its
//! own, onto a place it opened without following a link, then becomes
//! Bubblewrap ([`chat_sandbox_assembly_main`]). Bubblewrap's recursive binds of
//! the enclosing folders carry the mounts in, and it creates nothing at these
//! places. The calls themselves are [`seeddesk_core::mount_assembly`]'s, which
//! the broker's app-home assembly shares.
//!
//! Descriptors the host opened cannot be used in the assembly's namespace:
//! the kernel clones and mounts only mounts of the caller's own namespace. So
//! the host names each file by its path, which the assembly opens again
//! without following a link, together with the identity of the object the
//! host opened, which the assembly compares. The check inside the finished
//! sandbox compares every place once more ([`DescriptorBinds`]).

use crate::gate::DescriptorBinds;
use crate::workspace::{EntryKind, HeldDirectory};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::mount_assembly::{self, Identity, Kind};
use seeddesk_core::spawner::ChildValue;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::{Component, Path, PathBuf},
    process::Command,
};

/// Dispatched at start of main while single-threaded, as unsharing namespaces requires.
pub const CHAT_SANDBOX_ASSEMBLY_ARGUMENT: &str = "--seeddesk-chat-sandbox-assembly";

/// One mount the assembly makes: `source` mounted at `place` below `folder`,
/// read-only or writable. An entry mounted onto itself, such as a Git pointer
/// or a read-only shared folder enclosing a writable grant, has `source` equal
/// to `folder` joined with `place`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssemblyEntry {
    pub(crate) kind: Kind,
    pub(crate) writable: bool,
    pub(crate) source: PathBuf,
    pub(crate) identity: Identity,
    pub(crate) folder: PathBuf,
    pub(crate) place: PathBuf,
}

/// The mounts a chat sandbox's assembly makes, planned while its Bubblewrap
/// arguments are built.
#[derive(Debug, Default)]
pub(crate) struct ChatSandboxAssembly {
    entries: Vec<AssemblyEntry>,
}

impl ChatSandboxAssembly {
    pub(crate) fn in_place(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        folder: &HeldDirectory,
        name: &str,
        file: &File,
        destination: &Path,
    ) -> Result<()> {
        let place = Path::new(name);
        ensure!(
            mount_assembly::is_plain_relative(place),
            "{name} is no plain name"
        );
        let (kind, identity) = mount_assembly::describe(file)
            .with_context(|| format!("inspect {}", folder.path().join(name).display()))?;
        ensure!(
            kind == Kind::File,
            "{} is no file",
            folder.path().join(name).display()
        );
        let folder_path = held_folder_path(folder)?;
        self.entries.push(AssemblyEntry {
            kind: Kind::File,
            writable: false,
            source: folder_path.join(place),
            identity,
            folder: folder_path,
            place: place.to_owned(),
        });
        record_place(binds, command, file.as_fd(), destination)
    }

    /// Mount the folder `source` read-only onto itself so Bubblewrap can bind
    /// it with `--bind-fd` without recursively remounting writable entries
    /// inside it read-only. The caller's immediate `binds.bind(..., true)`
    /// records the place for the check inside the sandbox.
    pub(crate) fn mount_self_read_only(
        &mut self,
        source: BorrowedFd<'_>,
        destination: &Path,
    ) -> Result<()> {
        let (kind, identity) = mount_assembly::describe(source)
            .with_context(|| format!("inspect the source of {}", destination.display()))?;
        ensure!(
            kind == Kind::Folder,
            "the source of {} is no folder",
            destination.display()
        );
        let real = descriptor_path(source)
            .with_context(|| format!("find where {} is", destination.display()))?;
        let parent = real
            .parent()
            .with_context(|| format!("{} has no parent folder", real.display()))?;
        let name = real
            .file_name()
            .with_context(|| format!("{} has no entry name", real.display()))?;
        let place = Path::new(name);
        ensure!(
            mount_assembly::is_plain_relative(place),
            "{} is no plain name",
            place.display()
        );
        let folder = parent.to_path_buf();
        let place = place.to_owned();
        self.entries.push(AssemblyEntry {
            kind: Kind::Folder,
            writable: false,
            source: real,
            identity,
            folder,
            place,
        });
        Ok(())
    }

    /// Mount the file or folder `source` read-only at `place` below the held
    /// `folder`, preparing `place` directly in `folder`, and check it at
    /// `destination` inside the sandbox.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mount_source(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        kind: Kind,
        source: BorrowedFd<'_>,
        folder: &HeldDirectory,
        place: &Path,
        destination: &Path,
    ) -> Result<()> {
        let folder_path = held_folder_path(folder)?;
        self.mount_prepared(
            binds,
            command,
            kind,
            false,
            source,
            folder,
            place,
            &folder_path,
            place,
            destination,
        )
    }

    /// Mount the file or folder `source` at `place` below `folder` (the real
    /// path of the enclosing root Bubblewrap binds itself), first preparing
    /// `prepare_at` inside the chat-private `prepare_in` without following a
    /// link: what is missing is made, and a link or wrong-kind entry on the
    /// way is removed and made anew, so the sandbox always starts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mount_prepared(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        kind: Kind,
        writable: bool,
        source: BorrowedFd<'_>,
        prepare_in: &HeldDirectory,
        prepare_at: &Path,
        folder: &Path,
        place: &Path,
        destination: &Path,
    ) -> Result<()> {
        ensure!(
            mount_assembly::is_plain_relative(prepare_at),
            "{} is no plain place below {}",
            prepare_at.display(),
            prepare_in.path().display()
        );
        ensure!(
            mount_assembly::is_plain_relative(place),
            "{} is no plain place below {}",
            place.display(),
            folder.display()
        );
        let (found, identity) = mount_assembly::describe(source)
            .with_context(|| format!("inspect the source of {}", destination.display()))?;
        ensure!(
            found == kind,
            "the source of {} is no {}",
            destination.display(),
            kind_name(kind)
        );
        prepare_place(prepare_in, prepare_at, kind)?;
        self.push_entry(
            binds,
            command,
            kind,
            writable,
            source,
            identity,
            folder,
            place,
            destination,
        )
    }

    /// Mount the file or folder `source` at an existing `place` below `folder`,
    /// preparing nothing on disk (for entries inside a person's shared folder,
    /// where SeedDesk never creates, removes or changes anything).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mount_existing(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        kind: Kind,
        writable: bool,
        source: BorrowedFd<'_>,
        folder: &Path,
        place: &Path,
        destination: &Path,
    ) -> Result<()> {
        ensure!(
            mount_assembly::is_plain_relative(place),
            "{} is no plain place below {}",
            place.display(),
            folder.display()
        );
        let (found, identity) = mount_assembly::describe(source)
            .with_context(|| format!("inspect the source of {}", destination.display()))?;
        ensure!(
            found == kind,
            "the source of {} is no {}",
            destination.display(),
            kind_name(kind)
        );
        self.push_entry(
            binds,
            command,
            kind,
            writable,
            source,
            identity,
            folder,
            place,
            destination,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn push_entry(
        &mut self,
        binds: &mut DescriptorBinds,
        command: &Command,
        kind: Kind,
        writable: bool,
        source: BorrowedFd<'_>,
        identity: Identity,
        folder: &Path,
        place: &Path,
        destination: &Path,
    ) -> Result<()> {
        self.entries.push(AssemblyEntry {
            kind,
            writable,
            source: descriptor_path(source)?,
            identity,
            folder: folder.to_owned(),
            place: place.to_owned(),
        });
        record_place(binds, command, source, destination)
    }

    /// The assembly's arguments up to its `--`, which the builder writes
    /// itself after the spliced plan.
    pub(crate) fn arguments(&self) -> Vec<ChildValue> {
        assembly_arguments(&self.entries)
            .iter()
            .map(|argument| ChildValue::from(argument.as_os_str()))
            .collect()
    }
}

fn record_place(
    binds: &mut DescriptorBinds,
    command: &Command,
    object: BorrowedFd<'_>,
    destination: &Path,
) -> Result<()> {
    let identity = seeddesk_tool_sandbox::Identity::of_descriptor(object)
        .with_context(|| format!("inspect what is mounted at {}", destination.display()))?;
    binds.assembled_place(command, destination, identity);
    Ok(())
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => "folder",
        Kind::File => "file",
    }
}

/// The path the held folder has now, through no link: the assembly opens it
/// again from `/` without following one.
pub(super) fn held_folder_path(folder: &HeldDirectory) -> Result<PathBuf> {
    descriptor_path(folder.descriptor())
        .with_context(|| format!("find where {} is", folder.path().display()))
}

/// The path the opened file has now, resolved by the kernel, which names no
/// link. A file that was removed has none.
pub(super) fn descriptor_path(descriptor: BorrowedFd<'_>) -> Result<PathBuf> {
    // descriptor-path: in-process this process reads the path of its own
    // descriptor; only the resolved path is handed on.
    let link = std::fs::read_link(format!("/proc/self/fd/{}", descriptor.as_raw_fd()))?;
    ensure!(
        link.is_absolute() && !link.as_os_str().as_bytes().ends_with(b" (deleted)"),
        "{} was removed",
        link.display()
    );
    Ok(link)
}

/// Makes `place` below `folder` a `kind`, following no link: each missing
/// component is made, and a link or an entry of another kind is removed and
/// made anew.
fn prepare_place(folder: &HeldDirectory, place: &Path, kind: Kind) -> Result<()> {
    let names = place
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => bail!("{} is no plain place", place.display()),
        })
        .collect::<Result<Vec<_>>>()?;
    let Some((last, parents)) = names.split_last() else {
        bail!("the place is empty");
    };
    let mut current: Option<HeldDirectory> = None;
    for name in parents {
        let parent = current.as_ref().unwrap_or(folder);
        make_kind(parent, name, Kind::Folder)?;
        current = Some(parent.child(name, crate::workspace::Create::Never)?);
    }
    make_kind(current.as_ref().unwrap_or(folder), last, kind)
}

/// Makes the entry `name` of `folder` a `kind`: an empty file read-only to
/// everyone, or a folder only its owner may write, as Bubblewrap makes a
/// mount point.
fn make_kind(folder: &HeldDirectory, name: &OsStr, kind: Kind) -> Result<()> {
    let wanted = match kind {
        Kind::Folder => EntryKind::Directory,
        Kind::File => EntryKind::File,
    };
    let made = (|| -> Result<()> {
        match folder.entry(name)? {
            Some(found) if found == wanted => return Ok(()),
            Some(EntryKind::Directory) => folder.remove_tree(name)?,
            Some(_) => folder.remove_file(name)?,
            None => {}
        }
        match kind {
            Kind::Folder => {
                folder.child_with_mode(
                    Path::new(name),
                    crate::workspace::Create::IfMissing,
                    0o755,
                )?;
            }
            Kind::File => {
                folder.create_new(name, 0o444)?;
            }
        }
        Ok(())
    })();
    // Another sandbox of the chat may be making the same place right now.
    match made {
        Err(_) if folder.entry(name)? == Some(wanted) => Ok(()),
        made => made,
    }
}

/// The arguments for `entries`, after [`CHAT_SANDBOX_ASSEMBLY_ARGUMENT`] and
/// before its `--`:
/// `--from {--file|--folder} {--read-only|--writable} <source> <device:inode> <folder> <place>`.
pub(crate) fn assembly_arguments(entries: &[AssemblyEntry]) -> Vec<OsString> {
    let mut arguments = Vec::new();
    for entry in entries {
        arguments.extend([
            OsString::from("--from"),
            OsString::from(match entry.kind {
                Kind::File => "--file",
                Kind::Folder => "--folder",
            }),
            OsString::from(if entry.writable {
                "--writable"
            } else {
                "--read-only"
            }),
            entry.source.as_os_str().to_owned(),
            OsString::from(entry.identity.to_argument()),
            entry.folder.as_os_str().to_owned(),
            entry.place.as_os_str().to_owned(),
        ]);
    }
    arguments
}

#[derive(Debug)]
pub(crate) struct ParsedAssembly {
    pub(crate) entries: Vec<AssemblyEntry>,
    pub(crate) program: OsString,
    pub(crate) arguments: Vec<OsString>,
}

pub(crate) fn parse_chat_sandbox_assembly(arguments: &[OsString]) -> Result<ParsedAssembly> {
    let absolute = |path: &OsString| -> Result<PathBuf> {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute(),
            "the chat-sandbox assembly needs an absolute path, not {}",
            path.display()
        );
        Ok(path)
    };
    let place = |place: &OsString| -> Result<PathBuf> {
        let place = PathBuf::from(place);
        ensure!(
            mount_assembly::is_plain_relative(&place),
            "the chat-sandbox assembly's place {} must name something below its folder by plain names",
            place.display()
        );
        Ok(place)
    };
    let identity = |value: &OsString| -> Result<Identity> {
        Identity::parse(value).with_context(|| {
            format!("the chat-sandbox assembly takes <device>:<inode>, not {value:?}")
        })
    };
    let mut entries = Vec::new();
    let mut rest = arguments;
    loop {
        match rest {
            [] => bail!("the chat-sandbox assembly's arguments lack '--' before the program"),
            [separator, after @ ..] if separator == "--" => {
                rest = after;
                break;
            }
            [flag, kind, access, source, object, folder, at, after @ ..] if flag == "--from" => {
                let kind = match kind.to_str() {
                    Some("--file") => Kind::File,
                    Some("--folder") => Kind::Folder,
                    _ => bail!("the chat-sandbox assembly does not know {kind:?}"),
                };
                let writable = match access.to_str() {
                    Some("--read-only") => false,
                    Some("--writable") => true,
                    _ => bail!("the chat-sandbox assembly does not know {access:?}"),
                };
                entries.push(AssemblyEntry {
                    kind,
                    writable,
                    source: absolute(source)?,
                    identity: identity(object)?,
                    folder: absolute(folder)?,
                    place: place(at)?,
                });
                rest = after;
            }
            [flag, ..] => bail!("the chat-sandbox assembly does not know {flag:?}"),
        }
    }
    let (program, arguments) = rest
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .context("the chat-sandbox assembly needs a program after '--'")?;
    Ok(ParsedAssembly {
        entries,
        program: program.clone(),
        arguments: arguments.to_vec(),
    })
}

pub(crate) fn changed_while_starting(place: &Path) -> String {
    format!(
        "SeedDesk could not set up {} in the chat's sandbox, because it changed while the sandbox was starting. Start it again.",
        place.display()
    )
}

/// Opens `path` again from `/` without following a link, and requires the
/// object the host opened there.
fn open_expected(path: &Path, kind: Kind, identity: Identity) -> Result<std::os::fd::OwnedFd> {
    let opened = mount_assembly::open_without_links(path)
        .with_context(|| format!("open {}", path.display()))?;
    let (found, found_identity) = mount_assembly::describe(&opened)?;
    ensure!(
        found == kind && found_identity == identity,
        "{} is no longer what SeedDesk opened",
        path.display()
    );
    Ok(opened)
}

/// Opens and clones `entry`'s source before anything is mounted.
fn clone_entry(entry: &AssemblyEntry) -> Result<std::os::fd::OwnedFd> {
    let source = open_expected(&entry.source, entry.kind, entry.identity)?;
    mount_assembly::clone_held(&source).context("clone the source")
}

/// Mounts the cloned `tree` at `entry`'s place below `entry.folder`, opening
/// both without following links.
fn mount_cloned_entry(entry: &AssemblyEntry, tree: std::os::fd::OwnedFd) -> Result<()> {
    let held = mount_assembly::open_without_links(&entry.folder)
        .with_context(|| format!("open {}", entry.folder.display()))?;
    let at = mount_assembly::open_beneath(&held, &entry.place)
        .with_context(|| format!("open {}", entry.place.display()))?;
    mount_assembly::mount_onto(tree, &at, entry.kind, !entry.writable).context("mount the source")
}

fn entry_place(entry: &AssemblyEntry) -> PathBuf {
    entry.folder.join(&entry.place)
}

/// The Mutator's chat-sandbox assembly, chosen before anything else in its
/// `main`, while the process is still single-threaded. Returns only when it
/// did not become Bubblewrap.
pub fn chat_sandbox_assembly_main(arguments: &[OsString]) -> i32 {
    let parsed = match parse_chat_sandbox_assembly(arguments) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("SeedDesk could not start the chat's sandbox: {error:#}");
            return 1;
        }
    };
    if let Err(error) = mount_assembly::enter_namespace() {
        eprintln!("SeedDesk could not start the chat's sandbox: {error}");
        return 1;
    }
    // Clone every source before mounting anything. A clone taken through a
    // read-only mount is itself read-only, and `mount_onto` only ever sets
    // that flag: mounting entry by entry would turn a writable folder inside a
    // read-only one read-only, because the inner folder would be cloned
    // through the outer folder's new read-only mount.
    let mut clones = Vec::with_capacity(parsed.entries.len());
    for entry in &parsed.entries {
        match clone_entry(entry) {
            Ok(tree) => clones.push(tree),
            Err(error) => {
                eprintln!("{}", changed_while_starting(&entry_place(entry)));
                eprintln!("({error:#})");
                return 1;
            }
        }
    }
    for (entry, tree) in parsed.entries.iter().zip(clones) {
        if let Err(error) = mount_cloned_entry(entry, tree) {
            eprintln!("{}", changed_while_starting(&entry_place(entry)));
            eprintln!("({error:#})");
            return 1;
        }
    }
    if let Err(error) = mount_assembly::clear_ambient_capabilities() {
        eprintln!("SeedDesk could not start the chat's sandbox: {error}");
        return 1;
    }
    // Uses Command::exec rather than raw execv so Rust-ignored signals (like SIGPIPE) are restored
    // for sandboxed processes.
    let error = Command::new(&parsed.program).args(&parsed.arguments).exec();
    eprintln!(
        "SeedDesk could not start the chat's sandbox {}: {error}",
        Path::new(&parsed.program).display()
    );
    1
}

/// Init-array hook so test binaries without Mutator's main run the assembly while single-threaded.
#[cfg(any(test, feature = "test-support"))]
#[used]
#[link_section = ".init_array"]
static CHAT_SANDBOX_ASSEMBLY_TEST_ENTRY: extern "C" fn(
    libc::c_int,
    *const *const libc::c_char,
    *const *const libc::c_char,
) = chat_sandbox_assembly_test_entry;

#[cfg(any(test, feature = "test-support"))]
extern "C" fn chat_sandbox_assembly_test_entry(
    argc: libc::c_int,
    argv: *const *const libc::c_char,
    _environment: *const *const libc::c_char,
) {
    if argc < 2 || argv.is_null() {
        return;
    }
    // SAFETY: glibc passes `argc` valid NUL-terminated arguments.
    let arguments = (0..argc as usize)
        .map(|index| unsafe {
            OsStr::from_bytes(std::ffi::CStr::from_ptr(*argv.add(index)).to_bytes()).to_os_string()
        })
        .collect::<Vec<_>>();
    if arguments[1] != CHAT_SANDBOX_ASSEMBLY_ARGUMENT {
        return;
    }
    std::process::exit(chat_sandbox_assembly_main(&arguments[2..]));
}

#[cfg(test)]
#[path = "tests/assembly.rs"]
mod tests;
