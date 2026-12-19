//! Git runs of the chat host and the Mutator window that write into a
//! chat's Git folders or worktree, or read through its worktree, confined
//! with Landlock to what the chat's own sandboxes can reach anyway.
//!
//! Git opens the work tree, reflogs and its merge state files by name and
//! follows a link there, and a chat's sandboxes keep running while the chat
//! host reads or merges, so no check of the names before a run can keep a
//! link from steering it. Landlock checks the file a path resolves to when it
//! is opened, links made during the run included, so a confined Git, and
//! every process it starts, reads, writes and executes nothing outside its
//! places whatever name it opens. A run that meets such a link fails with
//! Git's own "Permission denied" naming the path, and the link's target is
//! neither changed nor shown. Landlock does not cover connecting to Unix
//! sockets, which is why the command's environment, not this confinement,
//! keeps every program a repository names from starting
//! (`seeddesk_agent_git`).
//!
//! A run reads nothing through `objects/info/alternates`: the file lies in
//! the chat-writable `objects`, so no rule can tell the person's entry from
//! an agent's, and a repository whose objects need an alternate store fails
//! its confined runs with Git's own message.
//!
//! The confinement is the last step of the auxiliary command's containment
//! (`sandboxed_auxiliary_command`): the containment starts this executable
//! with [`CONFINED_GIT_ARGUMENT`], the handling, each place's descriptor
//! number with its access, `--` and Git's command line. The helper makes the
//! rule set from the descriptors it was handed, restricts itself and becomes
//! Git. It runs after `unshare`, which writes its user namespace's maps from
//! a child it forks; a rule set made before it would refuse those writes.
//! The helper never opens a place by name; it opens only fixed system paths
//! no agent can change.

use super::super::command::{
    bounded_command_output_with_descriptors, streaming_command_stdout_with_descriptors,
    AuxiliaryDescriptors, BoundedCommandOutput,
};
use anyhow::{Context, Result};
use seeddesk_core::spawner::{Slot, SlotRange};
use std::{
    ffi::{CString, OsStr, OsString},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

pub const CONFINED_GIT_ARGUMENT: &str = "--seeddesk-confined-git";

/// Handles all Landlock write, execute, and read rights so symlink swaps to outside paths fail on
/// read too; relies on `seeddesk_agent_git` disabling global/system config, `rerere`, and
/// auto-maintenance.
const HANDLE_ALL: &str = "all";

const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;
const ACCESS_EXECUTE: u64 = 1 << 0;
const ACCESS_WRITE_FILE: u64 = 1 << 1;
const ACCESS_READ_FILE: u64 = 1 << 2;
const ACCESS_READ_DIR: u64 = 1 << 3;
const ACCESS_REMOVE_DIR: u64 = 1 << 4;
const ACCESS_REMOVE_FILE: u64 = 1 << 5;
const ACCESS_MAKE_CHAR: u64 = 1 << 6;
const ACCESS_MAKE_DIR: u64 = 1 << 7;
const ACCESS_MAKE_REG: u64 = 1 << 8;
const ACCESS_MAKE_SOCK: u64 = 1 << 9;
const ACCESS_MAKE_FIFO: u64 = 1 << 10;
const ACCESS_MAKE_BLOCK: u64 = 1 << 11;
const ACCESS_MAKE_SYM: u64 = 1 << 12;
const ACCESS_REFER: u64 = 1 << 13;
const ACCESS_TRUNCATE: u64 = 1 << 14;
const FILE_RIGHTS: u64 = ACCESS_EXECUTE | ACCESS_WRITE_FILE | ACCESS_READ_FILE | ACCESS_TRUNCATE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceAccess {
    Read,
    ReadExecute,
    ReadWrite,
}

impl PlaceAccess {
    fn code(self) -> &'static str {
        match self {
            Self::Read => "r",
            Self::ReadExecute => "rx",
            Self::ReadWrite => "rw",
        }
    }

    fn parse(code: &str) -> Option<Self> {
        match code {
            "r" => Some(Self::Read),
            "rx" => Some(Self::ReadExecute),
            "rw" => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RuleSet {
    handled: u64,
}

impl RuleSet {
    fn for_handling(handling: &str, abi: i64) -> Option<Self> {
        match handling {
            HANDLE_ALL => Some(Self {
                handled: write_rights(abi) | ACCESS_EXECUTE | ACCESS_READ_FILE | ACCESS_READ_DIR,
            }),
            _ => None,
        }
    }

    /// The rights a rule grants `access` on a folder or a file, of those the
    /// rule set handles. A rule granting none is left out, because the kernel
    /// refuses a rule without a handled right.
    fn rights(self, access: PlaceAccess, folder: bool) -> u64 {
        let read = ACCESS_READ_FILE | ACCESS_READ_DIR;
        let rights = match access {
            PlaceAccess::Read => read,
            PlaceAccess::ReadExecute => read | ACCESS_EXECUTE,
            PlaceAccess::ReadWrite => read | write_rights(i64::MAX),
        } & self.handled;
        if folder {
            rights
        } else {
            rights & FILE_RIGHTS
        }
    }
}

/// Every write right Landlock `abi` offers: writing files, making and
/// removing entries of every kind, moving them between folders (from ABI 2)
/// and truncating files (from ABI 3).
fn write_rights(abi: i64) -> u64 {
    let mut rights = ACCESS_WRITE_FILE
        | ACCESS_REMOVE_DIR
        | ACCESS_REMOVE_FILE
        | ACCESS_MAKE_CHAR
        | ACCESS_MAKE_DIR
        | ACCESS_MAKE_REG
        | ACCESS_MAKE_SOCK
        | ACCESS_MAKE_FIFO
        | ACCESS_MAKE_BLOCK
        | ACCESS_MAKE_SYM;
    if abi >= 2 {
        rights |= ACCESS_REFER;
    }
    if abi >= 3 {
        rights |= ACCESS_TRUNCATE;
    }
    rights
}

/// The system paths every confined run reaches, opened by the helper
/// itself: no agent can change them.
const SYSTEM_PLACES: [(&str, PlaceAccess); 4] = [
    ("/usr", PlaceAccess::ReadExecute),
    ("/etc", PlaceAccess::Read),
    ("/dev/urandom", PlaceAccess::Read),
    // Git opens `/dev/null` for reading and writing at every start.
    ("/dev/null", PlaceAccess::ReadWrite),
];

fn kernel_landlock_abi() -> std::io::Result<Option<i64>> {
    // SAFETY: the version query reads and writes no memory.
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0_usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if version >= 1 {
        return Ok(Some(version));
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOSYS | libc::EOPNOTSUPP) => Ok(None),
        _ => Err(error),
    }
}

/// Treat unexpected probe errors as offered so the run fails loudly instead of silently running
/// unconfined.
fn landlock_offered() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if TEST_NOT_OFFERED.with(|state| state.get().is_some()) {
        return false;
    }
    static OFFERED: OnceLock<bool> = OnceLock::new();
    *OFFERED.get_or_init(|| !matches!(kernel_landlock_abi(), Ok(None)))
}

/// Write the one diagnostic line of a process whose kernel offers no
/// Landlock, the first time a run goes on unconfined.
fn report_unconfined() {
    #[cfg(any(test, feature = "test-support"))]
    {
        let reported = TEST_NOT_OFFERED.with(|state| {
            let Some(count) = state.get() else {
                return false;
            };
            state.set(Some(count + 1));
            if count == 0 {
                write_unconfined_line();
            }
            true
        });
        if reported {
            return;
        }
    }
    static REPORTED: OnceLock<()> = OnceLock::new();
    REPORTED.get_or_init(write_unconfined_line);
}

fn write_unconfined_line() {
    let _ = crate::diagnostic_line(
        "mutator_git_unconfined reason=\"the kernel offers no Landlock; the chat host's Git runs \
         in a chat's folders go on without it\"\n"
            .to_owned(),
    );
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Set by [`landlock_not_offered_for_test`]: how many runs of this
    /// thread went on unconfined since.
    static TEST_NOT_OFFERED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Make the kernel probe of this thread answer that Landlock is not offered
/// (`true`), or ask the kernel again (`false`), with a fresh count for
/// [`unconfined_git_lines_for_test`].
#[cfg(any(test, feature = "test-support"))]
pub fn landlock_not_offered_for_test(not_offered: bool) {
    TEST_NOT_OFFERED.with(|state| state.set(not_offered.then_some(0)));
}

/// How many diagnostic lines this thread's unconfined runs wrote since
/// [`landlock_not_offered_for_test`]: one at most, whatever the count of runs.
#[cfg(any(test, feature = "test-support"))]
pub fn unconfined_git_lines_for_test() -> usize {
    TEST_NOT_OFFERED.with(|state| usize::from(state.get().is_some_and(|count| count > 0)))
}

/// A Git run confined to its places. The places are held descriptors: they
/// reach the helper at their slots, and it never opens one by name.
pub struct ConfinedGit<'a> {
    rules: &'static str,
    places: Vec<(BorrowedFd<'a>, PlaceAccess)>,
    leases: &'a [&'a seeddesk_core::lock_diagnostics::HeldFlock],
}

impl<'a> ConfinedGit<'a> {
    /// A run whose rule set is called `rules` in a failed run's message.
    pub fn new(rules: &'static str) -> Self {
        Self {
            rules,
            places: Vec::new(),
            leases: &[],
        }
    }

    /// Hold `leases` for the run's exact lifetime, as an auxiliary command
    /// holds them.
    pub fn leases(
        &mut self,
        leases: &'a [&'a seeddesk_core::lock_diagnostics::HeldFlock],
    ) -> &mut Self {
        self.leases = leases;
        self
    }

    pub fn read(&mut self, place: &'a impl AsFd) -> &mut Self {
        self.places.push((place.as_fd(), PlaceAccess::Read));
        self
    }

    pub fn read_execute(&mut self, place: &'a impl AsFd) -> &mut Self {
        self.places.push((place.as_fd(), PlaceAccess::ReadExecute));
        self
    }

    /// Place must already be writable by the chat's sandboxes or be the staging folder, never
    /// host-only.
    pub fn write(&mut self, place: &'a impl AsFd) -> &mut Self {
        self.places.push((place.as_fd(), PlaceAccess::ReadWrite));
        self
    }

    /// Runs `git` confined to `places` (falling back to unconfined with a single diagnostic line if
    /// the kernel lacks Landlock), appending the rule-set name on failure so overly narrow rules
    /// are diagnosable.
    pub fn output(
        &self,
        git: &seeddesk_agent_git::GitCommand,
        description: &str,
        timeout: Duration,
        maximum_stdout: usize,
    ) -> Result<BoundedCommandOutput> {
        let mut output = self.run(git.command(), description, timeout, maximum_stdout)?;
        if !output.status.success() {
            output.stderr.extend_from_slice(
                format!(
                    "\n(SeedDesk confined this Git run with its {} rules)",
                    self.rules
                )
                .as_bytes(),
            );
        }
        Ok(output)
    }

    pub fn streaming<T: Send + 'static>(
        &self,
        git: &seeddesk_agent_git::GitCommand,
        description: &str,
        timeout: Duration,
        state: T,
        append: impl FnMut(&mut T, &[u8]) + Send + 'static,
    ) -> Result<(std::process::ExitStatus, T, Vec<u8>)> {
        let (mut command, opened) = self.prepare(git.command())?;
        let opened = opened.unwrap_or_default();
        let (status, state, mut stderr) = streaming_command_stdout_with_descriptors(
            &mut command,
            description,
            timeout,
            AuxiliaryDescriptors {
                leases: self.leases,
                opened: &opened,
            },
            state,
            append,
        )?;
        if !status.success() {
            stderr.extend_from_slice(
                format!(
                    "\n(SeedDesk confined this Git run with its {} rules)",
                    self.rules
                )
                .as_bytes(),
            );
        }
        Ok((status, state, stderr))
    }

    fn run(
        &self,
        git: &Command,
        description: &str,
        timeout: Duration,
        maximum_stdout: usize,
    ) -> Result<BoundedCommandOutput> {
        let (mut command, opened) = self.prepare(git)?;
        let opened = opened.unwrap_or_default();
        bounded_command_output_with_descriptors(
            &mut command,
            description,
            timeout,
            maximum_stdout,
            AuxiliaryDescriptors {
                leases: self.leases,
                opened: &opened,
            },
        )
    }

    /// The command that runs `git` confined: the Mutator's own executable as
    /// the helper, with the places it is handed at their slots. Where the
    /// kernel offers no Landlock, `git` itself, handed nothing, and the
    /// process writes its one diagnostic line.
    #[allow(clippy::type_complexity)]
    fn prepare(&self, git: &Command) -> Result<(Command, Option<Vec<(BorrowedFd<'a>, Slot)>>)> {
        if !landlock_offered() {
            report_unconfined();
            return Ok((rebuilt(git, git.get_program(), std::iter::empty()), None));
        }
        #[cfg(any(test, feature = "test-support"))]
        std::hint::black_box(&CONFINED_GIT_TEST_ENTRY);
        let executable =
            std::env::current_exe().context("find the Mutator's own executable to confine Git")?;
        let slots = SlotRange::BOUND_FILES
            .slots(self.places.len())
            .context("hand a confined Git run its places")?;
        let mut helper_arguments = vec![
            OsString::from(CONFINED_GIT_ARGUMENT),
            OsString::from(HANDLE_ALL),
        ];
        for ((_, access), slot) in self.places.iter().zip(&slots) {
            helper_arguments.push(format!("{}:{}", slot.number(), access.code()).into());
        }
        helper_arguments.push("--".into());
        helper_arguments.push(git.get_program().to_os_string());
        let command = rebuilt(git, executable.as_os_str(), helper_arguments);
        let opened = self
            .places
            .iter()
            .zip(slots)
            .map(|((descriptor, _), slot)| (*descriptor, slot))
            .collect::<Vec<(BorrowedFd<'a>, Slot)>>();
        Ok((command, Some(opened)))
    }
}

fn rebuilt(git: &Command, program: &OsStr, prefix: impl IntoIterator<Item = OsString>) -> Command {
    let mut command = Command::new(program);
    command.args(prefix).args(git.get_args());
    if let Some(directory) = git.get_current_dir() {
        command.current_dir(directory);
    }
    for (name, value) in git.get_envs() {
        match value {
            Some(value) => {
                command.env(name, value);
            }
            None => {
                command.env_remove(name);
            }
        }
    }
    command
}

pub fn confined_git_helper_main(arguments: &[OsString]) -> i32 {
    match confine(arguments) {
        Ok(program) => {
            let error = std::os::unix::process::CommandExt::exec(
                Command::new(&program[0]).args(&program[1..]),
            );
            eprintln!(
                "SeedDesk could not start {}: {error}",
                program[0].to_string_lossy()
            );
            127
        }
        Err(error) => {
            eprintln!("SeedDesk could not confine Git: {error:#}");
            126
        }
    }
}

/// Parse the helper's arguments, make and apply the rule set, close every
/// place, and answer the program to become.
fn confine(arguments: &[OsString]) -> Result<Vec<OsString>> {
    let (handling, rest) = arguments
        .split_first()
        .context("the helper was given no handling")?;
    let separator = rest
        .iter()
        .position(|argument| argument == "--")
        .context("the helper was given no program")?;
    let (places, program) = (&rest[..separator], &rest[separator + 1..]);
    anyhow::ensure!(!program.is_empty(), "the helper was given no program");
    let mut held = Vec::with_capacity(places.len());
    for place in places {
        let text = place.to_str().context("a place is not text")?;
        let (number, access) = text
            .split_once(':')
            .with_context(|| format!("the place {text} names no access"))?;
        let number: RawFd = number
            .parse()
            .with_context(|| format!("the place {text} names no descriptor"))?;
        let access = PlaceAccess::parse(access)
            .with_context(|| format!("the place {text} names no known access"))?;
        anyhow::ensure!(number > 2, "the place {text} is a standard stream");
        // SAFETY: the containment handed this descriptor at this number,
        // and nothing else in this process owns it.
        held.push((unsafe { OwnedFd::from_raw_fd(number) }, access));
    }
    let abi = kernel_landlock_abi()
        .context("ask the kernel for Landlock")?
        .context("the kernel offers no Landlock")?;
    let handling = handling.to_str().unwrap_or_default();
    let rule_set = RuleSet::for_handling(handling, abi)
        .with_context(|| format!("unknown handling {handling}"))?;
    let ruleset = create_ruleset(rule_set.handled).context("create the Landlock rule set")?;
    for (descriptor, access) in &held {
        add_rule(&ruleset, rule_set, descriptor.as_fd(), *access)
            .with_context(|| format!("add the rule for descriptor {}", descriptor.as_raw_fd()))?;
    }
    for (path, access) in SYSTEM_PLACES {
        let c_path = CString::new(path).expect("system paths hold no NUL");
        // SAFETY: a plain open of a fixed path; the descriptor is owned below.
        let descriptor = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if descriptor < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            return Err(error).with_context(|| format!("open {path}"));
        }
        // SAFETY: just opened, owned here alone.
        let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
        add_rule(&ruleset, rule_set, descriptor.as_fd(), access)
            .with_context(|| format!("add the rule for {path}"))?;
    }
    drop(held);
    // SAFETY: plain process attribute changes; the containment's `setpriv`
    // has set no-new-privileges already, and Landlock requires it.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error()).context("set no-new-privileges");
    }
    // SAFETY: restricts this process and what it starts, nothing more.
    if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0_u32) } != 0 {
        return Err(std::io::Error::last_os_error()).context("apply the Landlock rule set");
    }
    drop(ruleset);
    Ok(program.to_vec())
}

fn create_ruleset(handled: u64) -> std::io::Result<OwnedFd> {
    // `struct landlock_ruleset_attr` up to `handled_access_fs`; the kernel
    // takes a shorter structure as one whose later fields are zero.
    let attributes: u64 = handled;
    // SAFETY: the kernel reads `size_of::<u64>()` bytes of `attributes`.
    let descriptor = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::addr_of!(attributes),
            std::mem::size_of::<u64>(),
            0_u32,
        )
    };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the kernel answered a new descriptor, owned here alone.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor as RawFd) })
}

/// `struct landlock_path_beneath_attr`, packed as the kernel declares it.
#[repr(C, packed)]
struct PathBeneath {
    allowed_access: u64,
    parent_fd: i32,
}

fn add_rule(
    ruleset: &OwnedFd,
    rule_set: RuleSet,
    place: BorrowedFd<'_>,
    access: PlaceAccess,
) -> std::io::Result<()> {
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` fills the status of an open descriptor.
    if unsafe { libc::fstat(place.as_raw_fd(), status.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: filled by the successful call above.
    let folder = unsafe { status.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFDIR;
    let rights = rule_set.rights(access, folder);
    if rights == 0 {
        return Ok(());
    }
    let rule = PathBeneath {
        allowed_access: rights,
        parent_fd: place.as_raw_fd(),
    };
    // SAFETY: the kernel reads the packed rule structure.
    if unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            LANDLOCK_RULE_PATH_BENEATH,
            std::ptr::addr_of!(rule),
            0_u32,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Intercepts --seeddesk-confined-git before test harnesses run and write to stdout.
#[cfg(any(test, feature = "test-support"))]
#[used]
#[link_section = ".init_array"]
static CONFINED_GIT_TEST_ENTRY: extern "C" fn(
    libc::c_int,
    *const *const libc::c_char,
    *const *const libc::c_char,
) = confined_git_test_entry;

#[cfg(any(test, feature = "test-support"))]
extern "C" fn confined_git_test_entry(
    argc: libc::c_int,
    argv: *const *const libc::c_char,
    _environment: *const *const libc::c_char,
) {
    if argc < 2 || argv.is_null() {
        return;
    }
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: glibc passes `argc` valid NUL-terminated arguments.
    let arguments = (0..argc as usize)
        .map(|index| unsafe {
            OsStr::from_bytes(std::ffi::CStr::from_ptr(*argv.add(index)).to_bytes()).to_os_string()
        })
        .collect::<Vec<_>>();
    if arguments[1] != CONFINED_GIT_ARGUMENT {
        return;
    }
    std::process::exit(confined_git_helper_main(&arguments[2..]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_set_handles_reads_execution_and_every_offered_write() {
        let rule_set = RuleSet::for_handling(HANDLE_ALL, 3).unwrap();
        let read = ACCESS_READ_FILE | ACCESS_READ_DIR;
        assert_eq!(rule_set.rights(PlaceAccess::Read, true), read);
        assert_eq!(rule_set.rights(PlaceAccess::Read, false), ACCESS_READ_FILE);
        assert_eq!(
            rule_set.rights(PlaceAccess::ReadExecute, false),
            ACCESS_READ_FILE | ACCESS_EXECUTE
        );
        assert_eq!(
            rule_set.rights(PlaceAccess::ReadWrite, false),
            ACCESS_READ_FILE | ACCESS_WRITE_FILE | ACCESS_TRUNCATE
        );
        assert_eq!(
            rule_set.rights(PlaceAccess::ReadWrite, true),
            read | write_rights(3)
        );
        assert_eq!(
            RuleSet::for_handling(HANDLE_ALL, 1).unwrap().handled
                & (ACCESS_REFER | ACCESS_TRUNCATE),
            0
        );
        assert!(RuleSet::for_handling("write", 3).is_none());
    }
}
