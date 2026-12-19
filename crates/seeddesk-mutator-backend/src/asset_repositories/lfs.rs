//! The large files an external repository's approved commit keeps with Git
//! LFS.
//!
//! Before the person approves a commit, an external clone runs Git
//! hermetically ([`GitSetup::Hermetic`]), which names no Git LFS filter: a
//! checkout writes each pointer file as committed, and no Git command
//! SeedDesk runs on an external clone starts git-lfs, before approval or
//! after. Once the clone has the approved commit checked out, and before the
//! builder builds it, the guardian brings that commit's large files into the
//! clone's working tree, where the build and the first phase's reading of an
//! app's icon on this computer find them. The roles are split:
//!
//! - SeedDesk lists the commit's Git LFS files from its Git objects, never
//!   from disk ([`lfs_files`]): Git's own attribute logic says which paths
//!   Git LFS keeps, and each pointer must be in the one encoding the Git LFS
//!   specification allows. A commit keeping program source in Git LFS, which
//!   the Quarantine review cannot show, is refused, as is a pointer in any
//!   other form and a file Git did not check out where the commit lists it.
//! - git-lfs only downloads the objects the clone's store lacks, with
//!   `git lfs fetch`, in a throwaway Git directory SeedDesk makes from
//!   nothing of the repository's: pointer blobs SeedDesk encodes itself, the
//!   address the person entered and the one server address the repository's
//!   `.lfsconfig` names ([`named_server`]); every other setting of that file
//!   is ignored. It runs in a sandbox where only the throwaway is writable,
//!   with no credential helper and no kept sign-in.
//! - SeedDesk takes from the throwaway nothing but the object files, each
//!   checked by its size and SHA-256, keeps them in the clone's store
//!   (`.git/seeddesk-lfs/objects`) and puts them into the working tree itself
//!   ([`place`]) as hard links, through folders opened without following any
//!   link. Each placed path carries Git's assume-unchanged bit, so the clone
//!   still reads as clean, and the pointer files are put back ([`unplace`])
//!   before Git moves the clone.
//!
//! These rules hold for every later change:
//!
//! 1. git-lfs runs only `git lfs env` and `git lfs fetch`, only in a
//!    throwaway directory, in a sandbox built from an empty root
//!    ([`super::sandbox_root`]), which shows nothing of the home but the
//!    throwaway, `~/.netrc` and a git-lfs installed there, nothing of `/run`
//!    and `/tmp`, and no socket but the proxy's; only that directory is
//!    writable to it. SeedDesk takes from the throwaway nothing but object
//!    files it checks against pointers it parsed from Git objects, and runs
//!    no Git command in the throwaway after git-lfs has run there.
//! 2. Every Git command that moves an external clone's `HEAD` or rewrites its
//!    index calls [`unplace`] first. Today that is the approval's
//!    fast-forward; the rewrite of the checkout attributes forgets the
//!    placement instead ([`forget_placement`]), since it writes every pointer
//!    file again itself.
//! 3. [`is_program_source`] and [`is_lfs_pointer`] are the one definition the
//!    download and the Quarantine review card share.
//! 4. The download gets no credential helper, no kept sign-in and no SSH key
//!    or agent while the git-lfs the supported distributions ship (3.4.1 on
//!    Ubuntu 24.04 and Linux Mint 22) predates the changes upstream's 3.6.1
//!    made to what it hands Git's credential helpers. Lifting this later means
//!    first checking the distribution package's changelog for that fix. So a
//!    repository whose LFS server needs a sign-in builds no new approved
//!    commit, unless `~/.netrc` holds one for that server; the page says the
//!    download failed.
//!
//! The LFS server, its download links and the redirects it answers with are
//! the repository's to choose, so git-lfs runs in a network namespace of its
//! own whose only way out is a host egress proxy admitting any public host
//! ([`DomainEgressPolicy::any_public_host`]): every connection is refused
//! when the name it asks for leads to this computer or to a network this
//! computer is on. A program's proxy settings alone would not do, since Git
//! LFS reaches local addresses without a proxy. git-lfs never uses SSH: an
//! SSH address is downloaded from over HTTPS ([`web_address`]). Inside the
//! sandbox it sees the installed system, its own program and `~/.netrc`, all
//! read-only, and no Git setting of the person's; it writes only the
//! throwaway, none of which SeedDesk reads except the checked objects and all
//! of which is deleted; it reaches no socket of this account but the proxy;
//! it sees no other process; and it cannot outlive its run. What it reads it
//! can send to any public host through the proxy.
//!
//! A commit whose attributes name no LFS filter needs nothing. The builder
//! builds an external commit only once [`downloaded`] says so for it.

use super::{
    git, git_command, installer, log, own_text, quiet_git_environment, repository_text, run_git,
    sandbox_root::{self, EGRESS_SOCKET_INSIDE, MUTATOR_BIN_INSIDE},
    text, GitSetup, Locations, RepositoryEntry, CLONE_TIMEOUT, FETCH_INTERVAL, LOCAL_GIT_TIMEOUT,
};
use crate::{
    bounded_command_output_with_own_proc, AuxiliaryDescriptors, BoundedCommandOutput,
    MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};
use seeddesk_asset_repositories::{credentials, holds, remote, status};
use seeddesk_core::{
    beneath,
    egress_proxy::{DomainEgressPolicy, EgressDecision, HostEgressServer},
    spawner::{ChildValue, SlotRange},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// The size every Git LFS pointer file stays below; Git LFS reads no larger
/// file as one.
pub(crate) const MAX_POINTER_BYTES: usize = 1024;

/// Matches any byte sequence Git LFS may read as a pointer (< [`MAX_POINTER_BYTES`], non-UTF-8
/// allowed, `\n`-only lines).
/// Shared with the Quarantine review card and [`is_program_source`] refusal so both agree on LFS
/// files—keep them in step.
pub(crate) fn is_lfs_pointer(bytes: &[u8]) -> bool {
    if bytes.len() >= MAX_POINTER_BYTES {
        return false;
    }
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.trim_start().split('\n');
    lines
        .next()
        .is_some_and(|first| first.starts_with("version http") || first.starts_with("ext-"))
        && lines.any(|line| line.starts_with("oid "))
}

/// True for Rust/Cargo/`.cargo` or C/C++/asm sources and headers that build scripts can compile
/// with host tools.
/// Refused in Git LFS because Quarantine review reads only the pointer—keep in step with the review
/// card.
pub(crate) fn is_program_source(path: &[u8]) -> bool {
    const NAMES: [&[u8]; 4] = [
        b"Cargo.toml",
        b"Cargo.lock",
        b"rust-toolchain",
        b"rust-toolchain.toml",
    ];
    const SUFFIXES: [&[u8]; 12] = [
        b".rs", b".c", b".h", b".cc", b".cpp", b".cxx", b".hh", b".hpp", b".hxx", b".s", b".S",
        b".asm",
    ];
    let mut components = path.split(|byte| *byte == b'/');
    if components.clone().any(|component| component == b".cargo") {
        return true;
    }
    let Some(name) = components.next_back() else {
        return false;
    };
    NAMES.contains(&name)
        || SUFFIXES
            .iter()
            .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

pub(super) const LFS_REPORT: &str = "lfs";

/// File in the clone's Git directory naming the commit whose large files are
/// in place (or that keeps none), written once every file is placed and
/// marked. [`downloaded`] reads it.
const PLACED_FILE: &str = "seeddesk-lfs-placed";

/// Written beside PLACED_FILE for compatibility with older SeedDesk builds.
const DOWNLOADED_FILE: &str = "seeddesk-lfs-downloaded";

/// Git-dir marker for the commit whose large files may stand in the working tree: written before
/// placing the first
/// file and removed only after all pointers are restored, so interrupted placements are rolled back
/// before Git moves the clone.
const PLACING_FILE: &str = "seeddesk-lfs-placing";

/// File in the clone's Git directory naming the commit last tried and when,
/// so a failing download is tried again only after [`FETCH_INTERVAL`].
const ATTEMPT_FILE: &str = "seeddesk-lfs-attempt";

/// The store's folder in the clone's Git directory; its `objects` folder holds
/// each checked object under its SHA-256, owner-only.
const STORE: &str = "seeddesk-lfs";

/// Where git-lfs kept its objects in a clone it filled itself, before
/// SeedDesk placed the files.
const LEGACY_OBJECTS: &str = "lfs";

const BLOBS_PER_READ: usize = 1000;

/// The most input one Git command is handed at once, below the bound every
/// auxiliary command's input has.
const INPUT_BATCH_BYTES: usize = 768 * 1024;

/// The pointer versions git-lfs 3.4.1 accepts.
const POINTER_VERSIONS: [&str; 3] = [
    "http://git-media.io/v/2",
    "https://hawser.github.com/spec/v1",
    "https://git-lfs.github.com/spec/v1",
];

/// The read-only home folder inside the Git LFS download sandbox, holding
/// only `~/.netrc` when present.
const HOME_INSIDE: &str = "/ephemeral-home";

/// Where the found `git-lfs` executable is bound read-only inside the
/// download sandbox.
const GIT_LFS_INSIDE: &str = "/run/seeddesk-git-lfs/git-lfs";

/// Whether the large files of `commit`, checked out in the clone at
/// `directory`, are in place, or `commit` keeps none.
pub(crate) fn downloaded(directory: &Path, commit: &str) -> bool {
    read_record(directory, PLACED_FILE).is_some_and(|recorded| recorded == commit)
}

/// Forget which commit's large files the clone at `directory` holds, before
/// its working tree is written again with the committed pointer files. The
/// next pass places them again from the store, with no download.
pub(super) fn forget_placement(directory: &Path) -> io::Result<()> {
    for file in [PLACED_FILE, DOWNLOADED_FILE, PLACING_FILE] {
        remove_record(directory, file)?;
    }
    Ok(())
}

struct LfsFile {
    path: Vec<u8>,
    executable: bool,
    pointer: Vec<u8>,
    /// The object's SHA-256, 64 lower-case hex digits.
    oid: String,
    size: u64,
}

struct Listing {
    files: Vec<LfsFile>,
    /// Whether the commit holds `.lfsconfig` as a regular file.
    lfsconfig: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum LfsRefusal {
    ProgramSourceInLfs(Vec<u8>),
    CheckoutMismatch(Vec<u8>),
    PointerUnreadable(Vec<u8>),
    /// `.lfsconfig` names a server address SeedDesk does not use, redacted.
    ServerAddress(String),
}

impl LfsRefusal {
    fn rule(&self) -> &'static str {
        match self {
            Self::ProgramSourceInLfs(_) => "program_source",
            Self::CheckoutMismatch(_) => "checkout_mismatch",
            Self::PointerUnreadable(_) => "pointer_unreadable",
            Self::ServerAddress(_) => "server_address",
        }
    }

    fn message(&self) -> &'static str {
        match self {
            Self::ProgramSourceInLfs(_) => "This repository's approved commit keeps program source in Git LFS, which the review cannot show. SeedDesk builds other people's apps only from source the review shows, so it downloads no large files for this commit and builds nothing new from it.",
            Self::CheckoutMismatch(_) => "This repository's approved commit holds a file kept in Git LFS that is not where the commit lists it once checked out, so SeedDesk puts no large files in place for this commit and builds nothing new from it.",
            Self::PointerUnreadable(_) => "This repository's approved commit holds a Git LFS pointer file in a form Git LFS never writes, so SeedDesk downloads no large files for this commit and builds nothing new from it.",
            Self::ServerAddress(_) => "This repository's .lfsconfig names a large-file server address SeedDesk does not use, so it downloads no large files for this commit and builds nothing new from it. SeedDesk uses only network addresses made of letters, digits and - . _ ~ / : @ +.",
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::ProgramSourceInLfs(path)
            | Self::CheckoutMismatch(path)
            | Self::PointerUnreadable(path) => {
                format!("Path: {}", String::from_utf8_lossy(path).escape_debug())
            }
            Self::ServerAddress(address) => format!("Server address: {}", address.escape_debug()),
        }
    }
}

/// Places large files for the checked-out approved `commit` and reports failures on [`LFS_REPORT`].
/// Caller must hold the clone's maintenance lock.
pub(super) fn settle(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    commit: &str,
    now_unix_ms: u64,
) {
    settle_finding(
        locations,
        entry,
        directory,
        commit,
        now_unix_ms,
        &find_program,
    );
}

fn settle_finding(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    commit: &str,
    now_unix_ms: u64,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) {
    if downloaded(directory, commit) {
        clear_report(locations, entry);
        return;
    }
    let fail = |message: &str, detail: Option<&str>| {
        installer::report_on(
            locations,
            &entry.name,
            LFS_REPORT,
            true,
            message,
            detail,
            now_unix_ms,
        );
    };
    let unreadable = "SeedDesk could not read whether the approved commit keeps large files with Git LFS, so it builds nothing new yet. It tries again in a few minutes.";
    let unplaced = "SeedDesk could not put the large files the approved commit keeps with Git LFS in place, so it builds nothing new yet. It tries again in a few minutes.";
    if let Err(detail) = migrate(locations, directory) {
        return fail(unplaced, Some(&detail));
    }
    match uses_lfs(locations, directory, commit) {
        Ok(false) => {
            // A store left from an earlier commit is emptied; none is made.
            let store = fs::symlink_metadata(directory.join(".git").join(STORE))
                .is_ok()
                .then(|| Store::open(directory).ok())
                .flatten();
            return finish(locations, entry, directory, commit, &[], store.as_ref());
        }
        Ok(true) => {}
        Err(detail) => return fail(unreadable, Some(&detail)),
    }
    let listing = match lfs_files(locations, directory, commit) {
        Ok(Ok(listing)) => listing,
        Ok(Err(refusal)) => return refuse(locations, entry, commit, &refusal, now_unix_ms),
        Err(detail) => return fail(unreadable, Some(&detail)),
    };
    let store = match Store::open(directory) {
        Ok(store) => store,
        Err(error) => return fail(unplaced, Some(&error.to_string())),
    };
    // Every file must stand where the commit lists it before anything is
    // downloaded for it.
    if let Some(path) = listing
        .files
        .iter()
        .find(|file| standing(directory, file, &store).is_none())
    {
        let refusal = LfsRefusal::CheckoutMismatch(path.path.clone());
        return refuse(locations, entry, commit, &refusal, now_unix_ms);
    }
    let missing = store.missing(&listing.files);
    if !missing.is_empty() {
        let server = match named_server(locations, directory, commit, listing.lfsconfig) {
            Ok(Ok(server)) => server,
            Ok(Err(refusal)) => return refuse(locations, entry, commit, &refusal, now_unix_ms),
            Err(detail) => return fail(unreadable, Some(&detail)),
        };
        let Some(git_lfs) = find("git-lfs") else {
            return fail(
                "This repository keeps large files with Git LFS, and git-lfs is not installed on this computer, so SeedDesk builds nothing new from it. Install git-lfs; SeedDesk then downloads the files and builds the approved commit.",
                None,
            );
        };
        if attempted_recently(directory, commit, now_unix_ms) {
            return;
        }
        record(directory, ATTEMPT_FILE, &format!("{commit} {now_unix_ms}"));
        log(format!(
            "asset_repositories_lfs_download_started name={} commit={commit} objects={}",
            entry.name,
            missing.len()
        ));
        let branch = clone_branch(locations, directory);
        let download = Download {
            locations,
            entry,
            store: &store,
            missing: &missing,
            server: server.as_deref(),
            branch: &branch,
            git_lfs: &git_lfs,
        };
        if let Err(error) = download.run() {
            return report_not_downloaded(locations, entry, commit, error, now_unix_ms);
        }
        log(format!(
            "asset_repositories_lfs_downloaded name={} commit={commit}",
            entry.name
        ));
    }
    match place(locations, directory, commit, &listing.files, &store) {
        Ok(None) => finish(
            locations,
            entry,
            directory,
            commit,
            &listing.files,
            Some(&store),
        ),
        Ok(Some(refusal)) => refuse(locations, entry, commit, &refusal, now_unix_ms),
        Err(detail) => fail(unplaced, Some(&detail)),
    }
}

/// Record that `commit`'s large files are in place, last, then forget the
/// attempt and the report and delete the store's objects `files` do not name.
fn finish(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    commit: &str,
    files: &[LfsFile],
    store: Option<&Store>,
) {
    record(directory, PLACED_FILE, commit);
    record(directory, DOWNLOADED_FILE, commit);
    let _ = remove_record(directory, PLACING_FILE);
    let _ = remove_record(directory, ATTEMPT_FILE);
    clear_report(locations, entry);
    let named = files
        .iter()
        .map(|file| file.oid.as_str())
        .collect::<BTreeSet<_>>();
    if let Some(store) = store {
        store.prune(&named);
    }
}

/// Say on the page and, without any of the repository's text, in the log
/// why `commit` gets no large files. Nothing is recorded, so the builder
/// keeps waiting and the report repeats on each pass.
fn refuse(
    locations: &Locations,
    entry: &RepositoryEntry,
    commit: &str,
    refusal: &LfsRefusal,
    now_unix_ms: u64,
) {
    log(format!(
        "asset_repositories_lfs_refused name={} commit={commit} rule={}",
        entry.name,
        refusal.rule()
    ));
    installer::report_on(
        locations,
        &entry.name,
        LFS_REPORT,
        true,
        refusal.message(),
        Some(&refusal.detail()),
        now_unix_ms,
    );
}

fn report_not_downloaded(
    locations: &Locations,
    entry: &RepositoryEntry,
    commit: &str,
    error: DownloadError,
    now_unix_ms: u64,
) {
    let (message, detail) = match error {
        DownloadError::Local(endpoints) => {
            log(format!(
                "asset_repositories_lfs_local_location_refused name={} commit={commit} endpoints={}",
                entry.name,
                repository_text(entry.trust, &endpoints.join(" "))
            ));
            (
                "This repository names a local LFS location; SeedDesk downloads LFS files only from network servers, so it builds nothing new from it.",
                format!("Git LFS would read from: {}", endpoints.join(", ")),
            )
        }
        DownloadError::Failed(detail) => {
            log(format!(
                "asset_repositories_lfs_download_failed name={} commit={commit} reason={}",
                entry.name,
                repository_text(entry.trust, &detail)
            ));
            (
                "SeedDesk could not download the large files the approved commit keeps with Git LFS, so it builds nothing new yet. It tries again in a few minutes. Git LFS may reach public servers on the internet for them, but not this computer's own addresses or private addresses on your network. It never uses your SSH key or a saved sign-in. If the server asks for a sign-in, add this line to the file .netrc in your home folder, with an access token as the password: machine SERVER login NAME password TOKEN",
                detail,
            )
        }
    };
    installer::report_on(
        locations,
        &entry.name,
        LFS_REPORT,
        true,
        message,
        Some(&detail),
        now_unix_ms,
    );
}

/// Whether any `.gitattributes` file of `commit` hands paths to Git LFS's
/// filter, read from the commit without checking anything out.
fn uses_lfs(locations: &Locations, directory: &Path, commit: &str) -> Result<bool, String> {
    let output = git(
        locations,
        GitSetup::Hermetic,
        Some(directory),
        [
            "grep",
            "--no-color",
            "--files-with-matches",
            "--fixed-strings",
            "-e",
            "filter=lfs",
            commit,
            "--",
            ":(glob)**/.gitattributes",
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) if output.stderr.is_empty() => Ok(false),
        _ => text(Ok(output)).map(|_| false),
    }
}

/// A regular file of the commit small enough to be a pointer.
struct Candidate {
    path: Vec<u8>,
    executable: bool,
    object: String,
}

/// Lists Git LFS files from `commit` objects (never the working tree), matching git-lfs's
/// `filter=lfs` rule so unattributed pointer-shaped blobs keep their committed bytes.
/// Refuses before downloading if program source is in LFS, a path has empty/`.`/`..`/`.git`
/// components, or a pointer is not strict.
fn lfs_files(
    locations: &Locations,
    directory: &Path,
    commit: &str,
) -> Result<Result<Listing, LfsRefusal>, String> {
    // Through `git`, so the checkout attributes are in force first.
    let listing = git(
        locations,
        GitSetup::Hermetic,
        Some(directory),
        ["ls-tree", "-r", "-l", "-z", "--full-tree", commit].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    if !listing.status.success() {
        return Err(text(Ok(listing)).err().unwrap_or_default());
    }
    let malformed = || "Git listed the commit's files in a form SeedDesk does not read.".to_owned();
    let mut candidates = Vec::new();
    let mut lfsconfig = false;
    for record in listing.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        // `<mode> <type> <object> <size>`, the size padded with spaces, then
        // a tab and the path.
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(malformed)?;
        let (header, path) = (&record[..tab], &record[tab + 1..]);
        let fields = header
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect::<Vec<_>>();
        let [mode, _kind, object, size] = fields[..] else {
            return Err(malformed());
        };
        let executable = match mode {
            b"100644" => false,
            b"100755" => true,
            _ => continue,
        };
        if path == b".lfsconfig" {
            lfsconfig = true;
        }
        let size = std::str::from_utf8(size)
            .ok()
            .and_then(|size| size.parse::<u64>().ok())
            .ok_or_else(malformed)?;
        if size >= MAX_POINTER_BYTES as u64 {
            continue;
        }
        let object = std::str::from_utf8(object)
            .ok()
            .filter(|object| object.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(malformed)?;
        candidates.push(Candidate {
            path: path.to_vec(),
            executable,
            object: object.to_owned(),
        });
    }
    let filtered = lfs_filtered(locations, directory, commit, &candidates)?;
    // The blobs to read: every Git LFS candidate, and every program-source
    // path, which is refused as a pointer whatever its attributes say.
    let read = candidates
        .iter()
        .enumerate()
        .filter(|(index, candidate)| filtered.contains(index) || is_program_source(&candidate.path))
        .collect::<Vec<_>>();
    let mut files = Vec::new();
    for batch in read.chunks(BLOBS_PER_READ) {
        let objects = batch
            .iter()
            .map(|(_, candidate)| candidate.object.as_str())
            .collect::<Vec<_>>();
        let bodies = read_blobs(locations, directory, &objects)?;
        for ((index, candidate), body) in batch.iter().zip(bodies) {
            if !is_lfs_pointer(&body) {
                continue;
            }
            if is_program_source(&candidate.path) {
                return Ok(Err(LfsRefusal::ProgramSourceInLfs(candidate.path.clone())));
            }
            if !filtered.contains(index) {
                continue;
            }
            if !checkable_path(&candidate.path) {
                return Ok(Err(LfsRefusal::CheckoutMismatch(candidate.path.clone())));
            }
            let Some((oid, size)) = strict_pointer(&body) else {
                return Ok(Err(LfsRefusal::PointerUnreadable(candidate.path.clone())));
            };
            files.push(LfsFile {
                path: candidate.path.clone(),
                executable: candidate.executable,
                pointer: body,
                oid,
                size,
            });
        }
    }
    Ok(Ok(Listing { files, lfsconfig }))
}

/// Whether every component of `path` names an ordinary entry Git checks out:
/// none empty, `.`, `..` or `.git` in any letter case.
fn checkable_path(path: &[u8]) -> bool {
    path.split(|byte| *byte == b'/').all(|component| {
        !component.is_empty()
            && component != b"."
            && component != b".."
            && !component.eq_ignore_ascii_case(b".git")
    })
}

/// The indices of `candidates` whose `filter` attribute is `lfs` at `commit`,
/// as Git's own attribute logic resolves it: nested `.gitattributes` files,
/// `-filter`, macros, and no symbolic link followed.
fn lfs_filtered(
    locations: &Locations,
    directory: &Path,
    commit: &str,
    candidates: &[Candidate],
) -> Result<BTreeSet<usize>, String> {
    let source = format!("--source={commit}");
    let mut filtered = BTreeSet::new();
    let mut start = 0;
    for batch in input_batches(
        candidates.iter().map(|candidate| candidate.path.as_slice()),
        0,
    ) {
        let output = with_input(
            locations,
            directory,
            &["check-attr", &source, "-z", "--stdin", "filter"],
            &batch.input,
        )?;
        // `<path> NUL filter NUL <value> NUL` for each path, in order.
        let mut fields = output.split(|byte| *byte == 0);
        for (index, candidate) in candidates.iter().enumerate().skip(start).take(batch.count) {
            let (Some(path), Some(b"filter"), Some(value)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err("Git answered the commit's attributes incompletely.".to_owned());
            };
            if path != candidate.path.as_slice() {
                return Err("Git answered the commit's attributes incompletely.".to_owned());
            }
            if value == b"lfs" {
                filtered.insert(index);
            }
        }
        start += batch.count;
    }
    Ok(filtered)
}

/// The bodies of `objects`, each a blob below [`MAX_POINTER_BYTES`], read
/// with one `git cat-file --batch`.
fn read_blobs(
    locations: &Locations,
    directory: &Path,
    objects: &[&str],
) -> Result<Vec<Vec<u8>>, String> {
    let short = || "Git answered the commit's files incompletely.".to_owned();
    let input = objects
        .iter()
        .map(|object| format!("{object}\n"))
        .collect::<String>();
    let output = with_input(
        locations,
        directory,
        &["cat-file", "--batch"],
        input.as_bytes(),
    )?;
    let mut rest = output.as_slice();
    let mut bodies = Vec::with_capacity(objects.len());
    for object in objects {
        // `<object> blob <size>\n<body>\n`
        let line = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or_else(short)?;
        let header = std::str::from_utf8(&rest[..line]).map_err(|_| short())?;
        let mut fields = header.split(' ');
        let (Some(answered), Some("blob"), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(short());
        };
        let size = size.parse::<usize>().map_err(|_| short())?;
        if answered != *object || size >= MAX_POINTER_BYTES {
            return Err(short());
        }
        let body = rest.get(line + 1..line + 1 + size).ok_or_else(short)?;
        if rest.get(line + 1 + size) != Some(&b'\n') {
            return Err(short());
        }
        bodies.push(body.to_vec());
        rest = &rest[line + 2 + size..];
    }
    Ok(bodies)
}

/// Parses a pointer in the strict Git LFS spec encoding: 3 `\n`-terminated lines (`version <v>`
/// accepted by git-lfs 3.4.1, `oid sha256:<64 lower-case hex>`, and `size <decimal>` with no
/// leading zero).
fn strict_pointer(body: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(body).ok()?;
    let mut lines = text.split_inclusive('\n');
    let version = lines.next()?.strip_suffix('\n')?.strip_prefix("version ")?;
    let oid = lines
        .next()?
        .strip_suffix('\n')?
        .strip_prefix("oid sha256:")?;
    let size = lines.next()?.strip_suffix('\n')?.strip_prefix("size ")?;
    if lines.next().is_some()
        || !POINTER_VERSIONS.contains(&version)
        || !is_oid(oid)
        || size.is_empty()
        || !size.bytes().all(|byte| byte.is_ascii_digit())
        || (size.len() > 1 && size.starts_with('0'))
    {
        return None;
    }
    Some((oid.to_owned(), size.parse().ok()?))
}

fn is_oid(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn canonical_pointer(oid: &str, size: u64) -> String {
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
}

struct Batch {
    input: Vec<u8>,
    count: usize,
}

fn input_batches<'a>(items: impl Iterator<Item = &'a [u8]>, terminator: u8) -> Vec<Batch> {
    let mut batches = Vec::new();
    let mut current = Batch {
        input: Vec::new(),
        count: 0,
    };
    for item in items {
        if current.count > 0 && current.input.len() + item.len() + 1 > INPUT_BATCH_BYTES {
            batches.push(std::mem::replace(
                &mut current,
                Batch {
                    input: Vec::new(),
                    count: 0,
                },
            ));
        }
        current.input.extend_from_slice(item);
        current.input.push(terminator);
        current.count += 1;
    }
    if current.count > 0 {
        batches.push(current);
    }
    batches
}

/// Run hermetic Git with `arguments` in the clone at `directory`, handing it
/// `input`, with no checkout-attributes step before it; its output.
fn with_input(
    locations: &Locations,
    directory: &Path,
    arguments: &[&str],
    input: &[u8],
) -> Result<Vec<u8>, String> {
    let mut command = git_command(
        locations,
        GitSetup::Hermetic,
        Some(directory),
        arguments.iter().map(OsStr::new),
    );
    crate::command_bytes_with_input(
        &mut command,
        "Asset Repositories Git command",
        input,
        LOCAL_GIT_TIMEOUT,
        crate::MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
    .map_err(|error| credentials::redact(&format!("{error:#}")).into_owned())
}

/// Run hermetic Git with `arguments` and each of `paths` on its standard
/// input, NUL-terminated, in as many commands as the input needs.
fn with_paths(
    locations: &Locations,
    directory: &Path,
    arguments: &[&str],
    paths: &[&[u8]],
) -> Result<(), String> {
    for batch in input_batches(paths.iter().copied(), 0) {
        with_input(locations, directory, arguments, &batch.input)?;
    }
    Ok(())
}

/// Reads `lfs.url` else `remote.origin.lfsurl` from `commit`'s `.lfsconfig` only when it is a
/// regular file,
/// without following `include.path` and ignoring all other settings.
fn named_server(
    locations: &Locations,
    directory: &Path,
    commit: &str,
    lfsconfig: bool,
) -> Result<Result<Option<String>, LfsRefusal>, String> {
    if !lfsconfig {
        return Ok(Ok(None));
    }
    let blob = format!("--blob={commit}:.lfsconfig");
    for key in ["lfs.url", "remote.origin.lfsurl"] {
        let output = run_git(
            git_command(
                locations,
                GitSetup::Hermetic,
                Some(directory),
                ["config", blob.as_str(), "--no-includes", "--get", key].map(OsStr::new),
            ),
            LOCAL_GIT_TIMEOUT,
        )
        .map_err(|error| error.to_string())?;
        match output.status.code() {
            Some(0) => {}
            // The key is not set.
            Some(1) => continue,
            _ => return text(Ok(output)).map(|_| Ok(None)),
        }
        let value = String::from_utf8_lossy(&output.stdout);
        let value = value.strip_suffix('\n').unwrap_or(&value);
        return Ok(if usable_server(value) {
            Ok(Some(value.to_owned()))
        } else {
            Err(LfsRefusal::ServerAddress(
                credentials::redact(value).into_owned(),
            ))
        });
    }
    Ok(Ok(None))
}

/// Whether SeedDesk hands git-lfs `address` as its server: a network
/// address made only of ASCII letters, digits and `-._~/:@+`, with no
/// control character, white space, `%` or shell special character.
fn usable_server(address: &str) -> bool {
    !address.is_empty()
        && address
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~/:@+".contains(&byte))
        && reached_over_network(address)
}

/// The branch the clone at `directory` has checked out, which the throwaway's
/// commit is put on, so a server deciding by branch name sees the same name.
fn clone_branch(locations: &Locations, directory: &Path) -> String {
    text(run_git(
        git_command(
            locations,
            GitSetup::Hermetic,
            Some(directory),
            ["symbolic-ref", "--quiet", "--short", "HEAD"].map(OsStr::new),
        ),
        LOCAL_GIT_TIMEOUT,
    ))
    .ok()
    .map(|branch| branch.trim().to_owned())
    .filter(|branch| !branch.is_empty())
    .unwrap_or_else(|| "main".to_owned())
}

/// The clone's store of checked objects: `.git/seeddesk-lfs/objects`,
/// owner-only, with each object a file named by its SHA-256, mode `0444`
/// (`0555` for an executable file), hard-linked into the working tree.
struct Store {
    path: PathBuf,
    folder: std::os::fd::OwnedFd,
}

struct Missing {
    oid: String,
    size: u64,
    executable: bool,
}

impl Store {
    /// The store of the clone at `directory`, made when it is missing.
    fn open(directory: &Path) -> io::Result<Self> {
        let git_directory = directory.join(".git");
        let relative = Path::new(STORE).join("objects");
        let path = git_directory.join(&relative);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        let folder = beneath::open_directory(&git_directory, &relative)?;
        Ok(Self { path, folder })
    }

    fn object(&self, oid: &str) -> Option<fs::Metadata> {
        fs::symlink_metadata(self.path.join(oid))
            .ok()
            .filter(fs::Metadata::is_file)
    }

    fn missing(&self, files: &[LfsFile]) -> Vec<Missing> {
        let mut missing = BTreeMap::<&str, Missing>::new();
        for file in files.iter().filter(|file| self.object(&file.oid).is_none()) {
            missing
                .entry(&file.oid)
                .or_insert_with(|| Missing {
                    oid: file.oid.clone(),
                    size: file.size,
                    executable: false,
                })
                .executable |= file.executable;
        }
        missing.into_values().collect()
    }

    fn prune(&self, named: &BTreeSet<&str>) {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return;
        };
        for entry in entries.flatten() {
            let leaf = entry.file_name();
            if !leaf.to_str().is_some_and(|leaf| named.contains(leaf)) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn object_mode(executable: bool) -> u32 {
    if executable {
        0o555
    } else {
        0o444
    }
}

/// Moves `oid` from `folder` (opened under SeedDesk-owned `root` with no symlinks followed) into
/// `store` only if it is a single-link
/// regular file matching `size` and SHA-256 `oid`, re-verifying identity against the opened file
/// after rename.
fn take_object(
    root: &Path,
    folder: &Path,
    oid: &str,
    size: Option<u64>,
    executable: bool,
    store: &Store,
) -> io::Result<bool> {
    let Ok((mut file, length)) = beneath::open_regular_file(root, &folder.join(oid)) else {
        return Ok(false);
    };
    let metadata = file.metadata()?;
    if metadata.nlink() != 1 || size.is_some_and(|size| size != length) {
        return Ok(false);
    }
    if !hashes_to(&mut file, oid, None)? {
        return Ok(false);
    }
    file.set_permissions(fs::Permissions::from_mode(object_mode(executable)))?;
    let source = beneath::open_directory(root, folder)?;
    match beneath::rename_entry(
        source.as_fd(),
        OsStr::new(oid),
        store.folder.as_fd(),
        OsStr::new(oid),
    ) {
        Ok(()) => {}
        // Only when a separate file system is mounted inside the store.
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            return copy_object(&mut file, oid, executable, store);
        }
        Err(error) => return Err(error),
    }
    let taken = store
        .object(oid)
        .is_some_and(|stored| stored.dev() == metadata.dev() && stored.ino() == metadata.ino());
    if !taken {
        let _ = fs::remove_file(store.path.join(oid));
    }
    Ok(taken)
}

/// Copy the checked `file` into `store` as `oid`, hashing what is written.
fn copy_object(
    file: &mut fs::File,
    oid: &str,
    executable: bool,
    store: &Store,
) -> io::Result<bool> {
    file.rewind()?;
    let mut copy = tempfile::Builder::new()
        .prefix(".incoming-")
        .tempfile_in(&store.path)?;
    if !hashes_to(file, oid, Some(copy.as_file_mut()))? {
        return Ok(false);
    }
    copy.as_file()
        .set_permissions(fs::Permissions::from_mode(object_mode(executable)))?;
    copy.persist(store.path.join(oid))
        .map_err(|error| error.error)?;
    Ok(true)
}

/// Whether what `file` holds from where it stands hashes to `oid`, writing it
/// to `copy` as it is read when there is one. One 64 KiB buffer.
fn hashes_to(file: &mut fs::File, oid: &str, mut copy: Option<&mut fs::File>) -> io::Result<bool> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..read]);
        if let Some(copy) = copy.as_deref_mut() {
            copy.write_all(&buffer[..read])?;
        }
    }
    let digest = hasher.finalize();
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(hex == oid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Pointer,
    /// The store's object itself, from a placement cut short earlier.
    Placed,
}

/// Inspects `file` under `directory` through folders opened without following any symlink; returns
/// `None` if a link,
/// directory, or unexpected bytes stand at that path.
fn standing(directory: &Path, file: &LfsFile, store: &Store) -> Option<Standing> {
    let (parent, _) = split_path(&file.path);
    beneath::open_directory(directory, parent).ok()?;
    let (mut handle, size) =
        beneath::open_regular_file(directory, Path::new(OsStr::from_bytes(&file.path))).ok()?;
    let metadata = handle.metadata().ok()?;
    if store
        .object(&file.oid)
        .is_some_and(|object| object.dev() == metadata.dev() && object.ino() == metadata.ino())
    {
        return Some(Standing::Placed);
    }
    if size != file.pointer.len() as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.pointer.len());
    (&mut handle)
        .take(MAX_POINTER_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes == file.pointer).then_some(Standing::Pointer)
}

fn split_path(path: &[u8]) -> (&Path, &OsStr) {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => (
            Path::new(OsStr::from_bytes(&path[..slash])),
            OsStr::from_bytes(&path[slash + 1..]),
        ),
        None => (Path::new(""), OsStr::from_bytes(path)),
    }
}

/// Hard-links store objects into `directory` and marks them assume-unchanged; verifies every file
/// is a pointer or already placed
/// before replacing any (else [`LfsRefusal::CheckoutMismatch`]). Caller must hold the clone's
/// maintenance lock.
fn place(
    locations: &Locations,
    directory: &Path,
    commit: &str,
    files: &[LfsFile],
    store: &Store,
) -> Result<Option<LfsRefusal>, String> {
    let mut placing = Vec::with_capacity(files.len());
    for file in files {
        let Some(standing) = standing(directory, file, store) else {
            return Ok(Some(LfsRefusal::CheckoutMismatch(file.path.clone())));
        };
        let (parent, name) = split_path(&file.path);
        let folder =
            beneath::open_directory(directory, parent).map_err(|error| error.to_string())?;
        placing.push((file, standing, folder, name));
    }
    if files.is_empty() {
        return Ok(None);
    }
    // Before the first file is replaced, so whatever stops this is put back
    // before Git moves the clone.
    write_record(directory, PLACING_FILE, commit).map_err(|error| error.to_string())?;
    let executable = files
        .iter()
        .filter(|file| file.executable)
        .map(|file| file.oid.as_str())
        .collect::<BTreeSet<_>>();
    for oid in files
        .iter()
        .map(|file| file.oid.as_str())
        .collect::<BTreeSet<_>>()
    {
        let (object, _) = beneath::open_regular_file(&store.path, Path::new(oid))
            .map_err(|error| format!("the stored large file {oid} is unreadable: {error}"))?;
        object
            .set_permissions(fs::Permissions::from_mode(object_mode(
                executable.contains(oid),
            )))
            .map_err(|error| error.to_string())?;
    }
    for (file, standing, folder, name) in placing {
        if standing == Standing::Placed {
            continue;
        }
        beneath::replace_with_link(
            folder.as_fd(),
            name,
            store.folder.as_fd(),
            OsStr::new(&file.oid),
        )
        .map_err(|error| {
            format!(
                "could not put {} in place: {error}",
                String::from_utf8_lossy(&file.path).escape_debug()
            )
        })?;
    }
    let paths = files
        .iter()
        .map(|file| file.path.as_slice())
        .collect::<Vec<_>>();
    // Not through `git`, so no rewrite of the checkout attributes comes
    // between placing and marking.
    with_paths(
        locations,
        directory,
        &["update-index", "-z", "--assume-unchanged", "--stdin"],
        &paths,
    )?;
    Ok(None)
}

/// Restores pointer files and clears assume-unchanged before Git moves `HEAD` or rewrites the index
/// (migrating legacy git-lfs clones first, under the maintenance lock).
/// Removes placed records first so the builder waits, and `PLACING_FILE` last so failures retry.
pub(super) fn unplace(locations: &Locations, directory: &Path) -> Result<(), String> {
    migrate(locations, directory)?;
    let Some(commit) =
        read_record(directory, PLACING_FILE).or_else(|| read_record(directory, PLACED_FILE))
    else {
        return Ok(());
    };
    write_record(directory, PLACING_FILE, &commit).map_err(|error| error.to_string())?;
    for file in [PLACED_FILE, DOWNLOADED_FILE] {
        remove_record(directory, file).map_err(|error| error.to_string())?;
    }
    let files = match lfs_files(locations, directory, &commit)? {
        Ok(listing) => listing.files,
        // A refused commit had nothing placed.
        Err(_) => Vec::new(),
    };
    let paths = files
        .iter()
        .map(|file| file.path.as_slice())
        .collect::<Vec<_>>();
    if !paths.is_empty() {
        with_paths(
            locations,
            directory,
            &["update-index", "-z", "--no-assume-unchanged", "--stdin"],
            &paths,
        )?;
        with_paths(
            locations,
            directory,
            &["checkout-index", "--force", "-z", "--stdin"],
            &paths,
        )?;
        text(run_git(
            git_command(
                locations,
                GitSetup::Hermetic,
                Some(directory),
                ["update-index", "-q", "--refresh"].map(OsStr::new),
            ),
            LOCAL_GIT_TIMEOUT,
        ))?;
    }
    remove_record(directory, PLACING_FILE).map_err(|error| error.to_string())
}

/// Migrates git-lfs clones (or older builds where `DOWNLOADED_FILE` differs from `PLACED_FILE`):
/// drops records, resets working tree to pointers via filterless hermetic Git,
/// verifies and moves `.git/lfs` objects into `store`, and removes `.git/lfs` (unneeded objects are
/// pruned on `place`).
fn migrate(locations: &Locations, directory: &Path) -> Result<(), String> {
    let git_directory = directory.join(".git");
    let legacy = git_directory.join(LEGACY_OBJECTS);
    let legacy_present = fs::symlink_metadata(&legacy).is_ok();
    let stale = read_record(directory, DOWNLOADED_FILE)
        .is_some_and(|recorded| read_record(directory, PLACED_FILE) != Some(recorded));
    if !legacy_present && !stale {
        return Ok(());
    }
    forget_placement(directory).map_err(|error| error.to_string())?;
    super::write_checkout_again(locations, directory).map_err(|error| error.to_string())?;
    let mut taken = 0usize;
    if fs::symlink_metadata(&legacy).is_ok_and(|metadata| metadata.is_dir()) {
        let store = Store::open(directory).map_err(|error| error.to_string())?;
        taken = take_legacy_objects(&git_directory, &store);
    }
    if legacy_present {
        super::remove_tree(&legacy).map_err(|error| error.to_string())?;
    }
    log(format!(
        "asset_repositories_lfs_migrated clone={} objects={taken}",
        own_text(&directory.file_name().unwrap_or_default().to_string_lossy())
    ));
    Ok(())
}

/// Take every object git-lfs kept in `.git/lfs/objects/<2>/<2>/<oid>` whose
/// bytes hash to its name into `store`; how many were taken.
fn take_legacy_objects(git_directory: &Path, store: &Store) -> usize {
    let objects = Path::new(LEGACY_OBJECTS).join("objects");
    let names = |path: &Path| {
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>()
    };
    let mut taken = 0;
    for first in names(&git_directory.join(&objects)) {
        if first.len() != 2 {
            continue;
        }
        for second in names(&git_directory.join(&objects).join(&first)) {
            if second.len() != 2 {
                continue;
            }
            let folder = objects.join(&first).join(&second);
            for oid in names(&git_directory.join(&folder)) {
                if !is_oid(&oid)
                    || !oid.starts_with(&format!("{first}{second}"))
                    || store.object(&oid).is_some()
                {
                    continue;
                }
                if take_object(git_directory, &folder, &oid, None, false, store).unwrap_or(false) {
                    taken += 1;
                }
            }
        }
    }
    taken
}

pub(super) fn find_program(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .filter(|directory| !directory.is_empty())
        .map(|directory| Path::new(directory).join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

fn attempted_recently(directory: &Path, commit: &str, now_unix_ms: u64) -> bool {
    let Ok(recorded) = fs::read_to_string(directory.join(".git").join(ATTEMPT_FILE)) else {
        return false;
    };
    let mut words = recorded.split_whitespace();
    let (Some(tried), Some(at)) = (
        words.next(),
        words.next().and_then(|at| at.parse::<u64>().ok()),
    ) else {
        return false;
    };
    let interval = u64::try_from(FETCH_INTERVAL.as_millis()).unwrap_or(u64::MAX);
    tried == commit && now_unix_ms < at.saturating_add(interval) && at <= now_unix_ms
}

fn read_record(directory: &Path, file: &str) -> Option<String> {
    fs::read_to_string(directory.join(".git").join(file))
        .ok()
        .map(|recorded| recorded.trim().to_owned())
        .filter(|recorded| !recorded.is_empty())
}

fn write_record(directory: &Path, file: &str, value: &str) -> io::Result<()> {
    seeddesk_atomic_file::write(
        directory.join(".git").join(file),
        format!("{value}\n").as_bytes(),
    )
}

fn record(directory: &Path, file: &str, value: &str) {
    if let Err(error) = write_record(directory, file, value) {
        log(format!(
            "asset_repositories_lfs_record_unwritten path={} reason={}",
            own_text(&directory.join(".git").join(file).to_string_lossy()),
            own_text(&error.to_string())
        ));
    }
}

fn remove_record(directory: &Path, file: &str) -> io::Result<()> {
    match fs::remove_file(directory.join(".git").join(file)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn clear_report(locations: &Locations, entry: &RepositoryEntry) {
    let updated = status::update(locations, |recorded| {
        if let Some(repository) = recorded.repositories.get_mut(&entry.name) {
            repository.reports.remove(LFS_REPORT);
        }
    });
    if let Err(error) = updated {
        log(format!(
            "asset_repositories_status_unwritten name={} reason={}",
            entry.name,
            own_text(&error.to_string())
        ));
    }
}

enum DownloadError {
    /// Git LFS would read from these places on this computer, which no
    /// network filter can stand between: a `file://` address or a path, from
    /// the repository's own address.
    Local(Vec<String>),
    /// What went wrong otherwise, with each connection the proxy refused.
    Failed(String),
}

/// Returns `git lfs env` endpoints that bypass the network (anything except `http://`, `https://`,
/// `ssh://`, `git+ssh://`, `ssh+git://`, or `user@host:path`),
/// since Git LFS reads `file://` and paths straight from local disks.
fn local_endpoints(environment: &str) -> Result<Vec<String>, String> {
    let endpoints = environment
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("Endpoint"))
        .filter_map(|line| line.split_once('='))
        .filter_map(|(_, value)| value.split_whitespace().next())
        .collect::<Vec<_>>();
    if endpoints.is_empty() {
        return Err("Git LFS named no server to download from.".to_owned());
    }
    Ok(endpoints
        .into_iter()
        .filter(|endpoint| !reached_over_network(endpoint))
        .map(|endpoint| credentials::redact(endpoint).into_owned())
        .collect())
}

fn reached_over_network(address: &str) -> bool {
    let lower = address.to_ascii_lowercase();
    if let Some((scheme, rest)) = lower.split_once("://") {
        return matches!(scheme, "http" | "https" | "ssh" | "git+ssh" | "ssh+git")
            && !rest.is_empty()
            && !rest.starts_with('/');
    }
    // Git's scp-like SSH form, `[user@]host:path`; anything else is a path.
    match lower.split_once(':') {
        Some((host, _)) => {
            !host.is_empty() && !host.contains('/') && !lower.starts_with(['.', '~'])
        }
        None => false,
    }
}

/// The HTTPS server address the first `Endpoint=` line of `git lfs env`'s
/// output names, with its trailing ` (auth=…` suffix removed.
fn web_address(environment: &str) -> Option<&str> {
    let value = environment
        .lines()
        .find_map(|line| line.strip_prefix("Endpoint="))?;
    let address = match value.rfind(" (auth=") {
        Some(index) => &value[..index],
        None => value,
    };
    address.starts_with("https://").then_some(address)
}

struct Download<'a> {
    locations: &'a Locations,
    entry: &'a RepositoryEntry,
    store: &'a Store,
    missing: &'a [Missing],
    /// The server the repository's `.lfsconfig` names, already checked.
    server: Option<&'a str>,
    branch: &'a str,
    git_lfs: &'a Path,
}

impl Download<'_> {
    /// Fetches missing objects in a throwaway Git dir inside a netns whose only egress is a host
    /// proxy blocking local/LAN targets
    /// (once `git lfs env` confirms network-only servers), verifies and takes objects into `store`,
    /// then deletes the throwaway.
    fn run(&self) -> Result<(), DownloadError> {
        let failed = DownloadError::Failed;
        let throwaway = holds::staging_path(self.locations, "lfs", &self.entry.name)
            .and_then(|path| {
                fs::create_dir_all(self.locations.staging())?;
                fs::DirBuilder::new().mode(0o700).create(&path)?;
                Ok(path)
            })
            .map_err(|error| {
                failed(format!("could not make a folder for the download: {error}"))
            })?;
        let result = self.in_throwaway(&throwaway);
        if let Err(error) = super::remove_tree(&throwaway) {
            log(format!(
                "asset_repositories_lfs_throwaway_unremoved name={} reason={}",
                self.entry.name,
                own_text(&error.to_string())
            ));
        }
        result
    }

    fn in_throwaway(&self, throwaway: &Path) -> Result<(), DownloadError> {
        let failed = DownloadError::Failed;
        self.prepare(throwaway).map_err(failed)?;
        let fetched = self.fetch(throwaway)?;
        // What arrived is taken whether or not the fetch succeeded: a later
        // attempt then asks only for the rest.
        let objects = Path::new("git").join("lfs").join("objects");
        let mut absent = 0usize;
        for object in self.missing {
            let folder = objects.join(&object.oid[..2]).join(&object.oid[2..4]);
            let taken = take_object(
                throwaway,
                &folder,
                &object.oid,
                Some(object.size),
                object.executable,
                self.store,
            )
            .map_err(|error| failed(format!("could not keep a downloaded large file: {error}")))?;
            if !taken {
                absent += 1;
            }
        }
        fetched?;
        if absent > 0 {
            return Err(failed(format!(
                "{absent} of the {} large files were not downloaded, or did not match their pointer files.",
                self.missing.len()
            )));
        }
        Ok(())
    }

    /// Initializes the throwaway Git dir using nothing from the repository: only the user-entered
    /// remote,
    /// checked server address, and a flat commit of SeedDesk-encoded pointers named by SHA-256.
    fn prepare(&self, throwaway: &Path) -> Result<(), String> {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(throwaway.join("tmp"))
            .map_err(|error| error.to_string())?;
        let git_directory = throwaway.join("git");
        let mut git_dir_argument = OsString::from("--git-dir=");
        git_dir_argument.push(&git_directory);
        let run = |arguments: &[&OsStr]| {
            text(run_git(
                git_command(
                    self.locations,
                    GitSetup::Hermetic,
                    None,
                    arguments.iter().copied(),
                ),
                LOCAL_GIT_TIMEOUT,
            ))
        };
        run(&[
            OsStr::new("init"),
            OsStr::new("--bare"),
            OsStr::new("--quiet"),
            OsStr::new("--template="),
            git_directory.as_os_str(),
        ])?;
        run(&[
            &git_dir_argument,
            OsStr::new("config"),
            OsStr::new("remote.origin.url"),
            OsStr::new(&self.entry.url),
        ])?;
        if let Some(server) = self.server {
            run(&[
                &git_dir_argument,
                OsStr::new("config"),
                OsStr::new("lfs.url"),
                OsStr::new(server),
            ])?;
        }
        for stream in import_streams(self.branch, self.missing) {
            let mut command = git_command(
                self.locations,
                GitSetup::Hermetic,
                None,
                [
                    git_dir_argument.as_os_str(),
                    OsStr::new("fast-import"),
                    OsStr::new("--quiet"),
                ],
            );
            crate::command_bytes_with_input(
                &mut command,
                "Asset Repositories Git command",
                &stream,
                LOCAL_GIT_TIMEOUT,
                crate::MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
            )
            .map_err(|error| format!("{error:#}"))?;
        }
        Ok(())
    }

    /// Run `git lfs env`, refuse a local server, then `git lfs fetch`. The
    /// outer error stops at once; the inner one is the fetch's, after which
    /// whatever arrived is still taken.
    fn fetch(&self, throwaway: &Path) -> Result<Result<(), DownloadError>, DownloadError> {
        let failed = DownloadError::Failed;
        // Owner-only (`0700`), as the proxy requires of its socket's folder.
        let folder = tempfile::Builder::new()
            .prefix("seeddesk-lfs-")
            .tempdir()
            .map_err(|error| {
                failed(format!(
                    "could not make a folder for the download's proxy: {error}"
                ))
            })?;
        let socket = folder.path().join("proxy.sock");
        let mut server =
            HostEgressServer::start(&socket, DomainEgressPolicy::any_public_host(), None).map_err(
                |error| failed(format!("could not start the download's proxy: {error:#}")),
            )?;
        let lfs = |server: Option<&str>, arguments: &[&str]| {
            lfs_command(
                self.locations,
                self.git_lfs,
                throwaway,
                &socket,
                server,
                arguments,
            )
        };
        // Query `git lfs env` first so `file://` addresses and disk paths—which need no network and
        // bypass the egress filter—are refused before fetching.
        let environment = lfs(None, &["env"])
            .and_then(|command| text(run_lfs(command, LOCAL_GIT_TIMEOUT)))
            .map_err(|detail| {
                server.shutdown();
                failed(detail)
            })?;
        let local = local_endpoints(&environment).map_err(|detail| {
            server.shutdown();
            failed(detail)
        })?;
        if !local.is_empty() {
            server.shutdown();
            return Err(DownloadError::Local(local));
        }
        // Setting lfs.url to the fallback HTTPS Endpoint stops git-lfs from invoking ssh on SSH
        // remotes (last -c wins).
        let Some(address) = web_address(&environment) else {
            server.shutdown();
            return Err(failed(
                "Git LFS named no https:// address to download from.".to_owned(),
            ));
        };
        let reference = format!("refs/heads/{}", self.branch);
        let result = lfs(Some(address), &["fetch", "origin", &reference])
            .and_then(|command| text(run_lfs(command, CLONE_TIMEOUT)))
            .map(|_| ());
        let refused = server
            .events()
            .into_iter()
            .filter_map(|event| match event.decision {
                EgressDecision::DenyAndAlarm { reason } => Some(reason),
                EgressDecision::Allow | EgressDecision::SilentDeny => None,
            })
            .collect::<Vec<_>>();
        server.shutdown();
        drop(folder);
        Ok(result.map_err(|detail| {
            let mut detail = detail;
            for reason in refused {
                detail.push_str("\nSeedDesk refused a connection: ");
                detail.push_str(&reason);
            }
            failed(credentials::redact(&detail).into_owned())
        }))
    }
}

/// Builds `git fast-import` streams (split to stay under the per-command input bound, each
/// continuing `refs/heads/<branch>`)
/// with a flat tree of SeedDesk-encoded pointers named by SHA-256.
fn import_streams(branch: &str, missing: &[Missing]) -> Vec<Vec<u8>> {
    let mut streams = Vec::new();
    let mut objects = missing.iter().peekable();
    while objects.peek().is_some() {
        let mut blobs = Vec::new();
        let mut tree = Vec::new();
        let mut mark = 0usize;
        while let Some(object) = objects.peek() {
            if mark > 0 && blobs.len() + tree.len() > INPUT_BATCH_BYTES - 4096 {
                break;
            }
            mark += 1;
            let pointer = canonical_pointer(&object.oid, object.size);
            blobs.extend_from_slice(
                format!("blob\nmark :{mark}\ndata {}\n{pointer}\n", pointer.len()).as_bytes(),
            );
            tree.extend_from_slice(format!("M 100644 :{mark} {}\n", object.oid).as_bytes());
            objects.next();
        }
        let mut stream = blobs;
        stream.extend_from_slice(
            format!(
                "commit refs/heads/{branch}\ncommitter SeedDesk <seeddesk@invalid> 0 +0000\ndata 0\n"
            )
            .as_bytes(),
        );
        if !streams.is_empty() {
            stream.extend_from_slice(format!("from refs/heads/{branch}^0\n").as_bytes());
        }
        stream.extend_from_slice(&tree);
        stream.push(b'\n');
        streams.push(stream);
    }
    streams
}

/// Builds sandboxed `git lfs` command in empty-root net/pid/ipc/user namespaces: read-only system,
/// `git_lfs`, and regular-file `~/.netrc`;
/// proxy socket as sole egress; throwaway (with `tmp` as `TMPDIR`) as sole writable dir; no user
/// Git config, credential helpers, kept sign-ins, or SSH.
fn lfs_command(
    locations: &Locations,
    git_lfs: &Path,
    throwaway: &Path,
    socket: &Path,
    server: Option<&str>,
    arguments: &[&str],
) -> Result<std::process::Command, String> {
    let mut command = seeddesk_core::sandbox::namespace_command(seeddesk_tool_sandbox::BUBBLEWRAP);
    command.args([
        "--die-with-parent",
        "--new-session",
        "--unshare-user-try",
        "--unshare-net",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
    ]);
    sandbox_root::bind_installed_system(&mut command)?;
    command.args([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--dir",
        "/tmp",
        "--dir",
        HOME_INSIDE,
    ]);
    let netrc = locations.home().join(".netrc");
    if fs::metadata(&netrc).is_ok_and(|metadata| metadata.is_file()) {
        command
            .arg("--ro-bind")
            .arg(&netrc)
            .arg(format!("{HOME_INSIDE}/.netrc"));
    }
    command.arg("--ro-bind").arg(git_lfs).arg(GIT_LFS_INSIDE);
    let image_slot = SlotRange::BOUND_FILES.slot(0).map_err(|error| {
        format!("allocate a descriptor slot for the download bridge: {error:#}")
    })?;
    command
        .arg("--ro-bind")
        .arg(socket)
        .arg(EGRESS_SOCKET_INSIDE)
        .arg("--ro-bind-fd")
        .arg(ChildValue::number(image_slot).render())
        .arg(MUTATOR_BIN_INSIDE);
    command.arg("--bind").arg(throwaway).arg(throwaway);
    command.args(["--remount-ro", "/", "--chdir", HOME_INSIDE, "--"]);

    // Bubblewrap's own process keeps the environment it was started with, and
    // the sandbox can read it in `/proc/1/environ`, so `--clearenv` would not
    // hide it; the runner passes removals on, but not `env_clear`.
    for (name, _) in std::env::vars_os() {
        command.env_remove(name);
    }
    quiet_git_environment(&mut command, locations);
    command.envs(remote::git_environment_with_helpers(
        locations,
        None, // no SeedDesk helper: a kept sign-in never reaches git-lfs
        None,
        remote::ExternalCredentialHelpers::Suppress, // the person's helpers, generic and URL-scoped, emptied
    ));
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", HOME_INSIDE)
        .env("TMPDIR", throwaway.join("tmp"))
        .env("PATH", "/run/seeddesk-git-lfs:/usr/local/bin:/usr/bin:/bin");

    let program = lfs_program(throwaway, server, arguments);
    add_bridge(&mut command, &program);
    Ok(command)
}

/// The Git command the bridge runs inside the download sandbox.
fn lfs_program(throwaway: &Path, server: Option<&str>, arguments: &[&str]) -> Vec<OsString> {
    let mut git_dir_argument = OsString::from("--git-dir=");
    git_dir_argument.push(throwaway.join("git"));
    let mut program = vec![OsString::from("git"), git_dir_argument];
    // No hook of the person's, objects kept in the throwaway's Git directory,
    // the one place git-lfs can write them, and no fetch filter of the
    // person's that could leave out objects SeedDesk named.
    for setting in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "lfs.storage=lfs",
        "lfs.fetchinclude=",
        "lfs.fetchexclude=",
    ] {
        program.push(OsString::from("-c"));
        program.push(OsString::from(setting));
    }
    if let Some(server) = server {
        program.push(OsString::from("-c"));
        program.push(OsString::from(format!("lfs.url={server}")));
    }
    program.push(OsString::from("lfs"));
    program.extend(arguments.iter().map(OsString::from));
    program
}

#[cfg(not(test))]
fn add_bridge(command: &mut std::process::Command, program: &[OsString]) {
    command
        .arg(MUTATOR_BIN_INSIDE)
        .arg(crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT)
        .arg(EGRESS_SOCKET_INSIDE)
        .arg("--")
        .args(program);
}

/// The test executable is never the real bridge, so under test the bound
/// image runs the role test that is ([`tests::lfs_bridge_test_role`]).
#[cfg(test)]
fn add_bridge(command: &mut std::process::Command, program: &[OsString]) {
    let role = std::any::type_name_of_val(&tests::lfs_bridge_test_role);
    let role = role.split_once("::").map_or(role, |(_, path)| path);
    let mut arguments = vec![EGRESS_SOCKET_INSIDE.to_owned(), "--".to_owned()];
    arguments.extend(
        program
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned()),
    );
    // Libtest writes its banner to standard output, which the download reads;
    // the role puts the real one back before the bridge starts.
    command
        .arg("/bin/sh")
        .arg("-c")
        .arg(format!(
            "exec 3>&1 >/dev/null; exec \"$0\" --exact {role} --nocapture --test-threads=1"
        ))
        .arg(MUTATOR_BIN_INSIDE)
        .env(
            tests::TEST_BRIDGE_ARGUMENTS_ENV,
            serde_json::to_string(&arguments).expect("bridge arguments are text"),
        );
}

/// Run a Git LFS sandbox command with the running Mutator image handed over
/// at its bound-file slot and a `/proc` of its own namespace.
fn run_lfs(
    mut command: std::process::Command,
    timeout: Duration,
) -> io::Result<BoundedCommandOutput> {
    let image = crate::gate::pinned_client_descriptors()
        .map_err(|error| io::Error::other(format!("{error:#}")))?[0];
    let slot = SlotRange::BOUND_FILES
        .slot(0)
        .map_err(|error| io::Error::other(format!("{error:#}")))?;
    // SAFETY: `pinned_client_descriptors` keeps the opened file in a
    // process-wide `OnceLock`, so the descriptor stays open for the lifetime
    // of this process.
    let image = unsafe { BorrowedFd::borrow_raw(image) };
    // The runner drops pre_exec hooks when rebuilding commands, so it binds the image slot and
    // gives bubblewrap a namespace /proc directly.
    bounded_command_output_with_own_proc(
        &mut command,
        "Asset Repositories Git LFS command",
        timeout,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
        AuxiliaryDescriptors::opened(&[(image, slot)]),
    )
    .map_err(|error| io::Error::other(format!("{error:#}")))
}

#[cfg(test)]
pub(super) fn mark_downloaded(directory: &Path, commit: &str) {
    record(directory, PLACED_FILE, commit);
    record(directory, DOWNLOADED_FILE, commit);
}

#[cfg(test)]
pub(super) fn settle_without_git_lfs(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    commit: &str,
    now_unix_ms: u64,
) {
    settle_finding(locations, entry, directory, commit, now_unix_ms, &|_| None);
}

#[cfg(test)]
pub(super) fn commit_uses_lfs(
    locations: &Locations,
    directory: &Path,
    commit: &str,
) -> Result<bool, String> {
    uses_lfs(locations, directory, commit)
}

#[cfg(test)]
mod tests {
    use super::super::{
        builder::clone_state,
        configuration, keep_clones,
        tests::{
            add, approve_from_clone, commit_trunk, empty_remote, fixture, logged, outside_text,
            setup_git, state_of, Fixture, START,
        },
        CHECKOUT_ATTRIBUTES_MARKER,
    };
    use super::*;

    const ATTRIBUTES: &str = "*.bin filter=lfs diff=lfs merge=lfs -text\n";

    fn oid_of(content: &[u8]) -> String {
        Sha256::digest(content)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn pointer_of(content: &[u8]) -> String {
        canonical_pointer(&oid_of(content), content.len() as u64)
    }

    fn entry_of(
        fixture: &Fixture,
        name: &seeddesk_asset_repositories::RepositoryName,
    ) -> RepositoryEntry {
        configuration::read(&fixture.locations)
            .unwrap()
            .repository(name)
            .cloned()
            .unwrap()
    }

    /// An external repository whose trunk's one commit holds `files`,
    /// cloned: its remote, configuration entry, clone and commit.
    fn cloned(
        fixture: &Fixture,
        files: &[(&str, &str)],
    ) -> (PathBuf, RepositoryEntry, PathBuf, String) {
        let (remote, url) = empty_remote(fixture, "apps");
        let commit = commit_trunk(&remote, files);
        let name = add(fixture, &url, None);
        keep_clones(&fixture.locations, None, START);
        let entry = entry_of(fixture, &name);
        let clone = fixture.locations.clone_directory(&name);
        (remote, entry, clone, commit)
    }

    fn report(
        fixture: &Fixture,
        entry: &RepositoryEntry,
    ) -> seeddesk_asset_repositories::status::Report {
        state_of(fixture, &entry.name).unwrap().reports[LFS_REPORT].clone()
    }

    fn no_lfs_report(fixture: &Fixture, entry: &RepositoryEntry) -> bool {
        !state_of(fixture, &entry.name)
            .unwrap()
            .reports
            .contains_key(LFS_REPORT)
    }

    #[track_caller]
    fn assert_nothing_recorded(clone: &Path, commit: &str) {
        assert!(!downloaded(clone, commit), "the builder keeps waiting");
        for file in [PLACED_FILE, DOWNLOADED_FILE, ATTEMPT_FILE, PLACING_FILE] {
            assert!(!clone.join(".git").join(file).exists(), "{file}");
        }
    }

    fn shell_word(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    pub(super) const TEST_BRIDGE_ARGUMENTS_ENV: &str = "SEEDDESK_TEST_LFS_BRIDGE_ARGS";

    /// The egress bridge, run by the test executable bound inside a Git LFS
    /// download's sandbox. Run as an ordinary test, it checks that the bridge
    /// refuses to start without arguments.
    #[test]
    pub(super) fn lfs_bridge_test_role() {
        if let Some(raw) = std::env::var_os(TEST_BRIDGE_ARGUMENTS_ENV) {
            let arguments: Vec<String> = serde_json::from_str(&raw.to_string_lossy()).unwrap();
            std::env::remove_var(TEST_BRIDGE_ARGUMENTS_ENV);
            // SAFETY: the invoking `/bin/sh` duplicated the download's standard
            // output onto descriptor 3 before sending libtest's to /dev/null.
            unsafe {
                libc::dup2(3, 1);
                libc::close(3);
            }
            std::process::exit(crate::egress_proxy::run_bridge_cli(&arguments));
        }
        assert_ne!(
            crate::egress_proxy::run_bridge_cli(&[]),
            0,
            "the egress bridge must refuse to start without arguments"
        );
    }

    /// A git-lfs stand-in whose `env` prints `environment` and whose `fetch`
    /// runs `fetch` in the throwaway's Git directory (`$GIT_DIR`).
    fn stubs_naming(fixture: &Fixture, environment: &str, fetch: &str) -> PathBuf {
        let bin = fixture._directory.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let git_lfs = bin.join("git-lfs");
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\nenv)\nprintf '%s\\n' {}\n;;\nfetch)\n{fetch}\n;;\n*) exit 1 ;;\nesac\n",
            shell_word(environment),
        );
        seeddesk_test_seal::descriptors::write_executable(&git_lfs, script.as_bytes()).unwrap();
        git_lfs
    }

    fn stubs(fixture: &Fixture, fetch: &str) -> PathBuf {
        stubs_naming(
            fixture,
            "Endpoint=https://lfs.example.org/info/lfs (auth=none)",
            fetch,
        )
    }

    fn settle_stubbed(
        fixture: &Fixture,
        entry: &RepositoryEntry,
        clone: &Path,
        commit: &str,
        now_unix_ms: u64,
        git_lfs: &Path,
    ) {
        let git_lfs = git_lfs.to_path_buf();
        settle_finding(
            &fixture.locations,
            entry,
            clone,
            commit,
            now_unix_ms,
            &move |_| Some(git_lfs.clone()),
        );
    }

    fn deliver_as(oid: &str, content: &[u8]) -> String {
        let text = std::str::from_utf8(content).expect("test LFS content is text");
        format!(
            "d=\"$GIT_DIR/lfs/objects/{}/{}\"\nmkdir -p \"$d\"\nprintf '%s' {} > \"$d/{oid}\"\n", // atomic-write: exempt SeedDesk reads it only after the stand-in has exited
            &oid[..2],
            &oid[2..4],
            shell_word(text),
        )
    }

    fn deliver(content: &[u8]) -> String {
        deliver_as(&oid_of(content), content)
    }

    fn store_entries(clone: &Path) -> Vec<String> {
        let mut entries = fs::read_dir(clone.join(".git").join(STORE).join("objects"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        entries.sort();
        entries
    }

    fn staging_entries(fixture: &Fixture) -> Vec<String> {
        fs::read_dir(fixture.locations.staging())
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn listed(fixture: &Fixture, clone: &Path, commit: &str) -> Result<Vec<String>, LfsRefusal> {
        lfs_files(&fixture.locations, clone, commit)
            .unwrap()
            .map(|listing| {
                listing
                    .files
                    .iter()
                    .map(|file| String::from_utf8(file.path.clone()).unwrap())
                    .collect()
            })
    }

    #[test]
    fn the_listing_holds_exactly_the_files_git_attributes_hand_to_git_lfs() {
        let fixture = fixture();
        let pointer = pointer_of(b"picture");
        let (_, _, clone, commit) = cloned(
            &fixture,
            &[
                (
                    ".gitattributes",
                    "*.png filter=lfs diff=lfs merge=lfs -text\n",
                ),
                ("sub/.gitattributes", "*.png -filter\n"),
                ("a.png", &pointer),
                ("b.png", &pointer),
                ("sub/c.png", &pointer),
                ("notes.txt", &pointer),
                ("d.png", "not a pointer\n"),
            ],
        );
        assert_eq!(
            listed(&fixture, &clone, &commit),
            Ok(vec!["a.png".to_owned(), "b.png".to_owned()])
        );
    }

    #[test]
    fn a_pointer_in_a_form_git_lfs_never_writes_is_refused_before_any_download() {
        let oid = oid_of(b"picture");
        for (form, body) in [
            ("leading white space", format!(" version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 7\n")),
            ("carriage returns", format!("version https://git-lfs.github.com/spec/v1\r\noid sha256:{oid}\r\nsize 7\r\n")),
            ("an ext- line", format!("ext-0-foo sha256:{oid}\nversion https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 7\n")),
            ("an extra key", format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 7\nx-extra 1\n")),
        ] {
            let fixture = fixture();
            let (_, entry, clone, commit) =
                cloned(&fixture, &[(".gitattributes", ATTRIBUTES), ("a.bin", &body)]);
            settle_finding(
                &fixture.locations,
                &entry,
                &clone,
                &commit,
                START + 1,
                &|_| None,
            );
            let report = report(&fixture, &entry);
            assert!(report.failed, "{form}");
            assert!(
                report.message.contains("in a form Git LFS never writes"),
                "{form}: {}",
                report.message
            );
            assert_eq!(report.detail.as_deref(), Some("Path: a.bin"), "{form}");
            assert_nothing_recorded(&clone, &commit);
            assert!(
                logged("asset_repositories_lfs_refused", &commit)
                    .iter()
                    .any(|line| line.contains("rule=pointer_unreadable")),
                "{form}"
            );
        }
    }

    #[test]
    fn program_source_kept_in_git_lfs_is_refused() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (
                    ".gitattributes",
                    "*.rs filter=lfs diff=lfs merge=lfs -text\n",
                ),
                ("src/main.rs", &pointer_of(b"fn main() {}\n")),
            ],
        );
        assert_eq!(
            listed(&fixture, &clone, &commit),
            Err(LfsRefusal::ProgramSourceInLfs(b"src/main.rs".to_vec()))
        );
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 1,
            &|_| None,
        );
        let report = report(&fixture, &entry);
        assert!(
            report.message.contains("keeps program source in Git LFS"),
            "{}",
            report.message
        );
        assert_eq!(report.detail.as_deref(), Some("Path: src/main.rs"));
        assert_nothing_recorded(&clone, &commit);
    }

    fn git_bytes(git_dir: &Path, arguments: &[&str], input: &[u8]) -> String {
        use std::io::Write as _;
        let mut child = std::process::Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("--git-dir")
            .arg(git_dir)
            .args(arguments)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn tree_entry(mode: &str, name: &str, object: &str) -> Vec<u8> {
        let mut entry = format!("{mode} {name}\0").into_bytes();
        entry.extend(
            (0..object.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&object[index..index + 2], 16).unwrap()),
        );
        entry
    }

    fn raw_commit(git_dir: &Path, entries: &[Vec<u8>]) -> String {
        let tree = git_bytes(
            git_dir,
            &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
            &entries.concat(),
        );
        setup_git(git_dir, &["commit-tree", &tree, "-m", "raw"], None)
    }

    const CONTENT: &[u8] = b"the large file's content\n";

    fn stocked(clone: &Path) {
        let store = Store::open(clone).unwrap();
        seeddesk_atomic_file::write(store.path.join(oid_of(CONTENT)), CONTENT).unwrap();
    }

    #[test]
    fn a_tree_git_checks_out_unlike_its_listing_gets_no_large_files() {
        // Test cases `(name, tree_entries, lfs_path, expects_mismatch)`: when a symlink and then a
        // directory share a name,
        // Git checks out the directory, so placing the LFS file there writes nothing through the
        // symlink.
        type Entries = fn(&Path) -> Vec<Vec<u8>>;
        let cases: [(&str, Entries, &str, bool); 4] = [
            (
                "a folder, then a link of its name",
                |git_dir| {
                    let inner = git_bytes(
                        git_dir,
                        &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
                        &tree_entry("100644", "commondir", &blob(git_dir, &pointer_of(CONTENT))),
                    );
                    vec![
                        tree_entry("40000", "d", &inner),
                        tree_entry("120000", "d", &blob(git_dir, ".git")),
                    ]
                },
                "d/commondir",
                true,
            ),
            (
                "a link, then a folder of its name",
                |git_dir| {
                    let inner = git_bytes(
                        git_dir,
                        &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
                        &tree_entry("100644", "commondir", &blob(git_dir, &pointer_of(CONTENT))),
                    );
                    vec![
                        tree_entry("120000", "d", &blob(git_dir, ".git")),
                        tree_entry("40000", "d", &inner),
                    ]
                },
                "d/commondir",
                false,
            ),
            (
                "a pointer, then a link of its name",
                |git_dir| {
                    vec![
                        tree_entry("100644", "x", &blob(git_dir, &pointer_of(CONTENT))),
                        tree_entry("120000", "x", &blob(git_dir, ".git/config")),
                    ]
                },
                "x",
                true,
            ),
            (
                "a name holding a slash beside a link",
                |git_dir| {
                    vec![
                        tree_entry(
                            "100644",
                            "d/commondir",
                            &blob(git_dir, &pointer_of(CONTENT)),
                        ),
                        tree_entry("120000", "d", &blob(git_dir, ".git")),
                    ]
                },
                "d/commondir",
                true,
            ),
        ];
        for (case, entries, path, mismatch) in cases {
            let fixture = fixture();
            let (remote, url) = empty_remote(&fixture, "apps");
            let mut tree = vec![tree_entry(
                "100644",
                ".gitattributes",
                &blob(&remote, "* filter=lfs\n"),
            )];
            tree.extend(entries(&remote));
            let commit = raw_commit(&remote, &tree);
            setup_git(&remote, &["update-ref", "refs/heads/trunk", &commit], None);
            let name = add(&fixture, &url, None);
            keep_clones(&fixture.locations, None, START);
            let entry = entry_of(&fixture, &name);
            let clone = fixture.locations.clone_directory(&name);
            assert!(clone.join(".git").is_dir(), "{case}: the clone exists");
            stocked(&clone);
            let config = fs::read(clone.join(".git/config")).unwrap();
            settle_finding(
                &fixture.locations,
                &entry,
                &clone,
                &commit,
                START + 1,
                &|_| None,
            );
            if mismatch {
                let report = report(&fixture, &entry);
                assert!(
                    report.message.contains("not where the commit lists it"),
                    "{case}: {}",
                    report.message
                );
                assert_eq!(report.detail, Some(format!("Path: {path}")), "{case}");
                assert_nothing_recorded(&clone, &commit);
            } else {
                assert!(
                    downloaded(&clone, &commit),
                    "{case}: {:?}",
                    state_of(&fixture, &entry.name)
                );
                let placed = clone.join(path);
                assert!(
                    fs::symlink_metadata(placed.parent().unwrap())
                        .unwrap()
                        .is_dir(),
                    "{case}"
                );
                assert_eq!(fs::read(&placed).unwrap(), CONTENT, "{case}");
            }
            assert_eq!(
                fs::read(clone.join(".git/config")).unwrap(),
                config,
                "{case}"
            );
            assert!(!clone.join(".git/commondir").exists(), "{case}");
        }
    }

    fn blob(git_dir: &Path, content: &str) -> String {
        setup_git(git_dir, &["hash-object", "-w", "--stdin"], Some(content))
    }

    #[test]
    fn a_git_lfs_file_below_a_git_folder_is_refused() {
        let fixture = fixture();
        let (_, entry, clone, _) = cloned(&fixture, &[("file", "one\n")]);
        // Git checks out no such commit, so it is written into the clone.
        let git_dir = clone.join(".git");
        let inner = git_bytes(
            &git_dir,
            &["hash-object", "-t", "tree", "--literally", "-w", "--stdin"],
            &tree_entry("100644", "commondir", &blob(&git_dir, &pointer_of(CONTENT))),
        );
        let commit = raw_commit(
            &git_dir,
            &[
                tree_entry(
                    "100644",
                    ".gitattributes",
                    &blob(&git_dir, "* filter=lfs\n"),
                ),
                tree_entry("40000", ".GIT", &inner),
            ],
        );
        stocked(&clone);
        let config = fs::read(git_dir.join("config")).unwrap();
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 1,
            &|_| None,
        );
        let report = report(&fixture, &entry);
        assert_eq!(report.detail.as_deref(), Some("Path: .GIT/commondir"));
        assert_nothing_recorded(&clone, &commit);
        assert_eq!(fs::read(git_dir.join("config")).unwrap(), config);
        assert!(!git_dir.join("commondir").exists());
    }

    #[test]
    fn checked_objects_arrive_in_the_store_and_stand_in_the_working_tree() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("a.bin", &pointer_of(CONTENT)),
                ("sub/again.bin", &pointer_of(CONTENT)),
                ("file", "one\n"),
            ],
        );
        let escape = clone.join("escape");
        let stubs = stubs(
            &fixture,
            &format!(
                "{}mkdir -p \"$GIT_DIR/hooks\" && cp /bin/sh \"$GIT_DIR/hooks/extra\"\n( echo x > '{}' ) 2>/dev/null\nexit 0", // atomic-write: exempt a probe of whether the clone is writable
                deliver(CONTENT),
                escape.display()
            ),
        );
        settle_stubbed(&fixture, &entry, &clone, &commit, START + 1, &stubs);
        assert!(
            no_lfs_report(&fixture, &entry),
            "{:?}",
            state_of(&fixture, &entry.name)
        );
        assert!(downloaded(&clone, &commit));
        assert!(!clone.join(".git").join(ATTEMPT_FILE).exists());
        assert!(!clone.join(".git").join(PLACING_FILE).exists());
        let oid = oid_of(CONTENT);
        assert_eq!(store_entries(&clone), std::slice::from_ref(&oid));
        let object =
            fs::symlink_metadata(clone.join(".git").join(STORE).join("objects").join(&oid))
                .unwrap();
        assert_eq!(object.permissions().mode() & 0o7777, 0o444);
        for placed in ["a.bin", "sub/again.bin"] {
            let file = fs::symlink_metadata(clone.join(placed)).unwrap();
            assert_eq!(file.ino(), object.ino(), "{placed} is the store's object");
            assert_eq!(fs::read(clone.join(placed)).unwrap(), CONTENT);
        }
        let flags = text(run_git(
            git_command(
                &fixture.locations,
                GitSetup::Hermetic,
                Some(&clone),
                ["ls-files", "-v"].map(OsStr::new),
            ),
            LOCAL_GIT_TIMEOUT,
        ))
        .unwrap();
        for line in ["h a.bin", "h sub/again.bin", "H file", "H .gitattributes"] {
            assert!(
                flags.lines().any(|listed| listed == line),
                "{line} in {flags}"
            );
        }
        assert_eq!(
            clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
            Ok(Some((commit.clone(), true)))
        );
        assert!(!escape.exists(), "git-lfs writes nothing in the clone");
        assert_eq!(fs::read_to_string(clone.join("file")).unwrap(), "one\n");
        assert!(
            staging_entries(&fixture).is_empty(),
            "the throwaway is gone with everything in it"
        );
        // The pass after needs nothing at all.
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 2,
            &|_| panic!("nothing is looked for"),
        );
        assert!(downloaded(&clone, &commit));
    }

    #[test]
    fn an_object_that_fails_its_check_is_not_kept() {
        let oid = oid_of(CONTENT);
        type Fetch = fn(&Path, &str) -> String;
        let cases: [(&str, Fetch); 4] = [
            ("a wrong hash", |_, oid| {
                deliver_as(oid, &b"other bytes of the same size!\n"[..CONTENT.len()])
            }),
            ("a wrong size", |_, oid| {
                let mut longer = CONTENT.to_vec();
                longer.push(b'!');
                deliver_as(oid, &longer)
            }),
            ("a folder that is a link into the clone", |clone, oid| {
                // The object stands where the link leads.
                let target = clone.join(".git").join("planted").join(&oid[2..4]);
                fs::create_dir_all(&target).unwrap();
                seeddesk_atomic_file::write(target.join(oid), CONTENT).unwrap();
                format!(
                    "mkdir -p \"$GIT_DIR/lfs/objects\"\nln -s '{}' \"$GIT_DIR/lfs/objects/{}\"\n",
                    clone.join(".git").join("planted").display(),
                    &oid[..2]
                )
            }),
            ("an object with two links", |_, oid| {
                format!(
                    "{}ln \"$d/{oid}\" \"$GIT_DIR/second\"\n",
                    deliver_as(oid, CONTENT)
                )
            }),
        ];
        for (case, fetch) in cases {
            let fixture = fixture();
            let (_, entry, clone, commit) = cloned(
                &fixture,
                &[
                    (".gitattributes", ATTRIBUTES),
                    ("a.bin", &pointer_of(CONTENT)),
                ],
            );
            let stubs = stubs(&fixture, &fetch(&clone, &oid));
            settle_stubbed(&fixture, &entry, &clone, &commit, START + 1, &stubs);
            let report = report(&fixture, &entry);
            assert!(
                report.message.contains("could not download"),
                "{case}: {}",
                report.message
            );
            assert!(
                report
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with("1 of the 1 large files")),
                "{case}: {:?}",
                report.detail
            );
            assert!(store_entries(&clone).is_empty(), "{case}");
            assert!(!downloaded(&clone, &commit), "{case}");
            assert_eq!(
                fs::read_to_string(clone.join("a.bin")).unwrap(),
                pointer_of(CONTENT),
                "{case}"
            );
            assert!(staging_entries(&fixture).is_empty(), "{case}");
        }
    }

    #[test]
    fn the_lfs_step_writes_only_the_throwaway() {
        let fixture = fixture();
        let root = fixture._directory.path();
        let clone = root.join("clone");
        fs::create_dir_all(clone.join(".git")).unwrap();
        let throwaway = root.join("throwaway");
        fs::create_dir_all(throwaway.join("tmp")).unwrap();
        let outside = root.join("outside");
        let home = fixture.locations.home();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        seeddesk_atomic_file::write(
            home.join(".netrc"),
            "machine lfs.example.org login u password t\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(home.join(".gitconfig"), "[user]\n\tname = Host\n").unwrap();
        seeddesk_atomic_file::write(home.join(".ssh/key"), "private-key\n").unwrap();
        let proxy_socket = root.join("proxy.sock");
        let outside_socket = root.join("outside.sock");
        let _proxy_listener = std::os::unix::net::UnixListener::bind(&proxy_socket).unwrap();
        let _outside_listener = std::os::unix::net::UnixListener::bind(&outside_socket).unwrap();
        setup_git(&throwaway.join("git"), &["init", "--bare", "--quiet"], None);
        let attempt = |path: &Path| format!("( echo x > '{}' ) 2>/dev/null\n", path.display()); // atomic-write: exempt a probe of whether the place is writable
        let git_lfs = root.join("git-lfs");
        let script = format!(
            "#!/bin/sh\n\
             ( echo x > \"$GIT_DIR/ok\" ) 2>/dev/null\n\
             ( echo x > \"$TMPDIR/ok\" ) 2>/dev/null\n\
             {}{}{}{}\
             ( echo x > \"$HOME/escape\" ) 2>/dev/null\n\
             {{\n\
             if [ -e {} ]; then echo outside_sock=present; else echo outside_sock=absent; fi\n\
             if [ -e {} ]; then echo host_proxy=present; else echo host_proxy=absent; fi\n\
             if [ -S {} ]; then echo inside_proxy=socket; else echo inside_proxy=missing; fi\n\
             printf 'home_entries=%s\\n' \"$(ls -A \"$HOME\" | tr '\\n' ',')\"\n\
             read -r pid rest < /proc/self/stat\n\
             if [ \"$pid\" = \"$$\" ]; then echo own_proc=yes; else echo \"own_proc=no($pid!=$$)\"; fi\n\
             }} > \"$GIT_DIR/checks\"\n\
             exit 0\n", // atomic-write: exempt probes of sandbox isolation read only after the command exits
            attempt(&outside),
            attempt(&clone.join("file")),
            attempt(&clone.join(".git").join("file")),
            attempt(&home.join("escape")),
            shell_word(&outside_socket.to_string_lossy()),
            shell_word(&proxy_socket.to_string_lossy()),
            shell_word(EGRESS_SOCKET_INSIDE),
        );
        seeddesk_test_seal::descriptors::write_executable(&git_lfs, script.as_bytes()).unwrap();
        let command = lfs_command(
            &fixture.locations,
            &git_lfs,
            &throwaway,
            &proxy_socket,
            None,
            &["fetch"],
        )
        .unwrap();
        let output = run_lfs(command, LOCAL_GIT_TIMEOUT).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            throwaway.join("git/ok").exists(),
            "the throwaway's Git directory is writable"
        );
        assert!(
            throwaway.join("tmp/ok").exists(),
            "its temporary folder is writable"
        );
        assert!(
            !outside.exists(),
            "nothing outside the throwaway is written"
        );
        assert!(!clone.join("file").exists(), "the clone is not written");
        assert!(
            !clone.join(".git/file").exists(),
            "the clone's Git directory is not written"
        );
        assert!(
            !home.join("escape").exists(),
            "the home folder is not written"
        );
        let checks = fs::read_to_string(throwaway.join("git/checks")).unwrap();
        for expected in [
            "outside_sock=absent",
            "host_proxy=absent",
            "inside_proxy=socket",
            "home_entries=.netrc,",
            "own_proc=yes",
        ] {
            assert!(
                checks.lines().any(|line| line == expected),
                "expected {expected} in:\n{checks}"
            );
        }
    }

    fn command_arguments(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    fn command_variable(command: &std::process::Command, name: &str) -> Option<String> {
        command
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn the_lfs_command_shows_only_the_installed_system_and_the_throwaway() {
        let fixture = fixture();
        fs::create_dir_all(fixture.locations.home()).unwrap();
        let netrc = fixture.locations.home().join(".netrc");
        seeddesk_atomic_file::write(&netrc, "machine lfs.example.org login u password t\n")
            .unwrap();
        let git_lfs = Path::new("/opt/bin/git-lfs");
        let proxy_socket = Path::new("/run/proxy.sock");
        let throwaway = fixture
            ._directory
            .path()
            .join("staging/lfs-apps-0123456789abcdef");
        let command = lfs_command(
            &fixture.locations,
            git_lfs,
            &throwaway,
            proxy_socket,
            Some("https://lfs.example.org/info/lfs"),
            &["fetch", "origin", "refs/heads/trunk"],
        )
        .unwrap();
        let arguments = command_arguments(&command);
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .expect("bubblewrap command separator");
        let bwrap_args = &arguments[..separator];
        assert!(!bwrap_args.iter().any(|argument| argument == "--dev-bind"));

        let mut ro_binds = Vec::new();
        let mut rw_binds = Vec::new();
        let mut last_bind_pos = None;
        let mut remount_pos = None;
        let mut index = 0;
        while index < bwrap_args.len() {
            match bwrap_args[index].as_str() {
                "--ro-bind" => {
                    ro_binds.push((bwrap_args[index + 1].clone(), bwrap_args[index + 2].clone()));
                    last_bind_pos = Some(index);
                    index += 3;
                }
                "--bind" => {
                    rw_binds.push((bwrap_args[index + 1].clone(), bwrap_args[index + 2].clone()));
                    last_bind_pos = Some(index);
                    index += 3;
                }
                "--ro-bind-fd" => {
                    last_bind_pos = Some(index);
                    index += 3;
                }
                "--remount-ro" if bwrap_args.get(index + 1).map(String::as_str) == Some("/") => {
                    remount_pos = Some(index);
                    index += 2;
                }
                "--symlink" => index += 3,
                "--proc" | "--dev" | "--dir" | "--chdir" => index += 2,
                _ => index += 1,
            }
        }
        let netrc_text = netrc.to_string_lossy().into_owned();
        let git_lfs_text = git_lfs.to_string_lossy().into_owned();
        let proxy_text = proxy_socket.to_string_lossy().into_owned();
        let allowed_ro_sources: BTreeSet<&str> = std::iter::once("/usr")
            .chain(sandbox_root::SYSTEM_RO_ALIASES)
            .chain(sandbox_root::SYSTEM_ETC_RO_PATHS)
            .chain([
                netrc_text.as_str(),
                git_lfs_text.as_str(),
                proxy_text.as_str(),
            ])
            .collect();
        for (source, _) in &ro_binds {
            assert!(
                allowed_ro_sources.contains(source.as_str()),
                "unexpected --ro-bind source {source:?} in {ro_binds:?}"
            );
        }
        assert!(ro_binds.contains(&(netrc_text, format!("{HOME_INSIDE}/.netrc"))));
        assert!(ro_binds.contains(&(git_lfs_text, GIT_LFS_INSIDE.to_owned())));
        assert!(ro_binds.contains(&(proxy_text, EGRESS_SOCKET_INSIDE.to_owned())));

        let throwaway_text = throwaway.to_string_lossy().into_owned();
        assert_eq!(rw_binds, [(throwaway_text.clone(), throwaway_text.clone())]);

        for flag in [
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--new-session",
        ] {
            assert!(
                bwrap_args.iter().any(|argument| argument == flag),
                "missing {flag} in {bwrap_args:?}"
            );
        }
        assert!(bwrap_args
            .windows(2)
            .any(|pair| pair == ["--proc", "/proc"]));
        let remount_pos = remount_pos.expect("--remount-ro /");
        let last_bind_pos = last_bind_pos.expect("at least one bind");
        assert!(
            remount_pos > last_bind_pos && remount_pos < separator,
            "remount at {remount_pos}, last bind at {last_bind_pos}, separator at {separator}"
        );

        let allowed_env: BTreeSet<&OsStr> = [
            "GIT_TERMINAL_PROMPT",
            "GIT_ASKPASS",
            "SSH_ASKPASS_REQUIRE",
            "GIT_CEILING_DIRECTORIES",
            "LC_ALL",
            "GIT_ALLOW_PROTOCOL",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_CONFIG_KEY_1",
            "GIT_CONFIG_VALUE_1",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_GLOBAL",
            "GIT_ATTR_NOSYSTEM",
            "HOME",
            "TMPDIR",
            "PATH",
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        let command_envs: BTreeMap<&OsStr, Option<&OsStr>> = command.get_envs().collect();
        for (name, _) in std::env::vars_os() {
            let allowed = allowed_env.contains(name.as_os_str());
            let removed = matches!(command_envs.get(name.as_os_str()), Some(None));
            assert!(
                allowed || removed,
                "inherited variable {name:?} is neither allowed nor removed"
            );
        }
        assert_eq!(command_variable(&command, "GIT_SSH_COMMAND"), None);
        assert_eq!(command_variable(&command, "SSH_AUTH_SOCK"), None);
        assert_eq!(
            command_variable(&command, "HOME").as_deref(),
            Some(HOME_INSIDE)
        );
        assert_eq!(
            command_variable(&command, "TMPDIR").map(PathBuf::from),
            Some(throwaway.join("tmp"))
        );

        let program: Vec<String> = lfs_program(
            &throwaway,
            Some("https://lfs.example.org/info/lfs"),
            &["fetch", "origin", "refs/heads/trunk"],
        )
        .into_iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
        assert!(program.contains(&format!("--git-dir={throwaway_text}/git")));
        for setting in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "lfs.storage=lfs",
            "lfs.fetchinclude=",
            "lfs.fetchexclude=",
            "lfs.url=https://lfs.example.org/info/lfs",
        ] {
            assert!(
                program.windows(2).any(|pair| pair == ["-c", setting]),
                "{setting} in {program:?}"
            );
        }
        assert!(
            !program
                .iter()
                .any(|argument| argument.contains("filter.lfs")),
            "{program:?}"
        );
        assert!(program.ends_with(&[
            "lfs".to_owned(),
            "fetch".to_owned(),
            "origin".to_owned(),
            "refs/heads/trunk".to_owned(),
        ]));
    }

    #[test]
    fn the_lfs_command_gets_no_credential_helper_and_no_kept_sign_in() {
        let fixture = fixture();
        add(
            &fixture,
            "https://me:secret-token@example.invalid/apps.git",
            None,
        );
        assert!(!credentials::read(&fixture.locations)
            .unwrap()
            .repositories
            .is_empty());
        let command = lfs_command(
            &fixture.locations,
            Path::new("/usr/bin/git-lfs"),
            &fixture._directory.path().join("throwaway"),
            Path::new("/run/proxy.sock"),
            None,
            &["fetch"],
        )
        .unwrap();
        assert_eq!(
            command_variable(&command, credentials::CREDENTIALS_VARIABLE),
            None
        );
        let count = command_variable(&command, "GIT_CONFIG_COUNT")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let settings = (0..count)
            .map(|index| {
                (
                    command_variable(&command, &format!("GIT_CONFIG_KEY_{index}")).unwrap(),
                    command_variable(&command, &format!("GIT_CONFIG_VALUE_{index}")).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let helpers = settings
            .iter()
            .filter(|(key, _)| key == "credential.helper")
            .collect::<Vec<_>>();
        assert_eq!(
            helpers,
            [&("credential.helper".to_owned(), String::new())],
            "{settings:?}"
        );
        assert!(!command_arguments(&command)
            .iter()
            .any(|argument| argument.contains("credential")));
    }

    #[test]
    fn an_approved_update_puts_the_pointers_back_advances_and_prunes_the_old_object() {
        let fixture = fixture();
        let (old, kept, new) = (
            b"old content\n".as_slice(),
            b"kept content\n".as_slice(),
            b"new content\n".as_slice(),
        );
        let (remote, entry, clone, c1) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("changed.bin", &pointer_of(old)),
                ("kept.bin", &pointer_of(kept)),
            ],
        );
        approve_from_clone(&fixture.locations, &entry.name, &c1, START);
        let first = stubs(&fixture, &format!("{}{}", deliver(old), deliver(kept)));
        settle_stubbed(&fixture, &entry, &clone, &c1, START + 1, &first);
        assert!(
            downloaded(&clone, &c1),
            "{:?}",
            state_of(&fixture, &entry.name)
        );

        let c2 = commit_trunk(
            &remote,
            &[
                (".gitattributes", ATTRIBUTES),
                ("changed.bin", &pointer_of(new)),
                ("kept.bin", &pointer_of(kept)),
            ],
        );
        let later = START + u64::try_from(FETCH_INTERVAL.as_millis()).unwrap();
        keep_clones(&fixture.locations, None, later);
        approve_from_clone(&fixture.locations, &entry.name, &c2, later);
        // The pass that advances settles too, with this machine's git-lfs;
        // a recent attempt keeps it from downloading anything here.
        record(&clone, ATTEMPT_FILE, &format!("{c2} {later}"));
        keep_clones(&fixture.locations, None, later + 1);
        assert_eq!(
            clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
            Ok(Some((c2.clone(), true))),
            "the approved update advanced"
        );
        assert!(!downloaded(&clone, &c1) && !downloaded(&clone, &c2));
        assert_eq!(
            fs::read_to_string(clone.join("changed.bin")).unwrap(),
            pointer_of(new)
        );

        let entry = entry_of(&fixture, &entry.name);
        let second = stubs(&fixture, &deliver(new));
        let _ = fs::remove_file(clone.join(".git").join(ATTEMPT_FILE));
        settle_stubbed(&fixture, &entry, &clone, &c2, later + 1, &second);
        assert!(
            downloaded(&clone, &c2),
            "{:?}",
            state_of(&fixture, &entry.name)
        );
        let mut expected = vec![oid_of(kept), oid_of(new)];
        expected.sort();
        assert_eq!(store_entries(&clone), expected, "the old object is pruned");
        assert_eq!(fs::read(clone.join("changed.bin")).unwrap(), new);
        assert_eq!(fs::read(clone.join("kept.bin")).unwrap(), kept);
        assert_eq!(
            clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
            Ok(Some((c2, true)))
        );
    }

    #[test]
    fn a_rewritten_checkout_is_placed_again_from_the_store_without_git_lfs() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("a.bin", &pointer_of(CONTENT)),
            ],
        );
        let stubs = stubs(&fixture, &deliver(CONTENT));
        settle_stubbed(&fixture, &entry, &clone, &commit, START + 1, &stubs);
        assert!(downloaded(&clone, &commit));
        fs::remove_file(clone.join(".git").join(CHECKOUT_ATTRIBUTES_MARKER)).unwrap();
        // Any Git command on the clone writes its checkout again.
        assert_eq!(
            commit_uses_lfs(&fixture.locations, &clone, &commit),
            Ok(true)
        );
        assert!(!downloaded(&clone, &commit), "the placement is forgotten");
        assert_eq!(
            fs::read_to_string(clone.join("a.bin")).unwrap(),
            pointer_of(CONTENT)
        );
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 2,
            &|_| Some(PathBuf::from("/usr/bin/false")),
        );
        assert!(
            downloaded(&clone, &commit),
            "{:?}",
            state_of(&fixture, &entry.name)
        );
        assert_eq!(fs::read(clone.join("a.bin")).unwrap(), CONTENT);
        assert_eq!(
            clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
            Ok(Some((commit, true)))
        );
    }

    #[test]
    fn a_clone_git_lfs_filled_moves_its_objects_into_the_store() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("a.bin", &pointer_of(CONTENT)),
            ],
        );
        // As git-lfs left it: its objects, the file's content, and the
        // record an earlier version wrote.
        let oid = oid_of(CONTENT);
        let legacy = clone
            .join(".git/lfs/objects")
            .join(&oid[..2])
            .join(&oid[2..4]);
        fs::create_dir_all(&legacy).unwrap();
        seeddesk_atomic_file::write(legacy.join(&oid), CONTENT).unwrap();
        seeddesk_atomic_file::write(clone.join("a.bin"), CONTENT).unwrap();
        record(&clone, DOWNLOADED_FILE, &commit);
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 1,
            &|_| None,
        );
        assert!(
            downloaded(&clone, &commit),
            "{:?}",
            state_of(&fixture, &entry.name)
        );
        assert!(!clone.join(".git/lfs").exists());
        assert_eq!(store_entries(&clone), [oid]);
        assert_eq!(fs::read(clone.join("a.bin")).unwrap(), CONTENT);
        assert_eq!(
            clone_state(&fixture.locations, GitSetup::Hermetic, &clone),
            Ok(Some((commit, true)))
        );
    }

    #[test]
    fn the_server_lfsconfig_names_reaches_only_the_throwaways_settings() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("a.bin", &pointer_of(CONTENT)),
                (
                    ".lfsconfig",
                    "[include]\n\tpath = /etc/passwd\n[lfs]\n\turl = https://lfs.example.org/apps\n\tfetchinclude = nothing\n",
                ),
            ],
        );
        assert_eq!(
            named_server(&fixture.locations, &clone, &commit, true),
            Ok(Ok(Some("https://lfs.example.org/apps".to_owned()))),
            "no include is followed"
        );
        let stubs = stubs(&fixture, "cat \"$GIT_DIR/config\" >&2\nexit 2");
        settle_stubbed(&fixture, &entry, &clone, &commit, START + 1, &stubs);
        let report = report(&fixture, &entry);
        let detail = report.detail.unwrap_or_default();
        assert!(
            detail.contains("url = https://lfs.example.org/apps"),
            "{detail}"
        );
        assert!(!detail.contains("fetchinclude"), "{detail}");
        assert!(!detail.contains("include"), "{detail}");
    }

    #[test]
    fn a_server_address_seeddesk_does_not_use_is_refused_before_git_lfs_is_looked_for() {
        for (address, written) in [
            ("https://lfs.example.org/%0a", "https://lfs.example.org/%0a"),
            (
                "https://lfs.example.org/a b",
                "\"https://lfs.example.org/a b\"",
            ),
            (
                "https://lfs.example.org/a;b",
                "\"https://lfs.example.org/a;b\"",
            ),
            ("file:///srv/lfs", "file:///srv/lfs"),
        ] {
            let fixture = fixture();
            let (_, entry, clone, commit) = cloned(
                &fixture,
                &[
                    (".gitattributes", ATTRIBUTES),
                    ("a.bin", &pointer_of(CONTENT)),
                    (
                        ".lfsconfig",
                        &format!("[remote \"origin\"]\n\tlfsurl = {written}\n"),
                    ),
                ],
            );
            settle_finding(
                &fixture.locations,
                &entry,
                &clone,
                &commit,
                START + 1,
                &|_| panic!("git-lfs is not looked for"),
            );
            let report = report(&fixture, &entry);
            assert!(
                report
                    .message
                    .contains("names a large-file server address SeedDesk does not use"),
                "{address}: {}",
                report.message
            );
            assert_eq!(
                report.detail,
                Some(format!("Server address: {}", address.escape_debug())),
                "{address}"
            );
            assert_nothing_recorded(&clone, &commit);
        }
        for usable in [
            "https://lfs.example.org/apps.git/info/lfs",
            "git@example.org:apps.git",
            "ssh://git@example.org/apps",
        ] {
            assert!(usable_server(usable), "{usable}");
        }
        for refused in [
            "https://a.example/x\n",
            "https://a.example/$(x)",
            "https://a.example/`x`",
            "",
            "/srv/lfs",
        ] {
            assert!(!usable_server(refused), "{refused:?}");
        }
    }

    #[test]
    fn a_commit_keeping_no_large_files_needs_nothing_and_empties_the_store() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(&fixture, &[("file", "one\n")]);
        stocked(&clone);
        settle_finding(
            &fixture.locations,
            &entry,
            &clone,
            &commit,
            START + 1,
            &|_| panic!("nothing is looked for"),
        );
        assert!(downloaded(&clone, &commit));
        assert!(store_entries(&clone).is_empty());
    }

    #[test]
    fn the_pointer_rules_the_card_shares() {
        let oid = "a".repeat(64);
        for pointer in [
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12\n"),
            format!("\n  version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12\n"),
            format!("ext-0-x sha256:{oid}\nversion https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12\n"),
            format!("version https://git-lfs.github.com/spec/v1\r\noid sha256:{oid}\r\nsize 12\r\n"),
        ] {
            assert!(is_lfs_pointer(pointer.as_bytes()), "{pointer:?}");
        }
        let mut invalid_utf8 = b"version http://x\n\xff\noid sha256:".to_vec();
        invalid_utf8.extend_from_slice(oid.as_bytes());
        assert!(is_lfs_pointer(&invalid_utf8));
        for not_pointer in [
            "version = \"1\"\noid = 2\n".to_owned(),
            format!("const P: &str = \"version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12\n\";\n"),
            "version https://git-lfs.github.com/spec/v1\nsize 12\n".to_owned(),
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\n{}", "x".repeat(MAX_POINTER_BYTES)),
        ] {
            assert!(!is_lfs_pointer(not_pointer.as_bytes()), "{not_pointer:?}");
        }
        for source in [
            "src/main.rs",
            "Cargo.toml",
            "app/Cargo.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
            "native/a.c",
            "a.h",
            "a.cc",
            "a.cpp",
            "a.cxx",
            "a.hh",
            "a.hpp",
            "a.hxx",
            "a.s",
            "a.S",
            "boot.asm",
            ".cargo/config.toml",
            "app/.cargo/anything.png",
        ] {
            assert!(is_program_source(source.as_bytes()), "{source}");
        }
        for other in [
            "icon.png",
            "README.md",
            "rs",
            "a.rsx",
            "Cargo.toml.orig",
            "a.C",
            ".rs",
            "cargo/x.png",
        ] {
            assert!(!is_program_source(other.as_bytes()), "{other}");
        }
    }

    #[test]
    fn only_the_one_pointer_encoding_is_read_strictly() {
        let oid = "0123456789abcdef".repeat(4);
        for version in POINTER_VERSIONS {
            assert_eq!(
                strict_pointer(
                    format!("version {version}\noid sha256:{oid}\nsize 12\n").as_bytes()
                ),
                Some((oid.clone(), 12))
            );
        }
        assert_eq!(
            strict_pointer(canonical_pointer(&oid, 0).as_bytes()),
            Some((oid.clone(), 0))
        );
        for refused in [
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 012\n"),
            format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
                oid.to_uppercase()
            ),
            format!("version https://git-lfs.github.com/spec/v2\noid sha256:{oid}\nsize 12\n"),
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 12"),
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize +12\n"),
            format!("version https://git-lfs.github.com/spec/v1\noid sha1:{oid}\nsize 12\n"),
            format!("version https://git-lfs.github.com/spec/v1\nsize 12\noid sha256:{oid}\n"),
        ] {
            assert_eq!(strict_pointer(refused.as_bytes()), None, "{refused:?}");
        }
    }

    #[test]
    fn large_inputs_are_handed_to_git_in_bounded_batches() {
        let paths = (0..40_000)
            .map(|index| format!("folder/file-{index:08}.png").into_bytes())
            .collect::<Vec<_>>();
        let batches = input_batches(paths.iter().map(Vec::as_slice), 0);
        assert!(batches.len() > 1);
        assert!(batches
            .iter()
            .all(|batch| batch.input.len() <= INPUT_BATCH_BYTES));
        assert_eq!(
            batches.iter().map(|batch| batch.count).sum::<usize>(),
            paths.len()
        );
        let missing = (0..10_000u64)
            .map(|index| Missing {
                oid: format!("{index:064x}"),
                size: index,
                executable: false,
            })
            .collect::<Vec<_>>();
        let streams = import_streams("trunk", &missing);
        assert!(streams.len() > 1);
        assert!(streams
            .iter()
            .all(|stream| stream.len() <= INPUT_BATCH_BYTES));
        assert!(!String::from_utf8_lossy(&streams[0]).contains("\nfrom "));
        assert!(String::from_utf8_lossy(&streams[1]).contains("\nfrom refs/heads/trunk^0\n"));
    }

    #[test]
    fn an_ssh_address_is_downloaded_from_over_https() {
        let fixture = fixture();
        let (_, entry, clone, commit) = cloned(
            &fixture,
            &[
                (".gitattributes", ATTRIBUTES),
                ("a.bin", &pointer_of(CONTENT)),
                (".lfsconfig", "[lfs]\n\turl = git@example.org:apps.git\n"),
            ],
        );
        let git_lfs = stubs_naming(
            &fixture,
            "Endpoint=https://example.org/apps.git/info/lfs (auth=none)\n  SSH=git@example.org:apps.git",
            "git config lfs.url >&2\nexit 2",
        );
        settle_stubbed(&fixture, &entry, &clone, &commit, START + 1, &git_lfs);
        let report = report(&fixture, &entry);
        assert!(report.failed);
        let detail = report.detail.unwrap_or_default();
        assert!(
            detail.contains("https://example.org/apps.git/info/lfs"),
            "{detail}"
        );
        assert!(!detail.contains("git@example.org"), "{detail}");
    }

    #[test]
    fn web_address_takes_only_an_https_endpoint() {
        assert_eq!(
            web_address(
                "git-lfs/3.4.1\nEndpoint=https://example.org/apps.git/info/lfs (auth=none)\n  SSH=git@example.org:apps.git\n"
            ),
            Some("https://example.org/apps.git/info/lfs")
        );
        assert_eq!(
            web_address(
                "git-lfs/3.4.1\nEndpoint=https://example.org/apps.git/info/lfs (auth=none)\nLocalWorkingDir=/clone\n"
            ),
            Some("https://example.org/apps.git/info/lfs")
        );
        assert_eq!(
            web_address("Endpoint=https://example.org/my apps/repo.git/info/lfs (auth=basic)\n"),
            Some("https://example.org/my apps/repo.git/info/lfs")
        );
        assert_eq!(web_address("Endpoint=<unknown> (auth=none)\n"), None);
        assert_eq!(
            web_address("Endpoint=http://example.org/apps.git/info/lfs (auth=none)\n"),
            None
        );
        assert_eq!(web_address("git-lfs/3.4.1\nLocalWorkingDir=/clone\n"), None);
    }

    #[test]
    fn only_lfs_servers_reached_over_the_network_are_used() {
        let environment = |endpoints: &[&str]| {
            let mut text =
                "git-lfs/3.4.1 (GitHub; linux amd64; go 1.21.8)\ngit version 2.43.0\n\n".to_owned();
            for (index, endpoint) in endpoints.iter().enumerate() {
                let label = if index == 0 {
                    "Endpoint"
                } else {
                    "Endpoint (upstream)"
                };
                text.push_str(&format!(
                    "{label}={endpoint} (auth=none)\n  SSH=git@example.org:apps.git\n"
                ));
            }
            text.push_str("LocalWorkingDir=/clone\nLocalGitDir=/clone/.git\n");
            text
        };
        for network in [
            "https://lfs.example.org/apps.git/info/lfs",
            "http://lfs.example.org/info/lfs",
            "ssh://git@example.org/apps.git",
            "git@example.org:apps.git",
            "example.org:apps.git",
        ] {
            assert_eq!(
                local_endpoints(&environment(&[network])),
                Ok(Vec::new()),
                "{network}"
            );
        }
        for local in [
            "file:///home/someone/other/.git/lfs",
            "FILE:///srv/lfs",
            "/home/someone/other",
            "./elsewhere",
            "~/elsewhere",
            "relative/path",
            "https:///no-host",
            "ftp://lfs.example.org/",
        ] {
            assert_eq!(
                local_endpoints(&environment(&["https://lfs.example.org/info/lfs", local])),
                Ok(vec![local.to_owned()]),
                "{local}"
            );
        }
        let refused = local_endpoints(&environment(&["file://me:secret@/srv/lfs"])).unwrap();
        assert_eq!(refused.len(), 1);
        assert!(!refused[0].contains("secret"), "{refused:?}");
        assert!(local_endpoints("git-lfs/3.4.1\nLocalWorkingDir=/clone\n").is_err());
    }

    #[test]
    fn a_download_that_fails_logs_what_the_repository_chose_as_outside_text() {
        for (error, key, expected) in [
            (
                DownloadError::Local(vec!["/lfs-marker/a".to_owned(), "./b".to_owned()]),
                "endpoints",
                "/lfs-marker/a ./b",
            ),
            (
                DownloadError::Failed("the server said: lfs-marker\nname=other".to_owned()),
                "reason",
                "the server said: lfs-marker\nname=other",
            ),
        ] {
            let fixture = fixture();
            let name = add(&fixture, "file:///nowhere/apps.git", None);
            let entry = configuration::read(&fixture.locations)
                .unwrap()
                .repository(&name)
                .cloned()
                .unwrap();
            assert!(entry.trust.is_external());
            report_not_downloaded(&fixture.locations, &entry, &"a".repeat(40), error, START);
            let line = logged("asset_repositories_lfs_", "lfs-marker")
                .pop()
                .unwrap();
            assert_eq!(
                outside_text(&line, key, "lfs-marker"),
                (expected.to_owned(), expected.len() as u64)
            );
        }
    }

    #[test]
    fn shell_words_survive_quotes_and_spaces() {
        assert_eq!(shell_word("/a b/c"), "'/a b/c'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
    }

    #[test]
    fn a_download_is_tried_again_only_after_the_fetch_interval_or_for_another_commit() {
        let clone = tempfile::tempdir().unwrap();
        fs::create_dir(clone.path().join(".git")).unwrap();
        let commit = "a".repeat(40);
        assert!(!attempted_recently(clone.path(), &commit, 1_000));
        record(clone.path(), ATTEMPT_FILE, &format!("{commit} 1000"));
        assert!(attempted_recently(clone.path(), &commit, 1_000));
        let interval = u64::try_from(FETCH_INTERVAL.as_millis()).unwrap();
        assert!(attempted_recently(
            clone.path(),
            &commit,
            1_000 + interval - 1
        ));
        assert!(!attempted_recently(clone.path(), &commit, 1_000 + interval));
        assert!(!attempted_recently(clone.path(), &"b".repeat(40), 1_000));
        // A clock that went back never keeps the download waiting.
        assert!(!attempted_recently(clone.path(), &commit, 999));
    }

    #[test]
    fn downloaded_names_only_the_recorded_commit() {
        let clone = tempfile::tempdir().unwrap();
        fs::create_dir(clone.path().join(".git")).unwrap();
        let commit = "c".repeat(40);
        assert!(!downloaded(clone.path(), &commit));
        record(clone.path(), DOWNLOADED_FILE, &commit);
        assert!(
            !downloaded(clone.path(), &commit),
            "the record older builds read is not enough"
        );
        record(clone.path(), PLACED_FILE, &commit);
        assert!(downloaded(clone.path(), &commit));
        assert!(!downloaded(clone.path(), &"d".repeat(40)));
    }
}
