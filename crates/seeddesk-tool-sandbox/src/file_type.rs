//! What kind of file a file is, the one way every part of SeedDesk asks: the
//! OpenURI portal before the person picks an app, the desktop's own opening
//! of a file, and File Explorer's Open With.
//!
//! The answer is the one the person's desktop gives. `xdg-mime query
//! filetype` takes its GNOME branch, as SeedDesk's session tells it to, and
//! runs `gio info`, whose shared-mime-info sniffer reads the file's first
//! bytes and matches its name against the glob rules of the system's and the
//! person's own MIME databases. Reading the bytes of a file nobody vouches
//! for is the reason it runs in the tool sandbox: the file is there read-only
//! under its real name, so glob rules still apply, beside read-only views of
//! the person's MIME databases outside `/usr`, and nothing else of the home
//! directory. GIO stays local: no GVfs, no D-Bus, no settings daemon.
//!
//! A check that takes longer than its caller's bound is stopped, so a stuck
//! detector never holds the window or service that asked.

use crate::{changed, sandbox_starts_within, Resource, ToolSandbox};
use seeddesk_wait::Bound;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fmt, io,
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};

/// How long a check may take: what the OpenURI portal always allowed it.
/// Every caller bounds its wait by this on its own clock.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// The detector, which runs `/usr/bin/gio` (`file-type-detection`).
const XDG_MIME: &str = "/usr/bin/xdg-mime";

/// The most of an answer read. A type is at most 255 bytes; anything longer
/// is no type, and the detector is stopped rather than read to its end.
const MAXIMUM_ANSWER: usize = 512;

/// Where the person's own MIME databases are seen, each as `<n>/mime`, or
/// `home/mime` for the one in their data home. Nothing here is ever called
/// `mime` itself, so naming this directory alone names no database.
const DATABASES: &str = "/data";

/// The data directories whose MIME databases the check reads: the person's
/// data home, normally `~/.local/share`, and the system's data directories,
/// in GLib's order of preference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Databases {
    home: Option<PathBuf>,
    system: Vec<PathBuf>,
}

impl Databases {
    pub fn of_this_process() -> Self {
        Self::from_environment(
            std::env::var_os("XDG_DATA_HOME"),
            std::env::var_os("HOME"),
            std::env::var_os("XDG_DATA_DIRS"),
        )
    }

    pub fn new(home: Option<PathBuf>, system: Vec<PathBuf>) -> Self {
        Self { home, system }
    }

    fn from_environment(
        data_home: Option<OsString>,
        home: Option<OsString>,
        data_directories: Option<OsString>,
    ) -> Self {
        let absolute = |value: &OsStr| Some(PathBuf::from(value)).filter(|path| path.is_absolute());
        let home = data_home.as_deref().and_then(absolute).or_else(|| {
            home.as_deref()
                .and_then(absolute)
                .map(|home| home.join(".local/share"))
        });
        let data_directories = data_directories.filter(|value| !value.is_empty());
        let system = std::env::split_paths(
            data_directories
                .as_deref()
                .unwrap_or(OsStr::new("/usr/local/share/:/usr/share/")),
        )
        .filter(|path| path.is_absolute())
        .collect();
        Self { home, system }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Unidentified,
    TimedOut,
    Unavailable(String),
}

/// A reason, for the caller's own sentence about the file.
impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unidentified => formatter.write_str("the file-type check did not identify it"),
            Self::TimedOut => {
                formatter.write_str("the file-type check took too long and was stopped")
            }
            Self::Unavailable(reason) => {
                write!(formatter, "the file-type check could not run: {reason}")
            }
        }
    }
}

/// Identifies `file` (basename `name`, `O_PATH` fd suffices as the detector reads via its own
/// read-only view) in `databases` until `bound`.
/// Directories short-circuit to `inode/directory` without running the detector: GLib types every
/// directory so without reading it, and running would expose its subtree.
pub fn identify(
    file: &impl AsFd,
    name: &OsStr,
    databases: &Databases,
    bound: &impl Bound,
) -> Result<String, Failure> {
    let unavailable = |error: io::Error| Failure::Unavailable(error.to_string());
    let kind = rustix::fs::FileType::from_raw_mode(
        rustix::fs::fstat(file)
            .map_err(io::Error::from)
            .map_err(unavailable)?
            .st_mode,
    );
    if kind.is_dir() {
        return Ok("inode/directory".to_owned());
    }
    let command = detector(file, name, databases).map_err(unavailable)?;
    let (status, answer) = run(command, bound)?;
    if !status.success() {
        return Err(failure_of(status, bound));
    }
    let answer = std::str::from_utf8(&answer)
        .map_err(|_| Failure::Unidentified)?
        .trim();
    if valid(answer) {
        Ok(answer.to_owned())
    } else {
        Err(Failure::Unidentified)
    }
}

fn failure_of(status: ExitStatus, bound: &impl Bound) -> Failure {
    if changed(status) {
        return Failure::Unavailable("the file was changed before it could be checked".to_owned());
    }
    match sandbox_starts_within(bound) {
        Ok(()) => Failure::Unidentified,
        Err(error) => Failure::Unavailable(error.to_string()),
    }
}

/// Executable types, including `application/x-sharedlib` (how PIE binaries are often typed) and
/// Java archives (run by their handler).
/// Scripts and Windows programs are subclasses of `application/x-executable` in the MIME databases.
const PROGRAM_TYPES: [&str; 5] = [
    "application/x-executable",
    "application/x-sharedlib",
    "application/x-pie-executable",
    "application/java-archive",
    "application/x-java-archive",
];

/// The most of one database's `aliases` or `subclasses` file read: the
/// freedesktop.org database's are a few dozen kilobytes.
const MAXIMUM_RELATIONS: u64 = 4 << 20;

/// True if `kind` matches or aliases/subclasses `PROGRAM_TYPES` (e.g. shell/Python/Perl scripts),
/// ignoring file mode bits.
/// Reads only the MIME database relation files, never the target file itself (already classified by
/// the sandboxed check).
pub fn is_program(kind: &str, databases: &Databases) -> bool {
    is_one_of(kind, databases, &PROGRAM_TYPES)
}

/// Types whose default handler executes the file (Windows binaries/installers/shortcuts/batch, Java
/// archives/JNLP, AppImages), so SeedDesk prompts instead of auto-opening.
/// Excludes office-document container types (shared with installers), scripts, and packages whose
/// default apps display them.
const RUNS_WHEN_OPENED_TYPES: [&str; 15] = [
    "application/x-msdownload",
    "application/x-ms-dos-executable",
    "application/vnd.microsoft.portable-executable",
    "application/x-dosexec",
    "application/x-ms-ne-executable",
    "application/x-msi",
    "application/x-ms-shortcut",
    "application/x-bat",
    "application/x-mswinurl",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-jar",
    "application/x-java-jnlp-file",
    "application/vnd.appimage",
    "application/x-iso9660-appimage",
];

pub fn runs_when_opened(kind: &str, databases: &Databases) -> bool {
    is_one_of(kind, databases, &RUNS_WHEN_OPENED_TYPES)
}

pub const MAX_DESKTOP_ENTRY_BYTES: u64 = 1024 * 1024;
const MAX_DESKTOP_ENTRY_SCAN: usize = 4096;
const MAX_DESKTOP_ENTRY_DEPTH: usize = 16;

pub fn find_desktop_entry(desktop_id: &str, databases: &Databases) -> Option<PathBuf> {
    desktop_entry_copies(desktop_id, databases).next()
}

/// Yields every copy of `desktop_id` across `databases` (user dir first, `-` expanded to `/`
/// subdirs under `applications`), skipping files >`MAX_DESKTOP_ENTRY_BYTES`.
/// Reads all copies because GIO launches the first while SeedDesk's launcher uses the first
/// accepted by its catalogue.
fn desktop_entry_copies<'a>(
    desktop_id: &str,
    databases: &'a Databases,
) -> impl Iterator<Item = PathBuf> + 'a {
    let mut candidates = vec![desktop_id.to_owned()];
    let mut known = HashSet::from([desktop_id.to_owned()]);
    let mut next = 0;
    while next < candidates.len() && candidates.len() < MAX_DESKTOP_ENTRY_SCAN {
        let candidate = candidates[next].clone();
        next += 1;
        if candidate.matches('/').count() >= MAX_DESKTOP_ENTRY_DEPTH {
            continue;
        }
        for (position, byte) in candidate.bytes().enumerate() {
            if byte != b'-' {
                continue;
            }
            let mut nested = candidate.clone();
            nested.replace_range(position..=position, "/");
            if known.insert(nested.clone()) {
                candidates.push(nested);
                if candidates.len() >= MAX_DESKTOP_ENTRY_SCAN {
                    break;
                }
            }
        }
    }
    candidates.retain(|candidate| {
        !candidate
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    });
    databases
        .home
        .iter()
        .chain(&databases.system)
        .flat_map(move |root| {
            let applications = root.join("applications");
            candidates
                .clone()
                .into_iter()
                .map(move |candidate| applications.join(candidate))
        })
        .filter(|path| {
            // Exported applications and user overrides may be symlinks.
            // Bound the regular target, retaining the selected location and
            // root precedence rather than substituting its canonical path.
            std::fs::metadata(path).is_ok_and(|metadata| {
                metadata.file_type().is_file() && metadata.len() <= MAX_DESKTOP_ENTRY_BYTES
            })
        })
}

/// The programs that run whatever file they are handed, wherever in their
/// command they stand.
const FILE_RUNNERS: &[&str] = &[
    "wine",
    "wine64",
    "wine-stable",
    "wine-development",
    "wine-staging",
    "wineconsole",
];

/// Interpreters/toolchains matched anywhere in a command (program, wrapper, option value, shell
/// command), intentionally over-matching apps that merely run through one.
/// A false match only prompts, whereas a miss launches a file unasked; this known list cannot be
/// complete.
const RUNTIMES: &[&str] = &[
    "java",
    "javaw",
    "javaws",
    // Ubuntu's check in front of a runtime, which then runs the file.
    "cautious-launcher",
    "mono",
    "dotnet",
    "appimage-run",
    "sh",
    "bash",
    "dash",
    "zsh",
    "ksh",
    "mksh",
    "fish",
    "csh",
    "tcsh",
    "python",
    "python3",
    "pypy",
    "ipython",
    "jython",
    "perl",
    "ruby",
    "jruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "qjs",
    "rhino",
    "gjs",
    "gjs-console",
    "lua",
    "luajit",
    // Runs a LÖVE game, whose Lua code has the full standard library.
    "love",
    "php",
    "tclsh",
    "wish",
    "expect",
    "R",
    "Rscript",
    "julia",
    // Runs an Octave or MATLAB script it is given, then exits.
    "octave",
    "octave-cli",
    "guile",
    "racket",
    "escript",
    "elixir",
    "groovy",
    "jshell",
    "jbang",
    "scala",
    "clojure",
    "pwsh",
    "csharp",
    "swipl",
    "sbcl",
    "clisp",
    "ocaml",
    "runghc",
    "runhaskell",
    "raku",
    "rakudo",
    "awk",
    "gawk",
    "mawk",
    // Compiles and runs a Go source file (`go run`).
    "go",
    // Runs a Python program in its own environment (`uv run`).
    "uv",
    // Compiles and runs a C source file (`tcc -run`).
    "tcc",
    // Runs an x86-64 program on another processor, executable bit or not.
    "box64",
    // Runs an x86 program on another processor, executable bit or not.
    "box86",
];

/// True if `desktop_id` is Wine or any copy/Exec line of its main group may execute its argument
/// (unreadable/non-UTF-8 copies fail closed as true; missing or Exec-less entries return false).
/// Unions GIO and SeedDesk launcher parsing across copies, `Exec` lines, quoting, escapes, and
/// comments so neither can open a file unasked.
pub fn program_runs_its_file(desktop_id: &str, databases: &Databases) -> bool {
    // What Wine itself registers: one entry for the launcher, and one for
    // every type a Windows program in a prefix says it opens.
    if desktop_id == "wine.desktop" || desktop_id.starts_with("wine-") {
        return true;
    }
    desktop_entry_copies(desktop_id, databases).any(|copy| match entry_commands(&copy) {
        None => true,
        Some(entry) => entry
            .commands
            .iter()
            .any(|command| command_runs_its_file(command, &entry.names)),
    })
}

struct EntryCommands {
    /// Every `Exec` value, its string escapes undone.
    commands: Vec<String>,
    /// Every `Name` value, localized ones included, its string escapes
    /// undone: what a command's `%c` stands for.
    names: Vec<String>,
}

/// Extracts all `[Desktop Entry]` `Exec` and `Name` values (or `None` if unreadable/non-UTF-8),
/// truncating values at NUL like GLib and unioning GLib's ASCII trimming with SeedDesk's Unicode
/// trimming.
/// Opens on Unicode-trimmed `[Desktop Entry]` and closes only on GLib group headers so key lines
/// like `\u{a0}[C]=]` cannot hide subsequent `Exec` lines.
fn entry_commands(path: &Path) -> Option<EntryCommands> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_DESKTOP_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_DESKTOP_ENTRY_BYTES {
        return None;
    }
    let mut in_entry = false;
    let mut entry = EntryCommands {
        commands: Vec::new(),
        names: Vec::new(),
    };
    for line in std::str::from_utf8(&bytes).ok()?.lines() {
        if line.trim() == "[Desktop Entry]" {
            in_entry = true;
        } else if is_glib_group_line(line) {
            in_entry = false;
        } else if let Some((key, value)) = line.split_once('=').filter(|_| in_entry) {
            let value = unescaped(value.split('\0').next().unwrap_or_default());
            let key = key.trim();
            if key == "Exec" {
                entry.commands.push(value);
            } else if key == "Name" || key.starts_with("Name[") && key.ends_with(']') {
                entry.names.push(value);
            }
        }
    }
    Some(entry)
}

fn is_glib_group_line(line: &str) -> bool {
    line.trim_start_matches(|character: char| character.is_ascii_whitespace())
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .is_some_and(|(_, after)| {
            after
                .chars()
                .all(|character| matches!(character, ' ' | '\t'))
        })
}

/// `value` with a desktop entry's string escapes `\s \n \t \r \\` undone;
/// a backslash before any other character stays.
fn unescaped(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('s') => text.push(' '),
            Some('n') => text.push('\n'),
            Some('t') => text.push('\t'),
            Some('r') => text.push('\r'),
            Some('\\') => text.push('\\'),
            other => {
                text.push('\\');
                text.extend(other);
            }
        }
    }
    text
}

/// Models `\\\n` handling: `joined=true` drops it to join words (GLib outside quotes);
/// `joined=false` keeps `\` literal and splits there (SeedDesk's launcher, and GLib after `\\`).
fn line_breaks_read(command: &str, joined: bool) -> String {
    if joined {
        command.replace("\\\n", "")
    } else {
        command.to_owned()
    }
}

/// Extracts candidate command names by expanding `%c` to `entry_name` (or empty) and stripping `%?`
/// field codes (unknown codes vanish, so `pyth%xon3` -> `python3`), `\\\n` per `joined`, quotes,
/// and backslashes.
/// Splits on chars outside `[A-Za-z0-9._-/]` so names beside `=`, `:`, or `;` (`--command=love`,
/// `cd /x;python3`) are still matched.
fn names(command: &str, entry_name: Option<&str>, joined: bool) -> Vec<String> {
    let mut expanded = String::with_capacity(command.len());
    let mut characters = command.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            expanded.push(character);
        } else if characters.next() == Some('c') {
            expanded.push_str(entry_name.unwrap_or_default());
        }
    }
    line_breaks_read(&expanded, joined)
        .replace(['\'', '"', '\\'], "")
        .split(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/'))
        })
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Strips a trailing version (ASCII digits/dots and one preceding `-`/`_`) so `python3.12` ->
/// `python`, `guile-3.0` -> `guile`, and `wine-9.0` -> `wine` (unversioned names stay unchanged).
fn family(name: &str) -> &str {
    let stem =
        name.trim_end_matches(|character: char| character.is_ascii_digit() || character == '.');
    if stem.len() == name.len() {
        return name;
    }
    stem.strip_suffix(['-', '_']).unwrap_or(stem)
}

fn is_runner(name: &str) -> bool {
    let basename = name.rsplit('/').next().unwrap_or(name);
    [basename, family(basename)]
        .iter()
        .any(|name| FILE_RUNNERS.contains(name) || RUNTIMES.contains(name))
}

/// Skips `env` (`-u`/`-C`/`--unset`/`--chdir` + arg,
/// `-i`/`-0`/`--ignore-environment`/`--null`/`--`, `KEY=val`), failing closed on unknown flags or
/// any quote/backslash (GLib vs SeedDesk quoting/escape divergence).
/// Also returns true if the reached program word is missing (GLib runs the file), contains `%`
/// (field code expansion), or starts with `#` (GLib comment hiding the real program).
fn program_is_the_file_or_unknown(words: &[&str]) -> bool {
    let bare = |word: &str| word.replace(['\'', '"', '\\'], "");
    let quoted = |word: &str| word.contains(['\'', '"', '\\']);
    let mut words = words.iter().copied();
    let mut program = words.next();
    if let Some(first) = program.filter(|first| {
        let first = bare(first);
        first.rsplit('/').next() == Some("env")
    }) {
        if quoted(first) {
            return true;
        }
        program = None;
        while let Some(word) = words.next() {
            if quoted(word) {
                return true;
            }
            match word {
                "-i" | "-0" | "--ignore-environment" | "--null" | "--" => {}
                "-u" | "-C" | "--unset" | "--chdir" => {
                    if words.next().is_some_and(quoted) {
                        return true;
                    }
                }
                option if option.starts_with('-') => return true,
                assignment if assignment.contains('=') => {}
                reached => {
                    program = Some(reached);
                    break;
                }
            }
        }
    }
    let Some(program) = program.map(bare) else {
        return true;
    };
    program.contains('%') || program.starts_with('#')
}

/// True if an unescaped `Exec` value names any known runner/family anywhere (across all
/// `entry_names` for `%c`) or triggers `program_is_the_file_or_unknown`.
/// Evaluates both joined and split `\\\n` readings (`line_breaks_read`), matching if either runs
/// the file.
fn command_runs_its_file(command: &str, entry_names: &[String]) -> bool {
    let entry_names: Vec<Option<&str>> = if entry_names.is_empty() {
        vec![None]
    } else {
        entry_names.iter().map(|name| Some(name.as_str())).collect()
    };
    [true, false].into_iter().any(|joined| {
        let named_runner = entry_names.iter().any(|entry_name| {
            names(command, *entry_name, joined)
                .iter()
                .any(|name| is_runner(name))
        });
        let read = line_breaks_read(command, joined);
        named_runner || program_is_the_file_or_unknown(&read.split_whitespace().collect::<Vec<_>>())
    })
}

/// Whether `kind`, after its alias is resolved, or any type it is a sub-class
/// of, is one of `types`.
fn is_one_of(kind: &str, databases: &Databases, types: &[&str]) -> bool {
    let relations = Relations::of(databases);
    let mut seen = vec![relations.canonical(kind).to_owned()];
    let mut index = 0;
    while let Some(current) = seen.get(index).cloned() {
        if types.contains(&current.as_str()) {
            return true;
        }
        for parent in relations.parents(&current) {
            let parent = relations.canonical(parent).to_owned();
            if !seen.contains(&parent) {
                seen.push(parent);
            }
        }
        index += 1;
    }
    false
}

/// The aliases and sub-class relations of the MIME databases, as
/// `update-mime-database` wrote them beside each one.
#[derive(Default)]
struct Relations {
    aliases: Vec<(String, String)>,
    parents: Vec<(String, String)>,
}

impl Relations {
    fn of(databases: &Databases) -> Self {
        let mut relations = Self::default();
        for directory in databases.home.iter().chain(&databases.system) {
            let mime = directory.join("mime");
            relations.aliases.extend(pairs(&mime.join("aliases")));
            relations.parents.extend(pairs(&mime.join("subclasses")));
        }
        relations
    }

    fn canonical<'a>(&'a self, kind: &'a str) -> &'a str {
        self.aliases
            .iter()
            .find(|(alias, _)| alias == kind)
            .map_or(kind, |(_, canonical)| canonical.as_str())
    }

    fn parents<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a str> {
        self.parents
            .iter()
            .filter(move |(child, _)| child == kind)
            .map(|(_, parent)| parent.as_str())
    }
}

/// The `first second` lines of one relation file; nothing when it is absent
/// or unreadable, as a data directory without a database adds nothing.
fn pairs(path: &Path) -> Vec<(String, String)> {
    use std::io::Read;
    let mut text = String::new();
    let read = std::fs::File::open(path)
        .and_then(|file| file.take(MAXIMUM_RELATIONS).read_to_string(&mut text));
    if read.is_err() {
        return Vec::new();
    }
    text.lines()
        .filter_map(|line| {
            let (first, second) = line.trim().split_once(' ')?;
            (valid(first) && valid(second.trim()))
                .then(|| (first.to_owned(), second.trim().to_owned()))
        })
        .collect()
}

fn detector(file: &impl AsFd, name: &OsStr, databases: &Databases) -> io::Result<Command> {
    let mut sandbox = ToolSandbox::new(XDG_MIME);
    let input = sandbox.input(file, name)?;
    sandbox
        .args([
            OsStr::new("query"),
            OsStr::new("filetype"),
            input.as_os_str(),
        ])
        // `which` finds gio, and the pipeline grep and cut, on this path.
        .env("PATH", "/usr/bin:/bin")
        // What SeedDesk's session exports, which sends xdg-mime to gio.
        .env("GNOME_DESKTOP_SESSION_ID", "SeedDesk")
        // The local file system alone: no GVfs daemon or volume monitor,
        // which would reach for the session bus, and no settings daemon.
        .env("GIO_USE_VFS", "local")
        .env("GIO_USE_VOLUME_MONITOR", "unix")
        .env("GSETTINGS_BACKEND", "memory")
        // A crash leaves no core dump holding the file's bytes.
        .limit(Resource::CoreDump, 0);
    let home = Path::new(DATABASES).join("home");
    bind_database(&mut sandbox, databases.home.as_deref(), &home)?;
    sandbox.env("XDG_DATA_HOME", &home);
    // /usr is the sandbox's own; another directory's database is bound in
    // its place in the order, and a directory without one adds nothing.
    let mut system = Vec::new();
    for (index, directory) in databases.system.iter().enumerate() {
        if directory.starts_with("/usr") {
            system.push(directory.clone());
        } else {
            let inside = Path::new(DATABASES).join(index.to_string());
            if bind_database(&mut sandbox, Some(directory), &inside)? {
                system.push(inside);
            }
        }
    }
    // An empty list would make GLib read its defaults instead of nothing.
    if system.is_empty() {
        system.push(DATABASES.into());
    }
    sandbox.env(
        "XDG_DATA_DIRS",
        std::env::join_paths(system)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
    );
    sandbox.command()
}

fn bind_database(
    sandbox: &mut ToolSandbox,
    host: Option<&Path>,
    inside: &Path,
) -> io::Result<bool> {
    use rustix::fs::{open, Mode, OFlags};
    let Some(host) = host else {
        return Ok(false);
    };
    // Followed like GLib follows it: a linked database is still the person's.
    let database = match open(
        host.join("mime"),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(database) => database,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    sandbox.read_only_directory(&database, inside.join("mime"))?;
    Ok(true)
}

/// Runs the detector until it has answered and ended, or `bound` passes or
/// its answer outgrows any type; the detector is stopped and reaped on every
/// way out.
fn run(mut command: Command, bound: &impl Bound) -> Result<(ExitStatus, Vec<u8>), Failure> {
    use seeddesk_wait::{bounded_output, Bounded, Output};
    command.stdin(Stdio::null()).stderr(Stdio::null());
    match bounded_output(&mut command, Output::Stdout, MAXIMUM_ANSWER, bound) {
        Ok(Bounded::Finished { status, output }) => Ok((status, output)),
        Ok(Bounded::TooLong) => Err(Failure::Unidentified),
        Ok(Bounded::TimedOut) => Err(Failure::TimedOut),
        Err(error) => Err(Failure::Unavailable(error.to_string())),
    }
}

/// Whether `value` is one MIME type, `kind/subtype`, as an association table
/// can name it.
fn valid(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && !subtype.contains('/')
        && value.len() <= 255
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b';')
}

#[cfg(test)]
#[path = "file_type_tests.rs"]
mod tests;
