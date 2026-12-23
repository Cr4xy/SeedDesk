//! Which source a preview cannot carry, derived instead of listed.
//!
//! A published preview replaces the desktop generation and the applications
//! bundled with it, and hands them to the broker that is already running. The
//! broker, the privileged controller, the merge-manager daemon and installed
//! native host components keep running across that handover, so a preview
//! cannot carry a change compiled into one of them. That is the whole question a
//! revision has to answer before the Mutator may offer a preview of it, and
//! the honest way to answer it is to ask what those binaries are built
//! from.
//!
//! A hand-maintained path list cannot prove this property because it is
//! independent of the binaries' actual module graph. Walking that graph means
//! the answer is recomputed from the revision being judged, so a module joins
//! the closure in the same commit that makes a standing binary reach it.
//!
//! Host packages are interpreted inputs too. Their assemblers consume literal
//! Python source trees and source/destination/privilege/mode manifests. The walk
//! discovers those same declarations through assembly imports, then follows the
//! installed modules. Root-run scripts and authority policy enter the root
//! closure; installed account code enters only the standing closure. Assembly
//! and gate tooling is traversed for declarations without becoming installed
//! root code. Historical inline recipes retain their input edges. A real-tree
//! package assembly audit proves emitted root bytes have classified provenance.
//!
//! What this deliberately does not do is compare the built binaries. That
//! sounds like the more direct question and is not answerable here: every
//! binary embeds [`seeddesk_core::build_identity::build_id()`], which is the
//! commit it was built from, so two builds of identical source never match;
//! and nothing remaps source paths
//! out of panic and debug strings, so a Mutator worktree's build never matches
//! the canonical checkout's. Both would report every revision as a change to
//! the broker. Hashing the inputs answers the same question and is immune to
//! the build identity, the build directory, and the clock.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::Mutex,
};

use anyhow::{bail, ensure, Context, Result};

mod git_objects;
mod rust_source;
use rust_source::RustSource;

/// Only revision-interpretation failures use this; Git/I/O errors keep their type to still refuse
/// merges.
#[derive(Debug)]
pub struct SourceWalkRefusal(anyhow::Error);

impl std::fmt::Display for SourceWalkRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for SourceWalkRefusal {}

impl SourceWalkRefusal {
    fn from_source(error: anyhow::Error) -> anyhow::Error {
        Self(error).into()
    }
}

/// The binaries a preview leaves running, named by the source file each one is
/// rooted at, with any separate compiler recipe. A preview publishes a
/// generation and applications; these are neither.
pub struct StandingBinary {
    /// What the person knows it as, for a sentence that names what changed.
    pub name: &'static str,
    /// Possible crate-root paths across moves so the walk handles revisions on either side; each
    /// revision must hold the binary at only one.
    pub sources: &'static [&'static str],
    pub runs_as_root: bool,
    /// Runtime binaries are required in every SeedDesk revision. A host
    /// component may not exist yet in an older revision.
    pub required: bool,
    pub build_inputs: &'static [&'static str],
}

impl StandingBinary {
    fn located(&self, entries: &BTreeMap<String, String>) -> Result<Option<&'static str>> {
        let present = self
            .sources
            .iter()
            .copied()
            .filter(|source| entries.contains_key(*source))
            .collect::<Vec<_>>();
        match present[..] {
            [source] => Ok(Some(source)),
            [] if !self.required
                && self
                    .build_inputs
                    .iter()
                    .all(|input| !entries.contains_key(*input)) =>
            {
                Ok(None)
            }
            [] => Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "revision does not contain the standing binary {}",
                self.sources.join(" or ")
            ))),
            _ => Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "revision holds one standing binary at both {}",
                present.join(" and ")
            ))),
        }
    }
}

pub const STANDING_BINARIES: [StandingBinary; 12] = [
    // The broker is always an account process after activation. Legacy hosts
    // and their one-time switch are outside the account-mode root stop.
    StandingBinary {
        name: "the broker",
        sources: &["src/bin/seeddesk.rs"],
        runs_as_root: false,
        required: true,
        build_inputs: &[],
    },
    StandingBinary {
        name: "the controller",
        sources: &["src/bin/seeddeskctl.rs"],
        runs_as_root: true,
        required: true,
        build_inputs: &[],
    },
    StandingBinary {
        name: "the merge manager",
        sources: &[
            "src/bin/seeddesk-merge-manager.rs",
            "crates/seeddesk-merge-manager/src/main.rs",
        ],
        runs_as_root: false,
        required: true,
        build_inputs: &[],
    },
    // Installed only by the explicit host-package transaction. Its module
    // graph, not a directory inventory, determines its native sources.
    StandingBinary {
        name: "the host spawner",
        sources: &["host/spawner/main.rs"],
        runs_as_root: true,
        required: false,
        build_inputs: &["scripts/host_spawner.py"],
    },
    // Kept optional so diffs across its cutover still report removing or changing it.
    StandingBinary {
        name: "the scheduler's History helper",
        sources: &["crates/seeddesk-workflow/src/bin/scheduler-history.rs"],
        runs_as_root: false,
        required: false,
        build_inputs: &[],
    },
    // Fixed Python components: their recipes declare the exact installed
    // source trees through the same declaration assembly consumes.
    StandingBinary {
        name: "the privileged host service",
        sources: &["scripts/host_privileged_service.py"],
        runs_as_root: true,
        required: false,
        build_inputs: &[],
    },
    StandingBinary {
        name: "the host network service",
        sources: &["scripts/host_network_service.py"],
        runs_as_root: true,
        required: false,
        build_inputs: &[],
    },
    // Assembly's declarations, rather than its tooling imports, identify
    // installed root inputs. Older inline recipes retain their source edges.
    StandingBinary {
        name: "the host dependency packages",
        sources: &["scripts/host_dependency_packages.py"],
        runs_as_root: true,
        required: false,
        build_inputs: &[],
    },
    // The two explicit sudo entry programs. Their interpreter edges and
    // staged-source declaration derive the remaining setup inputs.
    StandingBinary {
        name: "the root setup",
        sources: &["scripts/root-setup.sh"],
        runs_as_root: true,
        required: false,
        build_inputs: &[],
    },
    StandingBinary {
        name: "the host dependency installer",
        sources: &["scripts/install-host-dependencies.sh"],
        runs_as_root: true,
        required: false,
        build_inputs: &[],
    },
    // Long-running gate services keep the protocol versions they started with until SeedDesk
    // restarts, so changes take effect only after a restart.
    StandingBinary {
        name: "the gate services' protocol versions",
        sources: &["scripts/service_protocols.py"],
        runs_as_root: false,
        required: false,
        build_inputs: &[],
    },
    // The native C++17 test scheduler daemon installed beside the runtime.
    // Its whole source tree (excluding unit tests and mapping files) defines
    // what runs in the background after SeedDesk restarts.
    StandingBinary {
        name: "the test scheduler",
        sources: &["sdscheduler/Makefile"],
        runs_as_root: false,
        required: false,
        // The export sandbox's folder check is compiled in from the tool
        // sandbox's file, so a change to it is a change to the scheduler.
        build_inputs: &[
            "scripts/sdscheduler-build.sh",
            "crates/seeddesk-tool-sandbox/src/held_places_check.sh",
        ],
    },
];

const ROOT_LIBRARY: &str = "seeddesk";

/// Default on for account-mode root changes or unanswered root walks; agent sandboxes cannot read
/// the Mutator settings file storing the toggle. Legacy and explicit first-install/switch code are
/// exempt.
pub const ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT: bool = true;

pub const ROOT_CODE_STOP_SETTING: &str = "root_code_stops_automatic_merges";

/// Reads the setting live on each decision so changes in any window apply immediately. Fails closed
/// (keeps stop on) if the file is unreadable or corrupt; missing file/field uses the default.
#[must_use]
pub fn root_code_stops_automatic_merges(shared_state_directory: &Path) -> bool {
    #[derive(serde::Deserialize)]
    struct RootCodeStopSetting {
        schema: u32,
        #[serde(default = "root_code_stops_automatic_merges_by_default")]
        root_code_stops_automatic_merges: bool,
    }
    fn root_code_stops_automatic_merges_by_default() -> bool {
        ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT
    }
    match seeddesk_core::vm_slots::read_mutator_settings::<RootCodeStopSetting>(
        shared_state_directory,
    ) {
        Ok(None) => ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT,
        Ok(Some((_, setting)))
            if setting.schema == seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA =>
        {
            setting.root_code_stops_automatic_merges
        }
        Ok(Some(_)) | Err(_) => true,
    }
}

/// Root inputs in the chat's range, published beside the exact workspace HEAD so UI can show which
/// files gain root privileges. An unanswered walk blocks unattended merges while the stop is on.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "classification", rename_all = "snake_case")]
pub enum RootCodeChanges {
    Known { paths: Vec<String> },
    Unknown { reason: String },
}

impl Default for RootCodeChanges {
    fn default() -> Self {
        Self::Unknown {
            reason: "Root code has not been checked yet.".to_owned(),
        }
    }
}

impl RootCodeChanges {
    /// Reason string stopping unattended merges (manual merge remains available under normal
    /// rules); returns None when root_code_stops_automatic_merges is false.
    pub fn automatic_merge_refusal(
        &self,
        root_code_stops_automatic_merges: bool,
    ) -> Option<String> {
        if !root_code_stops_automatic_merges {
            return None;
        }
        match self {
            Self::Known { paths } if paths.is_empty() => None,
            Self::Known { .. } => Some(
                "This commit changes code that runs as root. Only you can merge it: use Merge untested after reading the changes.".to_owned()
            ),
            Self::Unknown { .. } => Some(
                "SeedDesk could not establish whether this commit changes code that runs as root. Automatic merging has stopped; read the changes before using Merge untested.".to_owned()
            ),
        }
    }
}

/// Single root classifier shared by Mutator and merge manager: compares the union of base/head root
/// closures (including build inputs and compiler selectors) intersected with the caller's own
/// changed paths.
pub fn root_code_changes_for_range(
    repository: &Path,
    base: &str,
    head: &str,
    changed_paths: &[String],
) -> RootCodeChanges {
    if !changed_paths
        .iter()
        .any(|path| could_be_a_standing_input(path))
    {
        return RootCodeChanges::Known { paths: Vec::new() };
    }
    match root_closure_changes_between(repository, base, head) {
        Ok(mut paths) => {
            let own = changed_paths.iter().collect::<BTreeSet<_>>();
            paths.retain(|path| own.contains(path));
            RootCodeChanges::Known { paths }
        }
        Err(error) => RootCodeChanges::Unknown {
            reason: format!("{error:#}"),
        },
    }
}

fn root_closure_changes_between(repository: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    static ANSWERS: CommitPairAnswers = CommitPairAnswers::new();
    ANSWERS.get_or_walk(base, head, || {
        root_closure_changes(
            &GitRevisionTree::at(repository, base)?,
            &GitRevisionTree::at(repository, head)?,
        )
    })
}

/// How many commit pairs one classifier remembers its answer for.
const COMMIT_PAIR_ANSWERS: usize = 32;

/// What a two-revision walk answered for recent commit pairs. Immutable Git
/// object IDs make an answer reusable on every later question, without
/// repeating the hundreds of source reads the walk performs. Anything but two
/// full object IDs, and every failed walk, is asked again.
struct CommitPairAnswers(Mutex<VecDeque<(String, String, Vec<String>)>>);

impl CommitPairAnswers {
    const fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    /// The walk runs outside the lock, so a slow one delays no other pair.
    fn get_or_walk(
        &self,
        base: &str,
        head: &str,
        walk: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<Vec<String>> {
        let cacheable = [base, head]
            .iter()
            .all(|oid| oid.len() == 40 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if !cacheable {
            return walk();
        }
        if let Ok(answers) = self.0.lock() {
            if let Some((_, _, paths)) = answers.iter().find(|(b, h, _)| b == base && h == head) {
                return Ok(paths.clone());
            }
        }
        let paths = walk()?;
        if let Ok(mut answers) = self.0.lock() {
            if answers.len() == COMMIT_PAIR_ANSWERS {
                answers.pop_front();
            }
            answers.push_back((base.to_owned(), head.to_owned(), paths.clone()));
        }
        Ok(paths)
    }
}

/// Inputs compiled into every standing binary. src/lib.rs is listed here because its mod
/// declarations are deliberately not followed as edges—only modules a binary actually references
/// are included.
pub const STANDING_BUILD_INPUTS: [&str; 4] = ["src/lib.rs", "Cargo.toml", "Cargo.lock", "build.rs"];

/// Classified despite `scripts/cargo.sh` running from `/` so correctness doesn't depend on cwd.
fn selects_the_compiler(path: &str) -> bool {
    path == ".cargo"
        || path.starts_with(".cargo/")
        || matches!(path, "rust-toolchain" | "rust-toolchain.toml")
}

/// GNU make invoked via sudo make run/run-fast as uid 0 parses the first of these before entering
/// root/, making them root code; scripts/account.mk is never included there and is excluded.
pub const ROOT_ENTRY_MAKEFILES: [&str; 3] = ["GNUmakefile", "makefile", "Makefile"];

pub fn is_root_entry_makefile(path: &str) -> bool {
    ROOT_ENTRY_MAKEFILES.contains(&path)
}

/// Conservative prefilter (enforced as a superset by the_prefilter_admits_every_closure_member) so
/// ranges touching no matching paths skip the walk. Excludes apps/ since standing binaries cannot
/// depend on applications.
pub fn could_be_a_standing_input(path: &str) -> bool {
    ((path.ends_with(".rs") || path.ends_with(".py"))
        && !path.starts_with("apps/")
        && !path.starts_with("app-repositories/"))
        || path.starts_with("src/")
        || path.starts_with("crates/")
        || path.starts_with("protocols/")
        || path.starts_with("config/")
        || is_root_entry_makefile(path)
        || (path.starts_with("scripts/") && path.ends_with(".sh"))
        || path.starts_with("host/")
        || path.starts_with("root/")
        || path.starts_with("third-party/")
        || path.starts_with("sdscheduler/")
        || path == "LICENSE"
        || (!path.contains('/') && path.ends_with(".md"))
        || STANDING_BUILD_INPUTS.contains(&path)
        || STANDING_BINARIES
            .iter()
            .any(|binary| binary.build_inputs.contains(&path))
        || selects_the_compiler(path)
}

/// Tracked tree of a committed revision, allowing Mutator and merge manager to classify without
/// checking out working trees.
pub trait RevisionTree {
    /// Every tracked path in the revision, mapped to an identifier that
    /// changes exactly when the file's content does. Git blob IDs are the
    /// natural choice; tests use a content hash.
    fn entries(&self) -> &BTreeMap<String, String>;

    /// The bytes at `path`, which the caller has already found in
    /// [`RevisionTree::entries`].
    fn read(&self, path: &str) -> Result<Vec<u8>>;
}

/// Cache validity check: both read_paths contents and the full path inventory must match, because a
/// newly added file can become reachable without modifying existing declarations.
pub fn source_observation_matches<A: RevisionTree, B: RevisionTree>(
    previous: &A,
    current: &B,
    read_paths: &BTreeSet<String>,
) -> bool {
    previous.entries().keys().eq(current.entries().keys())
        && read_paths
            .iter()
            .all(|path| previous.entries().get(path) == current.entries().get(path))
}

/// Reads a committed Git tree without checkout; shared by Mutator and merge manager (which
/// reclassifies rather than trusting client claims) so both produce identical results.
pub struct GitRevisionTree {
    repository: PathBuf,
    entries: BTreeMap<String, String>,
    objects: Mutex<Option<git_objects::Objects>>,
}

impl GitRevisionTree {
    /// Reads the exact resolved Git object ID rather than re-resolving a ref name that could move
    /// between verification and classification.
    pub fn at(repository: &Path, revision: &str) -> Result<Self> {
        if revision.is_empty() || !revision.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("{revision:?} is not a resolved Git object ID");
        }
        let listing = git(repository, &["ls-tree", "-r", "-z", revision])?;
        let mut entries = BTreeMap::new();
        for record in listing.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
            let record = std::str::from_utf8(record)
                .context("Git listed a non-UTF-8 path in the revision being classified")
                .map_err(SourceWalkRefusal::from_source)?;
            let (metadata, path) = record
                .split_once('\t')
                .context("Git listed a tree entry without a path")?;
            let mut fields = metadata.split_whitespace();
            let (Some(mode), Some(kind), Some(object)) =
                (fields.next(), fields.next(), fields.next())
            else {
                bail!("Git listed a malformed tree entry {metadata:?}");
            };
            // Only regular files are source anything is compiled from. A
            // symlink or a submodule reaching into the closure is a revision
            // its callers already refuse to integrate mechanically.
            if kind != "blob" || !matches!(mode, "100644" | "100755") {
                continue;
            }
            entries.insert(path.to_owned(), object.to_owned());
        }
        Ok(Self {
            repository: repository.to_path_buf(),
            entries,
            objects: Mutex::new(None),
        })
    }
}

impl RevisionTree for GitRevisionTree {
    fn entries(&self) -> &BTreeMap<String, String> {
        &self.entries
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let object = self
            .entries
            .get(path)
            .with_context(|| format!("{path} is not tracked in the revision being classified"))?;
        let mut objects = self
            .objects
            .lock()
            .map_err(|_| anyhow::anyhow!("the revision's Git reader lock was poisoned"))?;
        if objects.is_none() {
            *objects = Some(git_objects::Objects::start(&self.repository)?);
        }
        let result = objects.as_mut().unwrap().read(object);
        if result.is_err() {
            // A partial frame cannot be reused. Drop joins the failed child;
            // a later independent read starts a fresh reader.
            *objects = None;
        }
        result
    }
}

/// Single entry point for both classifiers returning standing-binary input differences between base
/// and head; an empty result is the sole condition for offering a preview.
pub fn standing_closure_changes_between(
    repository: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<String>> {
    static ANSWERS: CommitPairAnswers = CommitPairAnswers::new();
    ANSWERS.get_or_walk(base, head, || {
        standing_closure_changes(
            &GitRevisionTree::at(repository, base)?,
            &GitRevisionTree::at(repository, head)?,
        )
    })
}

fn git(repository: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
    let output = seeddesk_agent_git::own_repository_git(repository)?
        .args(arguments)
        .output()
        .with_context(|| format!("run git {}", arguments.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// A file larger than this is not source SeedDesk compiles, and refusing it
/// keeps a pathological revision from being read into memory during a
/// classification that runs on the Mutator's own event loop.
const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Returns standing-binary inputs or errors rather than guessing on unrecognizable revisions;
/// callers may treat refusal as a stable-boundary change, while the gate requires its own revision
/// to pass.
pub fn standing_closure<T: RevisionTree>(tree: &T) -> Result<BTreeSet<String>> {
    Ok(binary_closure(tree, false, false)?.paths)
}

/// Inputs to root-running standing binaries, interpreted host-package code
/// and authority-granting policy, including their source/compiler declarations.
pub fn root_closure<T: RevisionTree>(tree: &T) -> Result<BTreeSet<String>> {
    Ok(binary_closure(tree, true, false)?.paths)
}

/// Diagnostic evidence from the ordinary walk. This records one first reader
/// per reached input; roots and direct build/installation declarations have
/// no reader. It grants no acceptance and is collected only when requested.
#[derive(Debug, serde::Serialize)]
pub struct ClosureEvidence {
    pub inputs: BTreeSet<String>,
    pub reached_from: BTreeMap<String, String>,
}

pub fn closure_evidence<T: RevisionTree>(tree: &T, root_only: bool) -> Result<ClosureEvidence> {
    let closure = binary_closure(tree, root_only, true)?;
    Ok(ClosureEvidence {
        inputs: closure.paths,
        reached_from: closure.reached_from.unwrap_or_default(),
    })
}

struct BinaryClosure {
    paths: BTreeSet<String>,
    reached_from: Option<BTreeMap<String, String>>,
    #[cfg(test)]
    modules: BTreeSet<ModuleFile>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativePrograms {
    version: u32,
    programs: Vec<NativeProgram>,
}
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeProgram {
    id: String,
    manifest: String,
    source: String,
    binary: String,
    root: bool,
    #[serde(default)]
    compiler_recipe: Option<String>,
}

fn native_programs<T: RevisionTree>(
    tree: &T,
) -> Result<(Option<&'static str>, Vec<NativeProgram>)> {
    let declaration = if tree.entries().contains_key("config/programs.json") {
        "config/programs.json"
    } else if tree.entries().contains_key("host/programs.json") {
        "host/programs.json"
    } else {
        return Ok((None, Vec::new()));
    };
    let programs: NativePrograms = serde_json::from_str(&read_source(tree, declaration)?)
        .context("read native setup program declarations")
        .map_err(SourceWalkRefusal::from_source)?;
    if programs.version != 1 || programs.programs.is_empty() || programs.programs.len() > 16 {
        return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
            "unsupported native program declaration"
        )));
    }
    let mut seen = BTreeSet::new();
    for program in &programs.programs {
        validate_python_source(&program.manifest).map_err(SourceWalkRefusal::from_source)?;
        validate_python_source(&program.source).map_err(SourceWalkRefusal::from_source)?;
        if !seen.insert(program.id.clone())
            || !native_identifier(&program.id, 48)
            || !native_identifier(&program.binary, 64)
            || !program.manifest.ends_with("Cargo.toml")
            || !program.source.ends_with(".rs")
            || !tree.entries().contains_key(&program.source)
            || !tree.entries().contains_key(&program.manifest)
        {
            return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "native program declaration has invalid sources"
            )));
        }
        let manifest = read_source(tree, &program.manifest)?;
        let base = program.manifest.strip_suffix("Cargo.toml").unwrap();
        let targets = manifest
            .split("[[bin]]")
            .skip(1)
            .filter_map(|table| {
                let body = table.split("\n[").next().unwrap_or(table);
                let named = format!("[bin]\n{body}");
                (manifest_field(&named, "bin", "name").as_deref() == Some(program.binary.as_str()))
                    .then(|| manifest_field(&named, "bin", "path"))
                    .flatten()
                    .and_then(|path| relative_to_tree(base, &path))
            })
            .collect::<Vec<_>>();
        if targets != [program.source.clone()] {
            return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "native program entry disagrees with its Cargo target"
            )));
        }
        if let Some(recipe) = &program.compiler_recipe {
            validate_python_source(recipe).map_err(SourceWalkRefusal::from_source)?;
            if !recipe.ends_with(".py") || !tree.entries().contains_key(recipe) {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "native compiler recipe is absent"
                )));
            }
        } else if program.root {
            return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "root program has no compiler recipe"
            )));
        }
    }
    Ok((Some(declaration), programs.programs))
}

fn native_identifier(value: &str, bound: usize) -> bool {
    !value.is_empty()
        && value.len() <= bound
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupSources {
    version: u32,
    files: Vec<SetupSource>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupSource {
    source: String,
    name: String,
    root: bool,
}

/// Join shell continuations before deciding which identity executes a command.
/// A multiline account invocation must not turn its later script word into a
/// root edge. Comments contain no executable references.
fn shell_commands(script: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut current = String::new();
    for line in script.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(prefix) = line.strip_suffix('\\') {
            current.push_str(prefix);
            current.push(' ');
        } else {
            current.push_str(line);
            commands.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        commands.push(current);
    }
    commands
}

/// The Makefile's UID-zero recipes are the checkout trust handoff. The
/// account include is outside that branch, so its changing goals never run
/// as root. Python staging's literal declaration chooses every later input.
fn root_setup_closure<T: RevisionTree>(
    tree: &T,
    shell_programs: &[&str],
    closure: &mut BTreeSet<String>,
) -> Result<()> {
    // Make prefers either shadowing name to `Makefile`; whichever is present
    // is what root's make reads first.
    closure.extend(
        ROOT_ENTRY_MAKEFILES
            .iter()
            .filter(|name| tree.entries().contains_key(**name))
            .map(|name| (*name).to_owned()),
    );
    let makefile = if tree.entries().contains_key("Makefile") {
        closure.insert("Makefile".to_owned());
        read_source(tree, "Makefile")?
    } else {
        String::new()
    };
    let mut shell_roots = shell_programs
        .iter()
        .map(|path| (*path).to_owned())
        .collect::<Vec<_>>();
    // Follow only the goals explicit sudo setup invokes, including their
    // ordinary prerequisite recipes. Historical Makefiles also contain gate
    // goals, but sudo run-fast does not execute those as root.
    let mut recipes = BTreeMap::<String, Vec<&str>>::new();
    let mut dependencies = BTreeMap::<String, Vec<&str>>::new();
    let mut targets = Vec::<String>::new();
    for line in makefile.lines().take_while(|line| *line != "else") {
        if line.starts_with('\t') {
            for target in &targets {
                recipes.entry(target.clone()).or_default().push(line);
            }
        } else if let Some((names, prerequisites)) = line.split_once(':') {
            targets = names
                .split_whitespace()
                .filter(|name| !name.starts_with('.') && !name.contains('='))
                .map(str::to_owned)
                .collect();
            for target in &targets {
                dependencies.insert(target.clone(), prerequisites.split_whitespace().collect());
            }
        } else if !line.trim().is_empty() && !line.starts_with('#') {
            targets.clear();
        }
    }
    let mut goals = vec!["run", "run-fast"];
    let mut reached = BTreeSet::new();
    while let Some(goal) = goals.pop() {
        if !reached.insert(goal) {
            continue;
        }
        goals.extend(dependencies.get(goal).into_iter().flatten().copied());
        for word in recipes
            .get(goal)
            .into_iter()
            .flatten()
            .flat_map(|line| line.split_whitespace())
        {
            let path = word
                .trim_start_matches('@')
                .trim_matches(['\'', '"'])
                .trim_start_matches("./");
            if path.starts_with("scripts/")
                && (path.ends_with(".sh") || path.ends_with(".py"))
                && tree.entries().contains_key(path)
            {
                shell_roots.push(path.to_owned());
            }
        }
    }
    let mut python_roots = Vec::new();
    let mut visited = BTreeSet::new();
    while let Some(path) = shell_roots.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        closure.insert(path.clone());
        let script = read_source(tree, &path)?;
        for word in shell_commands(&script)
            .iter()
            .filter(|line| !line.split_whitespace().any(|word| word == "as_user"))
            .flat_map(|line| line.split_whitespace())
        {
            let candidate = word
                .trim_matches(['\'', '"'])
                .trim_start_matches("$ROOT/")
                .trim_start_matches("./");
            if candidate.ends_with(".py") && tree.entries().contains_key(candidate) {
                python_roots.push(candidate.to_owned());
            } else if candidate.ends_with(".sh") && tree.entries().contains_key(candidate) {
                shell_roots.push(candidate.to_owned());
            }
        }
    }
    let mut producers = Vec::new();
    for path in &python_roots {
        let source = read_source(tree, path)?;
        // The receiver's actual account command names its raw-source producer.
        // Discover its literal path; never execute revision Python.
        for candidate in tree.entries().keys().filter(|path| path.ends_with(".py")) {
            if source.contains(&format!("\"{candidate}\""))
                || source.contains(&format!("'{candidate}'"))
            {
                producers.push(candidate.clone());
            }
        }
    }
    python_module_closure(tree, python_roots, "root setup entry", closure)?;
    for producer in producers {
        // Runs as account but emits bytes root executes, so its imports enter root closure.
        python_module_closure(
            tree,
            vec![producer.clone()],
            "root artifact producer",
            closure,
        )?;
        let source = read_source(tree, &producer)?;
        for (kind, declaration) in
            python_declarations(&source).map_err(SourceWalkRefusal::from_source)?
        {
            if kind != "RootSetupSources" {
                continue;
            }
            closure.insert(declaration.clone());
            let manifest: SetupSources = serde_json::from_str(&read_source(tree, &declaration)?)
                .context("read staged root sources")
                .map_err(SourceWalkRefusal::from_source)?;
            if manifest.version != 1 || manifest.files.is_empty() || manifest.files.len() > 32 {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "unsupported root setup declaration"
                )));
            }
            for file in manifest.files {
                validate_python_source(&file.source).map_err(SourceWalkRefusal::from_source)?;
                if !file.root
                    || file.name.contains('/')
                    || file.name.is_empty()
                    || !tree.entries().contains_key(&file.source)
                {
                    return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                        "invalid root setup source"
                    )));
                }
                closure.insert(file.source);
            }
            for imported in python_imports(tree, &producer, &source)? {
                let imported_source = read_source(tree, &imported)?;
                if imported_source.contains("class RootSetupSources") {
                    closure.insert(imported);
                }
            }
        }
    }
    Ok(())
}

fn binary_closure<T: RevisionTree>(
    tree: &T,
    root_only: bool,
    explain: bool,
) -> Result<BinaryClosure> {
    binary_closure_of(tree, root_only, explain, Programs::All)
}

/// Which of the standing programs a walk starts from. Every caller but the
/// scheduler's restart asks about all of them together.
#[derive(Clone, Copy)]
enum Programs<'a> {
    All,
    /// The one program rooted at this source, alone: no other standing
    /// binary and no declared native program.
    Only(&'a str),
    Except(&'a str),
}

impl Programs<'_> {
    fn chooses(self, binary: &StandingBinary) -> bool {
        match self {
            Self::All => true,
            Self::Only(source) => binary.sources.contains(&source),
            Self::Except(source) => !binary.sources.contains(&source),
        }
    }
}

fn binary_closure_of<T: RevisionTree>(
    tree: &T,
    root_only: bool,
    explain: bool,
    programs: Programs<'_>,
) -> Result<BinaryClosure> {
    let entries = tree.entries();
    let physical_boundary = entries.contains_key("root/boundary-v1.json");
    if physical_boundary {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Boundary {
            version: u32,
        }
        let marker: Boundary = serde_json::from_slice(&tree.read("root/boundary-v1.json")?)
            .map_err(|error| SourceWalkRefusal::from_source(error.into()))?;
        if marker.version != 1 || !entries.contains_key("root/Cargo.toml") {
            return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                "unsupported physical root boundary"
            )));
        }
        if root_only {
            return Ok(BinaryClosure {
                paths: entries
                    .keys()
                    .filter(|path| path.starts_with("root/") || is_root_entry_makefile(path))
                    .cloned()
                    .collect(),
                reached_from: explain.then(BTreeMap::new),
                #[cfg(test)]
                modules: BTreeSet::new(),
            });
        }
    }
    let (native_declaration, native) = native_programs(tree)?;
    let mut roots = Vec::new();
    for binary in STANDING_BINARIES.iter().filter(|binary| {
        programs.chooses(binary)
            && (!physical_boundary || binary.required)
            && (!root_only
                || (binary.runs_as_root
                    && !binary.sources.iter().any(|source| {
                        native
                            .iter()
                            .any(|program| program.source == *source && !program.root)
                    })))
    }) {
        if let Some(root) = binary.located(entries)? {
            roots.push((binary, root));
        }
    }
    let crates = local_crates(tree)?;
    // A package holding a standing binary is built for that binary, whatever
    // tables name it, so it is never one only tests are built from.
    let binary_packages = roots
        .iter()
        .filter_map(|(_, root)| innermost_package(&crates, root))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let test_only = test_only_crates(tree)?;
    let mut walk = Walk {
        tree,
        root_library: Library {
            modules: BTreeMap::new(),
            names: Vec::new(),
            imports: import_roots(&[ROOT_LIBRARY.to_owned()]),
        },
        local_crates: crates
            .into_iter()
            .filter(|local| {
                !test_only.contains(&local.rust_name) || binary_packages.contains(&local.path)
            })
            .collect(),
        packages: BTreeMap::new(),
        root_dependents: BTreeMap::new(),
        sources: BTreeMap::new(),
        rust_sources: BTreeMap::new(),
        reached_from: explain.then(BTreeMap::new),
        closure: if physical_boundary {
            entries
                .keys()
                .filter(|path| path.starts_with("root/"))
                .cloned()
                .collect()
        } else {
            BTreeSet::new()
        },
        queue: Vec::new(),
        root_package_admitted: false,
    };

    let python_roots = roots
        .iter()
        .filter_map(|(_, root)| root.ends_with(".py").then_some(*root))
        .collect::<Vec<_>>();
    python_host_package_closure(tree, &python_roots, root_only, &mut walk.closure)?;
    let shell_roots = roots
        .iter()
        .filter_map(|(_, root)| root.ends_with(".sh").then_some(*root))
        .collect::<Vec<_>>();
    if root_only {
        root_setup_closure(tree, &shell_roots, &mut walk.closure)?;
    }
    let root_binary_is_compiled = roots.iter().any(|(_, root)| root.starts_with("src/"));
    let python_recipes = roots
        .iter()
        .flat_map(|(binary, _)| binary.build_inputs.iter())
        .filter(|input| input.ends_with(".py"))
        .map(|input| (*input).to_owned())
        .collect::<Vec<_>>();
    for (binary, root) in roots {
        if root == "sdscheduler/Makefile" {
            for path in entries.keys() {
                if path.starts_with("sdscheduler/")
                    && !path.starts_with("sdscheduler/tests/")
                    && !is_test_job_mapping(path)
                {
                    walk.closure.insert(path.clone());
                }
            }
        } else if !root.ends_with(".py") && !root.ends_with(".sh") {
            walk.closure.insert(root.to_owned());
            walk.queue.push(ModuleFile::beside_file(root));
        }
        for input in binary.build_inputs {
            if !entries.contains_key(*input) {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "standing binary {root} is missing its build input {input}"
                )));
            }
            walk.closure.insert((*input).to_owned());
        }
        if root != "sdscheduler/Makefile" {
            if let Some(package) = walk.package_containing(root).map(str::to_owned) {
                walk.enter_binary_package(&package, root)?;
            }
        }
    }
    if root_only {
        python_module_closure(
            tree,
            python_recipes,
            "native compiler recipe",
            &mut walk.closure,
        )?;
    }
    let mut root_package_built = !root_only || root_binary_is_compiled;
    for program in native.iter().filter(|program| {
        !matches!(programs, Programs::Only(_))
            && (!physical_boundary || !program.root)
            && (!root_only || program.root)
    }) {
        if let Some(declaration) = native_declaration {
            walk.closure.insert(declaration.to_owned());
        }
        walk.closure.insert(program.source.clone());
        let directory = program.manifest.strip_suffix("/Cargo.toml").unwrap_or("");
        if directory.is_empty() {
            root_package_built = true;
            walk.queue.push(ModuleFile::beside_file(&program.source));
        } else {
            walk.queue.push(
                ModuleFile::beside_file(&program.source).compiled_in(&Some(directory.to_owned())),
            );
            walk.enter_binary_package(directory, &program.source)?;
            root_package_built |= walk.root_imports_of(directory)?.is_some();
        }
    }
    if root_only {
        python_module_closure(
            tree,
            native
                .iter()
                .filter(|program| !root_only || program.root)
                .filter_map(|program| program.compiler_recipe.clone())
                .collect(),
            "native program compiler",
            &mut walk.closure,
        )?;
    }
    if root_package_built {
        walk.admit_root_package()?;
    }
    for path in entries.keys() {
        if selects_the_compiler(path) {
            walk.closure.insert(path.clone());
        }
    }

    let mut visited = BTreeSet::new();
    while let Some(module) = walk.queue.pop() {
        // Key on `ModuleFile` (not path) because `#[path]` and ordinary loads differ in child
        // search.
        if !visited.insert(module.clone()) {
            continue;
        }
        walk.visit(&module)?;
    }

    Ok(BinaryClosure {
        paths: walk.closure,
        reached_from: walk.reached_from,
        #[cfg(test)]
        modules: visited,
    })
}

/// Discover declarations through assembly imports without confusing account
/// tooling with the installed program. Nothing from the revision is executed.
fn python_host_package_closure<T: RevisionTree>(
    tree: &T,
    roots: &[&str],
    root_only: bool,
    closure: &mut BTreeSet<String>,
) -> Result<()> {
    let mut pending = roots
        .iter()
        .map(|root| (*root).to_owned())
        .collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    let mut declarations = Vec::new();
    let mut sources = BTreeMap::new();
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let source = read_source(tree, &path)?;
        pending.extend(python_imports(tree, &path, &source)?);
        declarations.extend(
            python_declarations(&source)
                .with_context(|| format!("read package declarations in {path}"))
                .map_err(SourceWalkRefusal::from_source)?,
        );
        sources.insert(path, source);
    }
    let manifests = declarations
        .iter()
        .any(|(kind, _)| kind == "HostPackageSources");
    let mut runtime = Vec::new();
    for (kind, declared) in declarations {
        if kind == "HostPackageSources" {
            closure.insert(declared.clone());
            if !tree.entries().contains_key(&declared) {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "host package manifest {declared} is absent"
                )));
            }
            let manifest: HostPackageManifest =
                serde_json::from_str(&read_source(tree, &declared)?)
                    .context("invalid host package source manifest")
                    .map_err(SourceWalkRefusal::from_source)?;
            if manifest.version != 1 || manifest.files.is_empty() {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "unsupported host package source manifest {declared}"
                )));
            }
            for file in manifest.files {
                validate_python_source(&file.source).map_err(SourceWalkRefusal::from_source)?;
                validate_python_source(&file.path).map_err(SourceWalkRefusal::from_source)?;
                let valid = match (file.mode, file.desktop_account_access.as_deref()) {
                    (0o644 | 0o755, None) => true,
                    (0o700, Some("r--" | "r-x")) => file.root,
                    _ => false,
                };
                if !valid {
                    return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                        "invalid installed mode or desktop account grant in host package manifest {declared}"
                    )));
                }
                if root_only && !file.root {
                    continue;
                }
                if !tree.entries().contains_key(&file.source) {
                    return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                        "host package source {} is absent",
                        file.source
                    )));
                }
                admit_standing_input(&file.source, &declared)?;
                closure.insert(file.source.clone());
                // The console entry has no extension, but it is still Python.
                if file.source.ends_with(".py")
                    || read_source(tree, &file.source)?.starts_with("#!/usr/bin/python3")
                {
                    runtime.push(file.source);
                }
            }
        } else {
            runtime.extend(python_source_files(tree, &declared)?);
        }
    }
    if !manifests {
        // Keep legacy inline recipe text in closure for revisions predating separated declarations.
        // Only packaging bodies supply checkout-root paths (a runtime census's root / name is a
        // kernel path, not source).
        for (path, source) in sources {
            closure.insert(path.clone());
            for line in python_legacy_recipe_lines(&source) {
                // Imported account tools may use a kernel/output root. Only
                // their literal, tracked source references supply legacy edges.
                let recipe = roots.contains(&path.as_str())
                    || source.lines().any(|line| {
                        line.starts_with("def files(") || line.starts_with("def kernel_files(")
                    });
                if !recipe && !line.contains("root / \"") && !line.contains("root / '") {
                    continue;
                }
                if !recipe {
                    let (_, argument) = line.split_once("root /").expect("literal root expression");
                    let (prefix, _) =
                        python_literal(argument).map_err(SourceWalkRefusal::from_source)?;
                    if !tree
                        .entries()
                        .keys()
                        .any(|p| p == &prefix || p.starts_with(&format!("{prefix}/")))
                    {
                        continue;
                    }
                }
                for declared in python_root_sources(line)
                    .with_context(|| format!("read legacy package source in {path}: {line}"))
                    .map_err(SourceWalkRefusal::from_source)?
                {
                    if tree.entries().contains_key(&declared) {
                        admit_standing_input(&declared, &path)?;
                        closure.insert(declared.clone());
                        if declared.ends_with(".py") {
                            runtime.push(declared);
                        }
                    } else if recipe
                        || tree
                            .entries()
                            .keys()
                            .any(|p| p.starts_with(&format!("{declared}/")))
                    {
                        runtime.extend(python_source_files(tree, &declared)?);
                    }
                }
            }
        }
    }
    python_module_closure(tree, runtime, "installed Python", closure)
}

/// A compiler recipe's imported code can change the executable it emits, even
/// when the compiler runs as the account. Follow its real imports just as for
/// an installed Python program; declarations alone describe neither graph.
fn python_module_closure<T: RevisionTree>(
    tree: &T,
    mut pending: Vec<String>,
    origin: &str,
    closure: &mut BTreeSet<String>,
) -> Result<()> {
    let mut visited = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        admit_standing_input(&path, origin)?;
        closure.insert(path.clone());
        pending.extend(python_imports(tree, &path, &read_source(tree, &path)?)?);
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HostPackageManifest {
    version: u32,
    files: Vec<HostPackageFile>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HostPackageFile {
    source: String,
    path: String,
    root: bool,
    // Assembly alone renders templates; classification reads source bytes.
    #[serde(default = "host_mode_default")]
    mode: u16,
    #[serde(default)]
    desktop_account_access: Option<String>,
    #[serde(default = "host_template_default", rename = "template")]
    #[allow(dead_code)]
    is_template: bool,
}

fn host_template_default() -> bool {
    true
}
fn host_mode_default() -> u16 {
    0o644
}

fn python_source_files<T: RevisionTree>(tree: &T, declared: &str) -> Result<Vec<String>> {
    let files = tree
        .entries()
        .keys()
        .filter(|p| {
            p.ends_with(".py") && (p.as_str() == declared || p.starts_with(&format!("{declared}/")))
        })
        .cloned()
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
            "Python package source {declared} is absent"
        )));
    }
    Ok(files)
}

fn python_imports<T: RevisionTree>(tree: &T, path: &str, source: &str) -> Result<Vec<String>> {
    let base = path.rsplit_once('/').map_or("", |(base, _)| base);
    let mut paths = BTreeSet::new();
    for (line, code) in python_code_lines(source) {
        let line = line.trim();
        let code = code.trim();
        let modules = if code.starts_with("from ") {
            line.strip_prefix("from ")
                .and_then(|s| s.split_once(" import ").map(|(m, _)| vec![m]))
                .unwrap_or_default()
        } else if code.starts_with("import ") {
            line[7..]
                .split(',')
                .filter_map(|m| m.split_whitespace().next())
                .collect()
        } else {
            Vec::new()
        };
        for module in modules {
            let dots = module.chars().take_while(|c| *c == '.').count();
            let relative = format!(
                "{}{}",
                "../".repeat(dots.saturating_sub(1)),
                module[dots..].replace('.', "/")
            );
            let local = relative_to_tree(base, &relative)
                .context("Python import leaves the source tree")
                .map_err(SourceWalkRefusal::from_source)?;
            let local = local.trim_end_matches('/');
            let parts = local.split('/').collect::<Vec<_>>();
            for count in 1..=parts.len() {
                let init = format!("{}/__init__.py", parts[..count].join("/"));
                if tree.entries().contains_key(&init) {
                    paths.insert(init);
                }
            }
            paths.extend(
                tree.entries()
                    .keys()
                    .filter(|path| {
                        *path == &format!("{local}.py")
                            || (path.starts_with(&format!("{local}/")) && path.ends_with(".py"))
                    })
                    .cloned(),
            );
        }
    }
    Ok(paths.into_iter().collect())
}

/// Mask strings and comments while preserving offsets. This prevents a docstring
/// or embedded installed script from masquerading as an assembly declaration.
fn python_code_lines(source: &str) -> Vec<(&str, String)> {
    let mut quote = None;
    let mut triple = false;
    let mut escaped = false;
    source
        .lines()
        .map(|line| {
            let bytes = line.as_bytes();
            let mut code = bytes.to_vec();
            let mut i = 0;
            while i < bytes.len() {
                if let Some(q) = quote {
                    code[i] = b' ';
                    if escaped {
                        escaped = false;
                        i += 1;
                        continue;
                    }
                    if bytes[i] == b'\\' {
                        escaped = true;
                        i += 1;
                        continue;
                    }
                    if bytes[i] == q && (!triple || bytes.get(i..i + 3) == Some(&[q, q, q])) {
                        let count = if triple { 3 } else { 1 };
                        code[i..i + count].fill(b' ');
                        i += count;
                        quote = None;
                    } else {
                        i += 1;
                    }
                } else if bytes[i] == b'#' {
                    code[i..].fill(b' ');
                    break;
                } else if matches!(bytes[i], b'\'' | b'"') {
                    let q = bytes[i];
                    triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                    quote = Some(q);
                    let count = if triple { 3 } else { 1 };
                    code[i..i + count].fill(b' ');
                    i += count;
                } else {
                    i += 1;
                }
            }
            if !triple {
                quote = None;
                escaped = false;
            }
            (line, String::from_utf8(code).expect("mask preserves UTF-8"))
        })
        .collect()
}

fn validate_python_source(declared: &str) -> Result<()> {
    ensure!(
        !declared.is_empty()
            && !declared.contains(['\'', '"', '\\', '\0'])
            && !declared
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            && relative_to_tree("", declared).as_deref() == Some(declared),
        "unsafe Python package source"
    );
    Ok(())
}

fn python_literal(argument: &str) -> Result<(String, &str)> {
    let argument = argument.trim_start();
    let quote = argument
        .chars()
        .next()
        .context("empty Python source declaration")?;
    ensure!(
        matches!(quote, '\'' | '"'),
        "Python package source must be a literal"
    );
    let end = argument[1..]
        .find(quote)
        .context("unterminated Python source literal")?
        + 1;
    let declared = &argument[1..end];
    validate_python_source(declared)?;
    Ok((declared.to_owned(), &argument[end + 1..]))
}

fn python_declarations(source: &str) -> Result<Vec<(String, String)>> {
    let mut result = Vec::new();
    let lines = python_code_lines(source);
    let compact = lines
        .iter()
        .flat_map(|(_, code)| code.chars().filter(|c| !c.is_whitespace()))
        .collect::<String>();
    ensure!(
        !compact.contains("Path(root,") && !compact.contains("root.joinpath("),
        "Path(root, ...) and root.joinpath(...) require an explicit package source declaration"
    );
    for (line, code) in lines {
        let trimmed = code.trim_start();
        if trimmed.starts_with("from ") {
            for kind in [
                "PythonPackageSources",
                "HostPackageSources",
                "RootSetupSources",
            ] {
                for start in python_identifiers(&code, kind) {
                    ensure!(
                        !code[start + kind.len()..].trim_start().starts_with("as "),
                        "aliased package source constructors are unsupported"
                    );
                }
            }
            ensure!(
                !trimmed.starts_with("from host_python_package import *"),
                "wildcard package source imports are unsupported"
            );
        }
        if ["from ", "import ", "class ", "def "]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        {
            continue;
        }
        for kind in [
            "PythonPackageSources",
            "HostPackageSources",
            "RootSetupSources",
        ] {
            for start in python_identifiers(&code, kind) {
                let argument = line[start + kind.len()..]
                    .trim_start()
                    .strip_prefix('(')
                    .context("Python package source constructor must have a literal argument")?;
                let (declared, rest) = python_literal(argument)?;
                ensure!(
                    rest.trim_start().starts_with(')'),
                    "Python package declaration must be one literal constructor"
                );
                result.push((kind.to_owned(), declared));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
fn python_package_declaration(line: &str) -> Result<Option<String>> {
    Ok(python_declarations(line)?
        .into_iter()
        .find(|(kind, _)| kind == "PythonPackageSources")
        .map(|(_, source)| source))
}

fn python_legacy_recipe_lines(source: &str) -> Vec<&str> {
    let lines = python_code_lines(source);
    let has_files = lines.iter().any(|(_, code)| {
        code.trim_start().starts_with("def files(")
            || code.trim_start().starts_with("def kernel_files(")
    });
    let mut active = !has_files;
    let mut host_census = false;
    lines
        .into_iter()
        .filter_map(|(line, code)| {
            if code.starts_with("def ") {
                host_census = line.contains("Path(\"/\")") || line.contains("Path('/')");
            }
            if has_files && code.starts_with("def ") {
                active = code.starts_with("def files(") || code.starts_with("def kernel_files(");
            }
            (active && !host_census && !code.trim().is_empty()).then_some(line)
        })
        .collect()
}

/// Historical Path forms are understood only in recipe bodies. Computed
/// operands refuse instead of hiding an edge; a runtime filesystem variable
/// elsewhere in an old service is deliberately not a recipe expression.
fn python_identifiers<'a>(code: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    occurrences(code, name).filter(move |start| {
        !code[start + name.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

fn python_root_sources(line: &str) -> Result<Vec<String>> {
    let code = python_code_lines(line).pop().unwrap().1;
    let mut result = Vec::new();
    for start in python_identifiers(&code, "root") {
        let tail = line[start + 4..].trim_start();
        if let Some(mut argument) = tail.strip_prefix('/') {
            let (mut declared, rest) = python_literal(argument)?;
            argument = rest.trim_start();
            while let Some(next) = argument.strip_prefix('/') {
                let (part, rest) = python_literal(next)?;
                declared.push('/');
                declared.push_str(&part);
                argument = rest.trim_start();
            }
            result.push(declared);
        } else if tail.starts_with(".joinpath")
            || (tail.starts_with(',') && code[..start].trim_end().ends_with("Path("))
        {
            bail!("Path(root, ...) and root.joinpath(...) require an explicit package source declaration");
        }
    }
    Ok(result)
}

struct Walk<'a, T: RevisionTree> {
    tree: &'a T,
    root_library: Library,
    local_crates: Vec<LocalCrate>,
    packages: BTreeMap<String, Package>,
    /// Every local package whose files the walk has asked about, by
    /// directory: the paths those files name the root library's modules by
    /// when its manifest depends on the root package, else `None`.
    root_dependents: BTreeMap<String, Option<Vec<String>>>,
    sources: BTreeMap<String, Rc<str>>,
    rust_sources: BTreeMap<String, Rc<RustSource>>,
    reached_from: Option<BTreeMap<String, String>>,
    closure: BTreeSet<String>,
    queue: Vec<ModuleFile>,
    root_package_admitted: bool,
}

enum Package {
    /// Its manifest, its crate root, its build script with what the script
    /// reads, and those modules of its library that reached code names.
    Modules {
        library: Library,
        reached: BTreeSet<String>,
    },
    Whole,
}

struct Library {
    /// Every top-level module the crate root declares for a build a binary
    /// can have, with the files that may hold it.
    modules: BTreeMap<String, Vec<ModuleFile>>,
    names: Vec<String>,
    /// The paths the library's own source names those modules by.
    imports: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CrateRequest {
    /// Its library, and those of these names that are top-level modules of
    /// it. A name that is no module is an item of the crate root, which comes
    /// with the library.
    Modules(BTreeSet<String>),
    /// Every file in it, because the walk cannot tell which of its modules
    /// the code reaches.
    Whole,
}

impl CrateRequest {
    fn merge(&mut self, other: Self) {
        match other {
            Self::Whole => *self = Self::Whole,
            Self::Modules(theirs) => {
                if let Self::Modules(mine) = self {
                    mine.extend(theirs);
                }
            }
        }
    }
}

/// What a package entered module by module brings with it whatever its users
/// name.
struct Entry {
    library: Library,
    /// The manifest, the crate root and the build script, to be read.
    files: Vec<ModuleFile>,
    /// What the build script declares it reads.
    inputs: Vec<String>,
    /// Modules every user compiles in without naming them: those its crate
    /// root declares `#[macro_use]`, and those defining an exported macro.
    always: BTreeSet<String>,
}

impl<T: RevisionTree> Walk<'_, T> {
    fn admit_root_package(&mut self) -> Result<()> {
        if self.root_package_admitted {
            return Ok(());
        }
        self.root_package_admitted = true;
        if self.tree.entries().contains_key("src/lib.rs") {
            let facts = self.rust_source("src/lib.rs")?;
            for declaration in parse_declarations(&facts, &ModuleFile::beside_file("src/lib.rs"))
                .map_err(SourceWalkRefusal::from_source)?
            {
                if !declaration.test_only {
                    self.root_library
                        .modules
                        .entry(declaration.name)
                        .or_default()
                        .extend(declaration.files);
                }
            }
            self.root_library.names = self.root_library.modules.keys().cloned().collect();
        }

        for input in STANDING_BUILD_INPUTS {
            if self.tree.entries().contains_key(input) {
                self.closure.insert(input.to_owned());
            }
        }
        // Controller's `build.rs` embeds third-party notices via Python dynamically, invisible to
        // static walk.
        let notice_inputs = self
            .tree
            .entries()
            .keys()
            .filter(|path| desktop_notice_input(path))
            .cloned()
            .collect::<Vec<_>>();
        self.closure.extend(notice_inputs);
        // Build-script-read files (e.g. config/host-requirements.json) are compiled in directly,
        // whereas declared directories (e.g. protocols) only trigger Cargo rebuilds and still have
        // their individual files resolved via walk edges.
        if self.tree.entries().contains_key("build.rs") {
            let script = self.source("build.rs")?;
            let mut inputs = build_script_inputs(&script);
            inputs.extend(
                documented_build_script_inputs(self.tree, &script, "")
                    .map_err(SourceWalkRefusal::from_source)?,
            );
            for declared in inputs {
                if !self.tree.entries().contains_key(&declared) {
                    continue;
                }
                if !could_be_a_standing_input(&declared) {
                    return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "build.rs reads {declared}, which the standing-input prefilter would skip; \
                     move it below src/ or widen could_be_a_standing_input"
                )));
                }
                self.closure.insert(declared);
            }
        }
        if self.tree.entries().contains_key("Cargo.toml") {
            self.queue.push(ModuleFile::ordinary("Cargo.toml"));
        }
        // The crate root is read for its references like any other reached file;
        // only its `mod` declarations are ignored, which `module_edges` does by
        // looking for uses rather than declarations.
        if self.tree.entries().contains_key("src/lib.rs") {
            self.queue
                .push(ModuleFile::library_root("src/lib.rs", None));
        }
        Ok(())
    }

    fn source(&mut self, path: &str) -> Result<Rc<str>> {
        if let Some(source) = self.sources.get(path) {
            return Ok(source.clone());
        }
        let source: Rc<str> = read_source(self.tree, path)?.into();
        self.sources.insert(path.to_owned(), source.clone());
        Ok(source)
    }

    fn rust_source(&mut self, path: &str) -> Result<Rc<RustSource>> {
        if let Some(source) = self.rust_sources.get(path) {
            return Ok(source.clone());
        }
        let source = Rc::new(
            RustSource::new(self.source(path)?)
                .with_context(|| format!("read Rust tokens in {path}"))
                .map_err(SourceWalkRefusal::from_source)?,
        );
        self.rust_sources.insert(path.to_owned(), source.clone());
        Ok(source)
    }

    fn admit(&mut self, path: &str, reader: &str, file: Option<ModuleFile>) -> Result<()> {
        admit_standing_input(path, reader)?;
        if let Some(reached_from) = &mut self.reached_from {
            reached_from
                .entry(path.to_owned())
                .or_insert_with(|| reader.to_owned());
        }
        self.closure.insert(path.to_owned());
        self.queue.extend(file);
        Ok(())
    }

    fn visit(&mut self, module: &ModuleFile) -> Result<()> {
        let tree = self.tree;
        let entries = tree.entries();
        let path = module.path.as_str();
        let source = self.source(path)?;
        let facts = path
            .ends_with(".rs")
            .then(|| self.rust_source(path))
            .transpose()?;
        let references = facts.as_ref().map(|facts| facts.references());
        let references = references.as_deref().unwrap_or(&source);
        let package = module
            .compilation
            .clone()
            .or_else(|| self.package_containing(path).map(str::to_owned));
        // The root package's own files name its library's modules, and so do
        // the Rust files of every package built from it, a standing binary's
        // own package among them.
        let dependent_imports = match &package {
            Some(package) if path.ends_with(".rs") => self.root_imports_of(package)?,
            _ => None,
        };
        let root_imports = if path.starts_with("src/") && module.compilation.is_none() {
            Some(&self.root_library.imports)
        } else {
            dependent_imports.as_ref()
        };
        let reached_root_modules = root_imports
            .map(|imports| module_edges(references, &self.root_library.names, imports))
            .unwrap_or_default();
        for name in reached_root_modules {
            for reached in self.root_library.modules[&name].clone() {
                if entries.contains_key(&reached.path) {
                    self.admit(&reached.path, path, Some(reached.clone()))?;
                }
            }
        }
        if let Some(package) = &module.namespace {
            if let Some(Package::Modules { library, .. }) = self.packages.get(package) {
                let used = module_edges(references, &library.names, &library.imports);
                self.reach(
                    package,
                    CrateRequest::Modules(used.into_iter().collect()),
                    path,
                )?;
            }
        }
        let submodules = match &facts {
            Some(facts) => submodule_edges_from(facts, module)?,
            None => Submodules::default(),
        };
        for submodule in submodules.compiled {
            if entries.contains_key(&submodule.path) {
                let reached_path = submodule.path.clone();
                self.admit(
                    &reached_path,
                    path,
                    Some(
                        submodule
                            .within(&module.namespace)
                            .compiled_in(&module.compilation),
                    ),
                )?;
            }
        }
        // A procedural macro resolves a description's literal path from the
        // manifest directory of the crate expanding it, which for the root
        // package is the repository's.
        for protocol in facts.as_ref().map_or_else(Vec::new, |facts| {
            facts.literals().flat_map(protocol_edges).collect()
        }) {
            let in_package = package.as_ref().map(|dir| format!("{dir}/{protocol}"));
            for candidate in [Some(protocol), in_package].into_iter().flatten() {
                if entries.contains_key(&candidate) {
                    self.admit(&candidate, path, None)?;
                }
            }
        }
        for included in facts
            .as_ref()
            .map_or_else(
                || Ok(Vec::new()),
                |facts| include_edges_from(&source, facts, path),
            )
            .with_context(|| format!("read include tokens in {path}"))
            .map_err(SourceWalkRefusal::from_source)?
        {
            if entries.contains_key(&included) {
                let file = included.ends_with(".rs").then(|| {
                    ModuleFile::ordinary(included.clone())
                        .within(&module.namespace)
                        .compiled_in(&module.compilation)
                });
                self.admit(&included, path, file)?;
            }
        }
        let mut requests = if path.ends_with("Cargo.toml") {
            manifest_crate_edges(&source, path, &self.local_crates)?
        } else {
            local_crate_references(references, &self.local_crates)
        };
        if !path.ends_with("Cargo.toml") {
            if let Some(compilation) = &module.compilation {
                let manifest_path = format!("{compilation}/Cargo.toml");
                let manifest = self.source(&manifest_path)?;
                let declared = manifest_crate_edges(&manifest, &manifest_path, &self.local_crates)?
                    .into_iter()
                    .map(|(package, _)| package)
                    .collect::<BTreeSet<_>>();
                // Files borrowed via `#[path]` may name optional crates absent from the borrowing
                // package.
                requests
                    .retain(|(package, _)| package == compilation || declared.contains(package));
            }
        }
        for (package, request) in requests {
            self.reach(&package, request, path)?;
        }
        Ok(())
    }

    fn package_containing(&self, path: &str) -> Option<&str> {
        innermost_package(&self.local_crates, path)
    }

    /// Enters a standing binary's non-root package: includes its manifest and build-script inputs,
    /// while its modules are reached only from the binary's crate root and nothing else in the
    /// package is built.
    fn enter_binary_package(&mut self, directory: &str, reader: &str) -> Result<()> {
        let base = format!("{directory}/");
        let manifest_path = format!("{base}Cargo.toml");
        let manifest = self.source(&manifest_path)?;
        let lock = format!("{base}Cargo.lock");
        if self.tree.entries().contains_key(&lock) {
            self.admit(&lock, reader, None)?;
        }
        let Some((script, inputs)) = self.build_script_entry(&manifest, &base)? else {
            self.packages.insert(directory.to_owned(), Package::Whole);
            return self.take_whole(directory, reader);
        };
        for input in &inputs {
            self.admit(input, reader, None)?;
        }
        self.admit(
            &manifest_path,
            reader,
            Some(
                ModuleFile::ordinary(manifest_path.clone())
                    .compiled_in(&Some(directory.to_owned())),
            ),
        )?;
        if let Some(file) = script {
            let path = file.path.clone();
            self.admit(
                &path,
                reader,
                Some(file.compiled_in(&Some(directory.to_owned()))),
            )?;
        }
        Ok(())
    }

    /// Import paths by which `directory`'s Rust files name the root library when built from the
    /// root package (`None` otherwise). Non-dev deps name the root by name or path to root, and
    /// alternate dependency keys add import paths.
    fn root_imports_of(&mut self, directory: &str) -> Result<Option<Vec<String>>> {
        if let Some(known) = self.root_dependents.get(directory) {
            return Ok(known.clone());
        }
        let base = format!("{directory}/");
        let manifest = self.source(&format!("{base}Cargo.toml"))?;
        let mut names = Vec::new();
        for naming in dependency_namings(&manifest)
            .into_iter()
            .filter(|naming| !naming.dev)
        {
            let by_name = naming.keys.iter().any(|key| key == ROOT_LIBRARY);
            let by_path = naming
                .paths
                .iter()
                .any(|path| relative_to_tree(&base, path).is_some_and(|path| path.is_empty()));
            if by_name || by_path {
                names.extend(naming.key.map(|key| key.replace('-', "_")));
                names.push(ROOT_LIBRARY.to_owned());
            }
        }
        names.sort();
        names.dedup();
        let imports = (!names.is_empty()).then(|| import_roots(&names));
        if imports.is_some() {
            self.admit_root_package()?;
        }
        self.root_dependents
            .insert(directory.to_owned(), imports.clone());
        Ok(imports)
    }

    fn reach(&mut self, directory: &str, request: CrateRequest, reader: &str) -> Result<()> {
        let mut request = request;
        if !self.packages.contains_key(directory) {
            let entry = match request {
                CrateRequest::Modules(_) => self.enter(directory)?,
                CrateRequest::Whole => None,
            };
            let Some(entry) = entry else {
                self.packages.insert(directory.to_owned(), Package::Whole);
                return self.take_whole(directory, reader);
            };
            for input in &entry.inputs {
                self.admit(input, reader, None)?;
            }
            for file in entry.files {
                let path = file.path.clone();
                self.admit(
                    &path,
                    reader,
                    Some(file.compiled_in(&Some(directory.to_owned()))),
                )?;
            }
            request.merge(CrateRequest::Modules(entry.always));
            self.packages.insert(
                directory.to_owned(),
                Package::Modules {
                    library: entry.library,
                    reached: BTreeSet::new(),
                },
            );
        }
        let files = match self.packages.get_mut(directory) {
            Some(Package::Modules { library, reached }) => match request {
                CrateRequest::Whole => None,
                CrateRequest::Modules(names) => Some(
                    names
                        .into_iter()
                        .filter(|name| {
                            library.modules.contains_key(name) && reached.insert(name.clone())
                        })
                        .flat_map(|name| library.modules[&name].clone())
                        .collect::<Vec<_>>(),
                ),
            },
            _ => Some(Vec::new()),
        };
        let Some(files) = files else {
            self.packages.insert(directory.to_owned(), Package::Whole);
            return self.take_whole(directory, reader);
        };
        let entries = self.tree.entries();
        for file in files {
            if entries.contains_key(&file.path) {
                let path = file.path.clone();
                self.admit(
                    &path,
                    reader,
                    Some(file.compiled_in(&Some(directory.to_owned()))),
                )?;
            }
        }
        Ok(())
    }

    fn take_whole(&mut self, directory: &str, reader: &str) -> Result<()> {
        let prefix = format!("{directory}/");
        let members = self
            .tree
            .entries()
            .keys()
            .filter(|member| member.starts_with(&prefix) && !is_test_job_mapping(member))
            .cloned()
            .collect::<Vec<_>>();
        for member in members {
            let file = (member.ends_with(".rs") || member.ends_with("/Cargo.toml"))
                .then(|| ModuleFile::ordinary(member.clone()));
            self.admit(&member, reader, file)?;
        }
        Ok(())
    }

    /// Returns `None` (take package whole) if the build script declares no `rerun-if-changed`
    /// inputs (so Cargo re-runs on any file change) or computes paths dynamically without stating
    /// them in literals or a declaration ([`documented_build_script_inputs`]).
    fn build_script_entry(
        &mut self,
        manifest: &str,
        base: &str,
    ) -> Result<Option<(Option<ModuleFile>, Vec<String>)>> {
        let tree = self.tree;
        let entries = tree.entries();
        let Some(script) = build_script(manifest, base).filter(|path| entries.contains_key(path))
        else {
            return Ok(Some((None, Vec::new())));
        };
        let source = self.source(&script)?;
        if !source.contains("rerun-if-changed") {
            return Ok(None);
        }
        let documented = documented_build_script_inputs(tree, &source, base)
            .map_err(SourceWalkRefusal::from_source)?;
        if documented.is_empty() && build_script_computes_inputs(&source) {
            return Ok(None);
        }
        let inputs = build_script_inputs(&source)
            .iter()
            .filter_map(|input| relative_to_tree(base, input))
            .chain(documented)
            .filter(|input| entries.contains_key(input))
            .collect();
        Ok(Some((Some(ModuleFile::beside_file(script)), inputs)))
    }

    /// Returns `None` (take package whole) when the package has no library to link by module or its
    /// build script does not state what it reads ([`Walk::build_script_entry`]).
    fn enter(&mut self, directory: &str) -> Result<Option<Entry>> {
        let tree = self.tree;
        let entries = tree.entries();
        let base = format!("{directory}/");
        let manifest_path = format!("{base}Cargo.toml");
        let manifest = self.source(&manifest_path)?;
        let Some(root) = manifest_field(&manifest, "lib", "path")
            .map_or_else(
                || Some(format!("{base}src/lib.rs")),
                |path| relative_to_tree(&base, &path),
            )
            .filter(|root| entries.contains_key(root))
        else {
            return Ok(None);
        };
        let mut files = vec![
            ModuleFile::ordinary(manifest_path),
            ModuleFile::library_root(root.clone(), Some(directory.to_owned())),
        ];
        let Some((script, inputs)) = self.build_script_entry(&manifest, &base)? else {
            return Ok(None);
        };
        files.extend(script);

        let namespace = Some(directory.to_owned());
        let mut modules = BTreeMap::<String, Vec<ModuleFile>>::new();
        let mut always = BTreeSet::new();
        let root_source = self.rust_source(&root)?;
        for declaration in parse_declarations(&root_source, &ModuleFile::beside_file(root.clone()))
            .map_err(SourceWalkRefusal::from_source)?
        {
            if declaration.test_only {
                continue;
            }
            if declaration.macro_use {
                always.insert(declaration.name.clone());
            }
            modules.entry(declaration.name).or_default().extend(
                declaration
                    .files
                    .into_iter()
                    .map(|file| file.within(&namespace)),
            );
        }
        for (name, module_files) in &modules {
            if !always.contains(name) && self.exports_macros(module_files)? {
                always.insert(name.clone());
            }
        }
        let names = local_names(&self.local_crates, directory);
        Ok(Some(Entry {
            library: Library {
                names: modules.keys().cloned().collect(),
                modules,
                imports: import_roots(&names),
            },
            files,
            inputs,
            always,
        }))
    }

    /// Whether the module tree in `files` defines a macro exported at its
    /// crate's root, which a user invokes by the crate's name alone, never
    /// naming the module that defines it.
    fn exports_macros(&mut self, files: &[ModuleFile]) -> Result<bool> {
        let tree = self.tree;
        let entries = tree.entries();
        let mut queue = files.to_vec();
        let mut seen = BTreeSet::new();
        while let Some(file) = queue.pop() {
            if !entries.contains_key(&file.path) || !seen.insert(file.clone()) {
                continue;
            }
            let source = self.source(&file.path)?;
            let facts = self.rust_source(&file.path)?;
            if facts.references().contains("macro_export") {
                return Ok(true);
            }
            queue.extend(submodule_edges_from(&facts, &file)?.compiled);
            queue.extend(
                include_edges_from(&source, &facts, &file.path)
                    .map_err(SourceWalkRefusal::from_source)?
                    .into_iter()
                    .filter(|included| included.ends_with(".rs"))
                    .map(ModuleFile::ordinary),
            );
        }
        Ok(false)
    }
}

/// Test Job mapping read only by `scripts/test_job_model.py`, never by Cargo; excluded so new app
/// `tjm.json` files beside shared crates don't block previews (verified not embedded via
/// [`the_real_tree_reaches_what_a_preview_leaves_standing`]).
fn is_test_job_mapping(path: &str) -> bool {
    path.rsplit('/').next() == Some("tjm.json")
}

/// Whether the third-party notice texts the controller embeds
/// (`seeddeskctl licenses`) are read from `path`. `build.rs` has
/// `scripts/third_party_notices.py` read them while it builds: from the
/// crates `Cargo.lock` names and, among the files `hashes(".", path)` selects
/// there, from those whose text becomes a notice in `_local_notices` — a
/// notice-named, Markdown, `CC*` or SPDX-named text below a `third-party`,
/// `fonts`, `fixtures`, `data` or `icons` directory of `crates/` (apps
/// excepted) or `third-party/`, and everything below a `license-evidence`
/// directory. Keep this in step with that script. Fonts and data contribute
/// no text, and a vendored source's copyright comments are read too but are
/// left to the walk's own edges: counting whole source files would make a
/// vendored test-only crate standing.
fn desktop_notice_input(path: &str) -> bool {
    const MATERIAL: [&str; 5] = ["third-party", "fonts", "fixtures", "data", "icons"];
    const SKIPPED: [&str; 3] = ["target", ".git", "__pycache__"];
    const OUTPUTS: [&str; 4] = [
        "inventory.json",
        "NOTICES.txt",
        "INVENTORY.md",
        "notice-texts.json",
    ];
    if path == "Cargo.lock" {
        return true;
    }
    if !(path.starts_with("crates/")
        || path.starts_with("third-party/")
        || path.starts_with("sdscheduler/"))
        || path.starts_with("crates/apps/")
        || is_test_job_mapping(path)
    {
        return false;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    let Some((name, directories)) = parts.split_last() else {
        return false;
    };
    if directories.iter().any(|part| SKIPPED.contains(part))
        || (directories == ["third-party"] && OUTPUTS.contains(name))
        || !parts.iter().any(|part| MATERIAL.contains(part))
    {
        return false;
    }
    directories.contains(&"license-evidence") || notice_text_name(name)
}

/// `notice_file`, the Markdown, `CC*` and `SPDX_LICENSE_TEXT` names of
/// `scripts/third_party_notices.py`, whose files are read as notice texts.
fn notice_text_name(name: &str) -> bool {
    const PREFIXES: [&str; 6] = [
        "license",
        "licence",
        "copying",
        "copyright",
        "notice",
        "authors",
    ];
    let leaf = name.to_ascii_lowercase();
    PREFIXES.iter().any(|prefix| leaf.starts_with(prefix))
        || leaf == "ofl.txt"
        || leaf
            .split(|c: char| matches!(c, '-' | '_' | '.') || c.is_whitespace())
            .any(|part| PREFIXES.contains(&part))
        || name.ends_with(".md")
        || name.starts_with("CC")
        || spdx_license_text(name)
}

fn spdx_license_text(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".txt") else {
        return false;
    };
    let mut segments = stem.split('-').collect::<Vec<_>>();
    let Some(version) = segments.pop() else {
        return false;
    };
    segments
        .first()
        .and_then(|first| first.chars().next())
        .is_some_and(|c| c.is_ascii_uppercase())
        && segments
            .iter()
            .all(|segment| !segment.is_empty() && segment.chars().all(|c| c.is_ascii_alphabetic()))
        && version
            .split('.')
            .all(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalCrate {
    rust_name: String,
    path: String,
}

/// Every repository package, wherever a path dependency or patch may lead.
/// Cargo's package and library names need not match the directory name.
fn local_crates<T: RevisionTree>(tree: &T) -> Result<Vec<LocalCrate>> {
    let mut crates = Vec::new();
    for manifest in tree.entries().keys().filter(|path| {
        path.ends_with("/Cargo.toml")
            && !path.starts_with("apps/")
            && !path.starts_with("app-repositories/")
    }) {
        let directory = manifest.strip_suffix("/Cargo.toml").unwrap();
        let source = read_source(tree, manifest)?;
        let directory_name = directory.rsplit('/').next().unwrap();
        let mut names = vec![directory_name.to_owned()];
        names.extend(package_name(&source));
        names.extend(manifest_name(&source, "lib"));
        names.sort();
        names.dedup();
        for name in names {
            crates.push(LocalCrate {
                rust_name: name.replace('-', "_"),
                path: directory.to_owned(),
            });
        }
    }
    Ok(crates)
}

fn innermost_package<'a>(crates: &'a [LocalCrate], path: &str) -> Option<&'a str> {
    crates
        .iter()
        .map(|local| local.path.as_str())
        .filter(|directory| {
            path.strip_prefix(directory)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|directory| directory.len())
}

fn admit_standing_input(input: &str, reader: &str) -> Result<()> {
    if !could_be_a_standing_input(input) {
        return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
            "{reader} reaches {input}, which the standing-input prefilter would skip; \
             widen could_be_a_standing_input"
        )));
    }
    Ok(())
}

struct DependencyNaming {
    keys: Vec<String>,
    paths: Vec<String>,
    dev: bool,
    /// The key source code names the dependency by: a dedicated
    /// `[…dependencies.<key>]` table's, else this line's own.
    key: Option<String>,
    renamed: bool,
    /// The table is a `[patch.…]`, which reaches whatever depends on the
    /// patched name, repository code or not.
    patch: bool,
}

/// Parses dependencies (including target/workspace tables and root patches) in the same
/// conservative textual form as test-only crate classification; continuation lines keep the
/// dedicated table's key while multiline inline-table paths resolve independently.
fn dependency_namings(source: &str) -> Vec<DependencyNaming> {
    let mut found = Vec::new();
    let mut table: Option<bool> = None;
    let mut patch = false;
    let mut table_key = Vec::new();
    for line in source.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let header = line.trim_matches(|c| c == '[' || c == ']');
            patch = header.starts_with("patch.");
            table = (header.contains("dependencies") || patch)
                .then(|| header.contains("dev-dependencies"));
            table_key = header
                .rsplit_once("dependencies.")
                .map(|(_, key)| key.trim_matches(['"', '\'']).to_owned())
                .into_iter()
                .collect();
        }
        if let Some(dev) = table {
            let mut keys = table_key.clone();
            if !line.starts_with('[') {
                keys.extend(dependency_keys(line));
            }
            found.push(DependencyNaming {
                key: keys.first().cloned(),
                keys,
                paths: quoted_values(line, "path"),
                dev,
                renamed: !quoted_values(line, "package").is_empty(),
                patch,
            });
        }
    }
    found
}

/// Manifest deps and `[patch]` tables are always inputs (registry deps reach patches transitively;
/// aliases/macros hide names). Own-name deps walk modules; renames, standalone paths, and patches
/// take the whole package; root-package deps are skipped (binaries already include root inputs and
/// track [`Walk::root_imports_of`]).
fn manifest_crate_edges(
    source: &str,
    manifest: &str,
    crates: &[LocalCrate],
) -> Result<Vec<(String, CrateRequest)>> {
    let base = manifest.strip_suffix("Cargo.toml").unwrap_or_default();
    let namings = dependency_namings(source);
    for naming in namings.iter().filter(|naming| !naming.dev) {
        for path in &naming.paths {
            let resolved = relative_to_tree(base, path);
            if !resolved.as_ref().is_some_and(|path| {
                path.is_empty() || crates.iter().any(|local| &local.path == path)
            }) {
                return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
                    "{manifest} names path dependency {path}, which is not a repository package"
                )));
            }
        }
    }
    let mut found = BTreeMap::<String, CrateRequest>::new();
    for local in crates {
        let own_names = local_names(crates, &local.path);
        for naming in namings.iter().filter(|naming| !naming.dev) {
            let by_name = naming
                .keys
                .iter()
                .any(|name| name.replace('-', "_") == local.rust_name);
            let by_path = naming
                .paths
                .iter()
                .any(|path| relative_to_tree(base, path).is_some_and(|path| path == local.path));
            if !by_name && !by_path {
                continue;
            }
            let known_by_its_name = naming
                .key
                .as_ref()
                .is_some_and(|key| own_names.contains(&key.replace('-', "_")));
            let request = if known_by_its_name && !naming.renamed && !naming.patch {
                CrateRequest::Modules(BTreeSet::new())
            } else {
                CrateRequest::Whole
            };
            match found.get_mut(&local.path) {
                Some(existing) => existing.merge(request),
                None => {
                    found.insert(local.path.clone(), request);
                }
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// Local crates appearing solely in `dev-dependencies` (Cargo omits them from binaries, e.g. the
/// headless-test harness). Fails safe: crates in any other table, unreferenced by manifests, or
/// targeted by out-of-tree/absolute non-dev paths keep normal text edges.
fn test_only_crates<T: RevisionTree>(tree: &T) -> Result<BTreeSet<String>> {
    Ok(crate_namings(tree)?
        .into_iter()
        .filter(|(_, namings)| namings.iter().all(|(_manifest, dev)| *dev))
        .map(|(name, _)| name)
        .collect())
}

fn crate_namings<T: RevisionTree>(tree: &T) -> Result<BTreeMap<String, Vec<(String, bool)>>> {
    struct Known {
        rust_name: String,
        directory: String,
        names: Vec<String>,
    }
    let mut known = Vec::new();
    for local in local_crates(tree)? {
        let manifest = format!("{}/Cargo.toml", local.path);
        let mut names = vec![
            local.path.rsplit('/').next().unwrap().to_owned(),
            local.rust_name.replace('_', "-"),
        ];
        if let Some(package) = package_name(&read_source(tree, &manifest)?) {
            if !names.contains(&package) {
                names.push(package);
            }
        }
        known.push(Known {
            rust_name: local.rust_name,
            directory: local.path,
            names,
        });
    }
    let mut named: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
    for manifest in tree
        .entries()
        .keys()
        .filter(|path| *path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
    {
        let base = manifest.strip_suffix("Cargo.toml").unwrap_or_default();
        let text = read_source(tree, manifest)?;
        for naming in dependency_namings(&text) {
            for crate_ in &known {
                let by_name = naming.keys.iter().any(|key| crate_.names.contains(key));
                let by_path = naming
                    .paths
                    .iter()
                    .any(|path| match relative_to_tree(base, path) {
                        Some(resolved) => resolved == crate_.directory,
                        None => !naming.dev,
                    });
                if by_name || by_path {
                    named
                        .entry(crate_.rust_name.clone())
                        .or_default()
                        .push((manifest.clone(), naming.dev));
                }
            }
        }
    }
    Ok(named)
}

fn package_name(manifest: &str) -> Option<String> {
    manifest_name(manifest, "package")
}

fn manifest_name(manifest: &str, table: &str) -> Option<String> {
    manifest_field(manifest, table, "name")
}

fn manifest_field(manifest: &str, table: &str, field: &str) -> Option<String> {
    manifest_value(manifest, table, field).and_then(|value| {
        quoted_values(&format!("{field} = {value}"), field)
            .into_iter()
            .next()
    })
}

fn manifest_value<'a>(manifest: &'a str, table: &str, field: &str) -> Option<&'a str> {
    let mut in_table = false;
    let header = format!("[{table}]");
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_table = line == header;
            continue;
        }
        if in_table {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == field {
                    return Some(value.trim());
                }
            }
        }
    }
    None
}

fn build_script(manifest: &str, base: &str) -> Option<String> {
    match manifest_value(manifest, "package", "build") {
        Some("false") => None,
        None | Some("true") => Some(format!("{base}build.rs")),
        Some(_) => relative_to_tree(base, &manifest_field(manifest, "package", "build")?),
    }
}

fn local_names(crates: &[LocalCrate], directory: &str) -> Vec<String> {
    crates
        .iter()
        .filter(|local| local.path == directory)
        .map(|local| local.rust_name.clone())
        .collect()
}

/// Every name one line of a dependency table gives a crate: its key, bare,
/// quoted or dotted, and a rename's `package = "…"`.
fn dependency_keys(line: &str) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some((key, _)) = line.split_once('=') {
        let key = key.trim();
        let key = match key.chars().next() {
            Some(quote @ ('"' | '\'')) => key[1..].split_once(quote).map_or(key, |(key, _)| key),
            _ => key.split('.').next().unwrap_or_default(),
        };
        keys.push(key.trim().to_owned());
    }
    keys.extend(quoted_values(line, "package"));
    keys
}

fn quoted_values(line: &str, field: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut rest = line;
    while let Some(at) = rest.find(field) {
        let before = rest[..at].chars().next_back();
        rest = &rest[at + field.len()..];
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        let Some(value) = rest.trim_start().strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        let Some(quote @ ('"' | '\'')) = value.chars().next() else {
            continue;
        };
        if let Some((value, _)) = value[1..].split_once(quote) {
            values.push(value.to_owned());
        }
    }
    values
}

/// Where `path`, written in the manifest in directory `base` (empty for the
/// tree's root, else ending in `/`), leads inside the tree; `None` when it
/// is absolute or leaves the tree.
fn relative_to_tree(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn local_crate_references(source: &str, crates: &[LocalCrate]) -> Vec<(String, CrateRequest)> {
    let mut found = BTreeMap::<String, CrateRequest>::new();
    for local in crates {
        if let Some(request) = crate_reference(source, &local.rust_name) {
            match found.get_mut(&local.path) {
                Some(existing) => existing.merge(request),
                None => {
                    found.insert(local.path.clone(), request);
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Extracts requested modules from `name::…` or `name::{…}` (root items come with the library);
/// globs and `as` aliases (`name as other`, `name::{self as other}`) escalate to whole-crate
/// because subsequent references can't be traced. Caller must pass the lexical view (inert text
/// stripped, generator inputs kept).
fn crate_reference(source: &str, name: &str) -> Option<CrateRequest> {
    let mut named = false;
    let mut modules = BTreeSet::new();
    for start in occurrences(source, name) {
        let rest = &source[start + name.len()..];
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            continue;
        }
        named = true;
        let rest = rest.trim_start();
        let Some(path) = rest.strip_prefix("::") else {
            if is_alias(rest) {
                return Some(CrateRequest::Whole);
            }
            continue;
        };
        let path = path.trim_start();
        if let Some(group) = path.strip_prefix('{') {
            let Some(entries) = group_entries(group) else {
                return Some(CrateRequest::Whole);
            };
            for entry in entries {
                match leading_identifier(entry) {
                    Some("self") if is_alias(entry["self".len()..].trim_start()) => {
                        return Some(CrateRequest::Whole);
                    }
                    Some("self") => {}
                    Some(module) => {
                        modules.insert(module.to_owned());
                    }
                    None => return Some(CrateRequest::Whole),
                }
            }
        } else {
            match leading_identifier(path) {
                Some(module) => {
                    modules.insert(module.to_owned());
                }
                None => return Some(CrateRequest::Whole),
            }
        }
    }
    named.then_some(CrateRequest::Modules(modules))
}

fn is_alias(text: &str) -> bool {
    text.strip_prefix("as")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn leading_identifier(text: &str) -> Option<&str> {
    let text = text.strip_prefix("r#").unwrap_or(text);
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(text.len());
    (end > 0 && !text.starts_with(|c: char| c.is_ascii_digit())).then(|| &text[..end])
}

/// Splits top-level comma-separated entries inside `{…}`; returns `None` (escalating to
/// whole-crate) if the group is unclosed or contains a comment.
fn group_entries(group: &str) -> Option<Vec<&str>> {
    let mut depth = 1_usize;
    let mut start = 0;
    let mut entries = Vec::new();
    for (index, c) in group.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    entries.push(&group[start..index]);
                    return Some(
                        entries
                            .into_iter()
                            .map(str::trim)
                            .filter(|entry| !entry.is_empty())
                            .collect(),
                    );
                }
            }
            ',' if depth == 1 => {
                entries.push(&group[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    None
}

/// Sorted changed files across the union of `base` and `head` standing closures; using the union
/// prevents missing a module edited in the same commit that unlinks it, and can only err
/// conservatively.
pub fn standing_closure_changes<B: RevisionTree, H: RevisionTree>(
    base: &B,
    head: &H,
) -> Result<Vec<String>> {
    let mut union = standing_closure(base).context("read the base revision's standing closure")?;
    union.extend(standing_closure(head).context("read the candidate revision's standing closure")?);
    Ok(union
        .into_iter()
        .filter(|path| base.entries().get(path) != head.entries().get(path))
        .collect())
}

/// The scheduler's History helper: the one standing program a restart of the
/// scheduler builds from the commit it restarts onto, as it already runs that
/// commit's scheduler code, instead of keeping the installed one.
pub const SCHEDULER_HISTORY_HELPER: &str = "crates/seeddesk-workflow/src/bin/scheduler-history.rs";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramChanges {
    pub others: Vec<String>,
    pub other_programs: Vec<&'static str>,
    pub own: Vec<String>,
}

/// Splits [`standing_closure_changes`] into files reached solely by `source` (`own`) vs any other
/// standing program (`others`); anything ambiguous goes to `others` so it only errs toward
/// requiring a new session.
pub fn standing_changes_apart<B: RevisionTree, H: RevisionTree>(
    base: &B,
    head: &H,
    source: &str,
) -> Result<ProgramChanges> {
    let changed = standing_closure_changes(base, head)?;
    if changed.is_empty() {
        return Ok(ProgramChanges::default());
    }
    let mut others = binary_closure_of(base, false, false, Programs::Except(source))
        .context("read what the base revision's other standing programs are built from")?
        .paths;
    others.extend(
        binary_closure_of(head, false, false, Programs::Except(source))
            .context("read what the candidate revision's other standing programs are built from")?
            .paths,
    );
    let mut own = binary_closure_of(base, false, false, Programs::Only(source))
        .context("read what the base revision's program is built from")?
        .paths;
    own.extend(
        binary_closure_of(head, false, false, Programs::Only(source))
            .context("read what the candidate revision's program is built from")?
            .paths,
    );
    let (own, others): (Vec<_>, Vec<_>) = changed
        .into_iter()
        .partition(|path| own.contains(path) && !others.contains(path));
    let mut other_programs = Vec::new();
    if !others.is_empty() {
        for binary in STANDING_BINARIES
            .iter()
            .filter(|binary| !binary.sources.contains(&source))
        {
            let mut reached = BTreeSet::new();
            // A program a revision does not hold reaches nothing in it; its
            // walk would still admit the root package's inputs.
            if binary.located(base.entries()).ok().flatten().is_some() {
                reached.extend(program_walk(base, binary)?);
            }
            if binary.located(head.entries()).ok().flatten().is_some() {
                reached.extend(program_walk(head, binary)?);
            }
            if others.iter().any(|path| reached.contains(path)) {
                other_programs.push(binary.name);
            }
        }
    }
    Ok(ProgramChanges {
        others,
        other_programs,
        own,
    })
}

fn program_walk<T: RevisionTree>(tree: &T, binary: &StandingBinary) -> Result<BTreeSet<String>> {
    Ok(binary_closure_of(tree, false, false, Programs::Only(binary.sources[0]))?.paths)
}

pub fn standing_changes_apart_between(
    repository: &Path,
    base: &str,
    head: &str,
    source: &str,
) -> Result<ProgramChanges> {
    let base = GitRevisionTree::at(repository, base)?;
    let head = GitRevisionTree::at(repository, head)?;
    standing_changes_apart(&base, &head, source)
}

/// Content identity of `source`'s closure in `tree`: SHA-256 over sorted `<path>\0<content_id>\n`
/// entries, so equal identities guarantee identical build inputs.
pub fn program_source_identity<T: RevisionTree>(tree: &T, source: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let closure = binary_closure_of(tree, false, false, Programs::Only(source))?.paths;
    ensure!(
        closure.contains(source),
        "the revision does not build the program rooted at {source}"
    );
    let mut digest = Sha256::new();
    for path in &closure {
        let object = tree
            .entries()
            .get(path)
            .with_context(|| format!("{path} is not tracked in the revision"))?;
        digest.update(path.as_bytes());
        digest.update([0]);
        digest.update(object.as_bytes());
        digest.update(b"\n");
    }
    Ok(seeddesk_core::digest::hex(digest.finalize()))
}

pub fn program_source_identity_at(
    repository: &Path,
    revision: &str,
    source: &str,
) -> Result<String> {
    program_source_identity(&GitRevisionTree::at(repository, revision)?, source)
}

pub fn root_closure_changes<B: RevisionTree, H: RevisionTree>(
    base: &B,
    head: &H,
) -> Result<Vec<String>> {
    let mut union = root_closure(base).context("read the base revision's root closure")?;
    union.extend(root_closure(head).context("read the candidate revision's root closure")?);
    Ok(union
        .into_iter()
        .filter(|path| base.entries().get(path) != head.entries().get(path))
        .collect())
}

fn read_source<T: RevisionTree>(tree: &T, path: &str) -> Result<String> {
    let bytes = tree
        .read(path)
        .with_context(|| format!("read {path} from the revision being classified"))?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
            "{path} is too large to classify as SeedDesk source"
        )));
    }
    String::from_utf8(bytes)
        .with_context(|| format!("{path} is not UTF-8 source"))
        .map_err(SourceWalkRefusal::from_source)
}

/// Finds `modules` used by `source` via `mod::` paths or `use` statements from `roots`;
/// `use`-statement matching is needed because grouped imports like `use crate::{model, scene};`
/// have no trailing `::`.
fn module_edges(source: &str, modules: &[String], roots: &[String]) -> Vec<String> {
    let imports = crate_use_statements(source, roots);
    modules
        .iter()
        .filter(|module| {
            occurrences(source, module).any(|start| {
                source[start + module.len()..]
                    .trim_start()
                    .starts_with("::")
            }) || imports
                .iter()
                .any(|statement| occurrences(statement, module).next().is_some())
        })
        .cloned()
        .collect()
}

/// The paths a crate's own source imports its modules by: its root keywords
/// and each name the crate is known by, such as `seeddesk` for the root
/// library, which its binaries import it by.
fn import_roots(names: &[String]) -> Vec<String> {
    ["crate", "super", "self"]
        .into_iter()
        .map(str::to_owned)
        .chain(names.iter().cloned())
        .map(|root| format!("{root}::"))
        .collect()
}

/// Extracts `use ...;` bodies starting with one of `roots` without full Rust parsing; treating the
/// whole statement conservatively covers grouping, nesting, aliases, and multiline imports, only
/// over-approximating in the safe direction.
fn crate_use_statements<'a>(source: &'a str, roots: &[String]) -> Vec<&'a str> {
    const USE: &str = "use";
    let mut statements = Vec::new();
    let mut offset = 0;
    while let Some(found) = source[offset..].find(USE) {
        let start = offset + found;
        let begins_a_word = !source[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let body = start + USE.len();
        let end = source[start..]
            .find(';')
            .map_or(source.len(), |index| start + index);
        // `use;` terminates before its own path begins, so the body is not a
        // range at all. Classifying source must not panic on source that
        // merely does not compile.
        if begins_a_word && end > body && source[body..].starts_with(char::is_whitespace) {
            let path = source[body..end].trim_start();
            if roots.iter().any(|root| {
                path.strip_prefix(root.trim_end_matches("::"))
                    .is_some_and(|rest| rest.trim_start().starts_with("::"))
            }) {
                statements.push(&source[start..end]);
            }
        }
        offset = end.max(body);
        if offset >= source.len() {
            break;
        }
    }
    statements
}

/// A Rust file together with the child search chosen by its loading edge.
/// Crate roots and files selected by `#[path]` search beside the file;
/// ordinary non-mod-rs modules search below their file's stem.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ModuleFile {
    path: String,
    children_beside_file: bool,
    /// A library's crate root, whose `mod` declarations say what the library
    /// compiles rather than what a binary links, so they are no edges.
    library_root: bool,
    /// Local package directory whose library this file belongs to (for resolving `crate::` and bare
    /// module paths); `None` for the root package (files below `src/`) and whole-walked packages.
    namespace: Option<String>,
    /// Actual compilation context, including a file borrowed by #[path].
    compilation: Option<String>,
}

impl ModuleFile {
    fn ordinary(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            children_beside_file: false,
            library_root: false,
            namespace: None,
            compilation: None,
        }
    }

    fn beside_file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            children_beside_file: true,
            library_root: false,
            namespace: None,
            compilation: None,
        }
    }

    fn library_root(path: impl Into<String>, namespace: Option<String>) -> Self {
        Self {
            library_root: true,
            compilation: namespace.clone(),
            namespace,
            ..Self::beside_file(path)
        }
    }

    fn compiled_in(self, compilation: &Option<String>) -> Self {
        Self {
            compilation: compilation.clone(),
            ..self
        }
    }

    /// The same file, as part of the library `namespace` names: a child or an
    /// included file belongs to the library its parent does.
    fn within(self, namespace: &Option<String>) -> Self {
        Self {
            namespace: namespace.clone(),
            ..self
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Submodules {
    compiled: Vec<ModuleFile>,
    /// Declared under a test-only `cfg`; standing binaries never build with `cfg(test)`, so adding
    /// broker tests doesn't invalidate previews.
    test_only: Vec<ModuleFile>,
}

/// External `mod` files loaded by a reached module; unlike library crate roots (filtered by
/// [`module_edges`]), once a module is reached every non-test-only child `mod` joins the closure.
#[cfg(test)]
fn submodule_edges(source: &str, module: &ModuleFile) -> Result<Submodules> {
    let facts = RustSource::new(source.into()).map_err(SourceWalkRefusal::from_source)?;
    submodule_edges_from(&facts, module)
}

fn submodule_edges_from(facts: &RustSource, module: &ModuleFile) -> Result<Submodules> {
    let mut found = Submodules::default();
    if module.library_root {
        return Ok(found);
    }
    for declaration in parse_declarations(facts, module).map_err(SourceWalkRefusal::from_source)? {
        if declaration.test_only {
            found.test_only.extend(declaration.files);
        } else {
            found.compiled.extend(declaration.files);
        }
    }
    Ok(found)
}

struct Declaration {
    name: String,
    files: Vec<ModuleFile>,
    test_only: bool,
    /// `#[macro_use]`: the module's macros are in scope, by their bare names,
    /// in everything declared after it.
    macro_use: bool,
}

/// Parses external `mod` declarations in `source`; resolves `#[path]` from the declaring file's
/// directory (matching rustc) and applies preceding attributes whether inline or on separate lines.
#[cfg(test)]
fn declarations(source: &str, module: &ModuleFile) -> Result<Vec<Declaration>> {
    // Everything below parses source already read successfully. Future parser
    // refusals inherit this type; repository reads never pass through here.
    let facts = RustSource::new(source.into()).map_err(SourceWalkRefusal::from_source)?;
    parse_declarations(&facts, module).map_err(SourceWalkRefusal::from_source)
}

// Skip char literals (e.g. `'\"'`) so embedded quotes don't start strings, while leaving lifetimes
// alone.
fn module_character_literal_end(source: &str, start: usize) -> Option<usize> {
    let mut position = start + 1;
    let first = source.get(position..)?.chars().next()?;
    position += first.len_utf8();
    if first == '\\' {
        let escaped = source.get(position..)?.chars().next()?;
        position += escaped.len_utf8();
        match escaped {
            'u' => {
                let rest = source.get(position..)?.strip_prefix('{')?;
                let end = rest.find('}')?;
                position += end + 2;
            }
            'x' => {
                for _ in 0..2 {
                    let digit = source.get(position..)?.chars().next()?;
                    if !digit.is_ascii_hexdigit() {
                        return None;
                    }
                    position += digit.len_utf8();
                }
            }
            _ => {}
        }
    }
    source
        .get(position..)?
        .starts_with('\'')
        .then_some(position + 1)
}

fn parse_declarations(facts: &RustSource, module: &ModuleFile) -> Result<Vec<Declaration>> {
    let path = module.path.as_str();
    let Some(ordinary_directory) = path
        .strip_suffix("/mod.rs")
        .or_else(|| path.strip_suffix(".rs"))
    else {
        return Ok(Vec::new());
    };
    let source_directory = Path::new(path)
        .parent()
        .context("reached Rust source has no containing directory")?;
    let module_directory = if module.children_beside_file {
        source_directory
    } else {
        Path::new(ordinary_directory)
    };
    let mut found = Vec::new();
    let mut explicit_path = None::<String>;
    let mut for_tests_alone = false;
    let mut macro_use = false;

    let source = facts.declarations();
    for (line_number, line) in source.lines().enumerate() {
        let mut line = line.trim();
        while line.starts_with("#[") {
            // An attribute continued on a later line is read as far as this
            // one goes: a `cfg` that cannot be read is one a binary may have.
            let end = attribute_end(line).unwrap_or(line.len());
            let attribute = &line[..end];
            if attribute.starts_with("#[path") {
                ensure!(
                    explicit_path.is_none(),
                    "{path}:{} repeats a module path attribute",
                    line_number + 1
                );
                explicit_path = Some(
                    parse_module_path_attribute(attribute)
                        .with_context(|| format!("read {path}:{}", line_number + 1))?,
                );
            } else if cfg_requires_test(attribute) {
                for_tests_alone = true;
            } else if attribute.starts_with("#[macro_use") {
                macro_use = true;
            }
            line = &line[end..];
            let mut trivia = 0;
            include_trivia(line, &mut trivia)?;
            line = &line[trivia..];
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let Some(name) = external_module_name(line)
            .with_context(|| format!("read {path}:{}", line_number + 1))?
        else {
            ensure!(
                explicit_path.is_none(),
                "{path}:{} has a module path attribute without an external module",
                line_number + 1
            );
            for_tests_alone = false;
            macro_use = false;
            continue;
        };
        let mut declaration = Declaration {
            name: name.to_owned(),
            files: Vec::new(),
            test_only: std::mem::take(&mut for_tests_alone),
            macro_use: std::mem::take(&mut macro_use),
        };
        let edges = &mut declaration.files;

        if let Some(explicit_path) = explicit_path.take() {
            ensure!(
                !explicit_path.contains('\\'),
                "{path}:{} uses an escaped module path the classifier cannot resolve",
                line_number + 1
            );
            edges.push(ModuleFile::beside_file(normalize_repository_path(
                &source_directory.join(explicit_path),
                path,
                line_number + 1,
            )?));
        } else {
            // Emits both `{name}.rs` and `{name}/mod.rs` candidates; even in a malformed tree
            // containing both, only paths present in the revision join the closure.
            for child in [format!("{name}.rs"), format!("{name}/mod.rs")] {
                edges.push(ModuleFile::ordinary(normalize_repository_path(
                    &module_directory.join(child),
                    path,
                    line_number + 1,
                )?));
            }
        }
        found.push(declaration);
    }
    ensure!(
        explicit_path.is_none(),
        "{path} ends with a module path attribute without an external module"
    );
    Ok(found)
}

fn attribute_end(line: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, c) in unquoted(line) {
        match c {
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn cfg_requires_test(attribute: &str) -> bool {
    attribute
        .strip_prefix("#[")
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
        .and_then(|rest| rest.strip_prefix("cfg"))
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(requires_test)
}

/// True only for `test`, `all(...)` with a test-requiring condition, or `any(...)` where every
/// branch requires it; `not(test)`, features, and unreadable predicates fail safe to `false` (a
/// binary may be built with them).
fn requires_test(predicate: &str) -> bool {
    let predicate = predicate.trim();
    let list = |operator: &str| {
        predicate
            .strip_prefix(operator)
            .map(str::trim_start)
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.strip_suffix(')'))
            .map(cfg_arguments)
    };
    if predicate == "test" {
        true
    } else if let Some(conditions) = list("all") {
        conditions.into_iter().any(requires_test)
    } else if let Some(alternatives) = list("any") {
        !alternatives.is_empty() && alternatives.into_iter().all(requires_test)
    } else {
        false
    }
}

fn cfg_arguments(list: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let (mut depth, mut start) = (0_usize, 0);
    for (index, c) in unquoted(list) {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                arguments.push(&list[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    arguments.push(&list[start..]);
    arguments
        .into_iter()
        .map(str::trim)
        .filter(|argument| !argument.is_empty())
        .collect()
}

fn unquoted(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let (mut quoted, mut escaped) = (false, false);
    text.char_indices().filter(move |&(_, c)| {
        if quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
            false
        } else {
            quoted = c == '"';
            !quoted
        }
    })
}

fn parse_module_path_attribute(line: &str) -> Result<String> {
    let value = line
        .strip_prefix("#[path")
        .and_then(|rest| rest.trim_start().strip_prefix('='))
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix('"'))
        .context("module path attribute is not a quoted path")?;
    let (value, suffix) = value
        .split_once('"')
        .context("module path attribute has no closing quote")?;
    ensure!(
        suffix.trim() == "]",
        "module path attribute has content after its quoted path"
    );
    ensure!(!value.is_empty(), "module path attribute is empty");
    Ok(value.to_owned())
}

fn external_module_name(line: &str) -> Result<Option<&str>> {
    let mut position = 0;
    include_trivia(line, &mut position)?;
    let token = |position: &mut usize| {
        let start = *position;
        if line[*position..].starts_with("r#") {
            *position += 2;
        }
        let name_start = *position;
        while let Some(c) = line[*position..].chars().next() {
            if !(c.is_alphanumeric() || c == '_') {
                break;
            }
            *position += c.len_utf8();
        }
        if *position == name_start {
            &line[start..start]
        } else {
            &line[name_start..*position]
        }
    };
    let first = token(&mut position);
    if first == "pub" {
        include_trivia(line, &mut position)?;
        if line[position..].starts_with('(') {
            let end = line[position..]
                .find(')')
                .context("unreadable module visibility")?;
            position += end + 1;
            include_trivia(line, &mut position)?;
        }
        if token(&mut position) != "mod" {
            return Ok(None);
        }
    } else if first != "mod" {
        return Ok(None);
    }
    include_trivia(line, &mut position)?;
    let generated_name = line[position..].starts_with('$');
    if generated_name {
        position += 1;
    }
    let name = token(&mut position);
    ensure!(
        !name.is_empty() && !name.starts_with(char::is_numeric),
        "unreadable external module name"
    );
    include_trivia(line, &mut position)?;
    if line[position..].starts_with('{') {
        return Ok(None);
    }
    ensure!(!generated_name, "unreadable external module declaration");
    ensure!(
        line[position..].starts_with(';'),
        "unreadable external module declaration"
    );
    position += 1;
    include_trivia(line, &mut position)?;
    ensure!(
        position == line.len(),
        "unreadable content after external module declaration"
    );
    Ok(Some(name))
}

fn normalize_repository_path(path: &Path, source: &str, line: usize) -> Result<String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => ensure!(
                normalized.pop(),
                "{source}:{line} has a module path outside the repository"
            ),
            Component::Normal(component) => normalized.push(component),
            Component::RootDir | Component::Prefix(_) => {
                bail!("{source}:{line} has an absolute module path")
            }
        }
    }
    let normalized = normalized
        .to_str()
        .map(str::to_owned)
        .context("module path is not valid UTF-8")?;
    ensure!(
        normalized.ends_with(".rs") && could_be_a_standing_input(&normalized),
        "{source}:{line} resolves a module outside the classifiable Rust source tree"
    );
    Ok(normalized)
}

/// Tracks Wayland XML files named in `protocols/` string literals; proc-macros generate bindings
/// from them directly, so XML edits change the binary without `.rs` edits (mirroring `build.rs`).
fn protocol_edges(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for start in occurrences(source, "protocols/") {
        let rest = &source[start..];
        let Some(end) = rest.find(".xml") else {
            continue;
        };
        let path = &rest[..end + ".xml".len()];
        if !path.contains('"') && !path.contains(char::is_whitespace) {
            found.push(path.to_owned());
        }
    }
    found
}

/// Tracks `include!`/`include_str!`/`include_bytes!` literal paths (resolved from the including
/// file's directory by rustc); compile-time `env!` paths are invisible here and rely on their
/// producer.
fn include_trivia(source: &str, position: &mut usize) -> Result<()> {
    let bytes = source.as_bytes();
    loop {
        while bytes.get(*position).is_some_and(u8::is_ascii_whitespace) {
            *position += 1;
        }
        if source[*position..].starts_with("//") {
            *position += source[*position..]
                .find('\n')
                .unwrap_or(source.len() - *position);
        } else if source[*position..].starts_with("/*") {
            *position += 2;
            let mut depth = 1usize;
            while depth > 0 {
                ensure!(*position < bytes.len(), "unterminated include comment");
                if source[*position..].starts_with("/*") {
                    depth += 1;
                    *position += 2;
                } else if source[*position..].starts_with("*/") {
                    depth -= 1;
                    *position += 2;
                } else {
                    *position += source[*position..].chars().next().unwrap().len_utf8();
                }
            }
        } else {
            return Ok(());
        }
    }
}
fn include_literal(source: &str, position: &mut usize) -> Result<String> {
    let bytes = source.as_bytes();
    if bytes.get(*position) == Some(&b'r') {
        *position += 1;
        let start = *position;
        while bytes.get(*position) == Some(&b'#') {
            *position += 1;
        }
        let hashes = *position - start;
        ensure!(
            hashes <= 255 && bytes.get(*position) == Some(&b'"'),
            "invalid raw include literal"
        );
        *position += 1;
        let start = *position;
        let terminator = format!("\"{}", "#".repeat(hashes));
        let length = source[start..]
            .find(&terminator)
            .context("unterminated raw include literal")?;
        *position += length + terminator.len();
        return Ok(source[start..start + length].to_owned());
    }
    ensure!(
        bytes.get(*position) == Some(&b'"'),
        "include argument is not a string literal"
    );
    *position += 1;
    let mut literal = String::new();
    loop {
        let c = source[*position..]
            .chars()
            .next()
            .context("unterminated include literal")?;
        *position += c.len_utf8();
        match c {
            '"' => return Ok(literal),
            '\\' => {
                let escape = source[*position..]
                    .chars()
                    .next()
                    .context("unterminated include escape")?;
                *position += escape.len_utf8();
                match escape {
                    'n' => literal.push('\n'),
                    'r' => literal.push('\r'),
                    't' => literal.push('\t'),
                    '0' => literal.push('\0'),
                    '\\' => literal.push('\\'),
                    '"' => literal.push('"'),
                    '\'' => literal.push('\''),
                    '\n' | '\r' => {
                        if escape == '\r' {
                            ensure!(
                                bytes.get(*position) == Some(&b'\n'),
                                "invalid include continuation"
                            );
                            *position += 1;
                        }
                        while source[*position..]
                            .chars()
                            .next()
                            .is_some_and(char::is_whitespace)
                        {
                            *position += source[*position..].chars().next().unwrap().len_utf8();
                        }
                    }
                    'x' => {
                        let end = position.checked_add(2).context("include escape overflow")?;
                        let text = source
                            .get(*position..end)
                            .context("invalid include hex escape")?;
                        let value =
                            u8::from_str_radix(text, 16).context("invalid include hex escape")?;
                        ensure!(value <= 127, "include hex escape is not ASCII");
                        literal.push(char::from(value));
                        *position = end;
                    }
                    'u' => {
                        ensure!(
                            bytes.get(*position) == Some(&b'{'),
                            "invalid include Unicode escape"
                        );
                        *position += 1;
                        let end = source[*position..]
                            .find('}')
                            .context("unterminated include Unicode escape")?
                            + *position;
                        let digits = source[*position..end].replace('_', "");
                        ensure!(
                            !digits.is_empty() && digits.len() <= 6,
                            "invalid include Unicode escape"
                        );
                        let value = u32::from_str_radix(&digits, 16)
                            .context("invalid include Unicode escape")?;
                        literal
                            .push(char::from_u32(value).context("invalid include Unicode scalar")?);
                        *position = end + 1;
                    }
                    _ => bail!("unsupported include string escape"),
                }
            }
            _ => literal.push(c),
        }
    }
}
#[cfg(test)]
fn include_edges(source: &str, path: &str) -> Result<Vec<String>> {
    // Manifests are queued beside crate roots, but their comments and strings
    // follow TOML syntax. Only Rust source can contain an include invocation.
    if !path.ends_with(".rs") {
        return Ok(Vec::new());
    }
    let facts = RustSource::new(source.into())?;
    include_edges_from(source, &facts, path)
}

fn include_edges_from(source: &str, facts: &RustSource, path: &str) -> Result<Vec<String>> {
    let directory = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
    let code = facts.code();
    let tokens = code.as_bytes();
    let bytes = source.as_bytes();
    let mut position = 0;
    let mut found = Vec::new();
    while position < code.len() {
        if !(tokens[position].is_ascii_alphabetic()
            || tokens[position] == b'_'
            || tokens[position] >= 128)
        {
            position += 1;
            continue;
        }
        let start = position;
        while tokens
            .get(position)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 128)
        {
            position += 1;
        }
        if !matches!(
            &code[start..position],
            "include" | "include_str" | "include_bytes"
        ) {
            continue;
        }
        include_trivia(source, &mut position)?;
        if bytes.get(position) != Some(&b'!') {
            continue;
        }
        position += 1;
        include_trivia(source, &mut position)?;
        let close = match bytes.get(position) {
            Some(b'(') => b')',
            Some(b'[') => b']',
            Some(b'{') => b'}',
            _ => continue,
        };
        position += 1;
        include_trivia(source, &mut position)?;
        if ["env", "concat"].iter().any(|name| {
            source[position..].starts_with(name)
                && source[position + name.len()..]
                    .trim_start()
                    .starts_with('!')
        }) {
            // These producers are discovered by the existing build-input walk.
            continue;
        }
        let literal = include_literal(source, &mut position)
            .with_context(|| format!("decode include in {path}"))?;
        include_trivia(source, &mut position)?;
        if bytes.get(position) == Some(&b',') {
            position += 1;
            include_trivia(source, &mut position)?;
        }
        ensure!(
            bytes.get(position) == Some(&close),
            "include in {path} has an uncertain argument or delimiter"
        );
        position += 1;
        if literal.is_empty() || literal.starts_with('/') {
            continue;
        }
        let mut normalized = PathBuf::new();
        let mut inside = true;
        for component in directory.join(literal).components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => inside = inside && normalized.pop(),
                Component::Normal(component) => normalized.push(component),
                Component::RootDir | Component::Prefix(_) => inside = false,
            }
        }
        if let (true, Some(normalized)) = (inside, normalized.to_str()) {
            found.push(normalized.to_owned());
        }
    }
    Ok(found)
}

/// The directive by which a build script tells Cargo a path it reads, in
/// either of Cargo's spellings, `cargo:` and `cargo::`.
const RERUN_IF_CHANGED: &str = "rerun-if-changed=";

/// Every repository path the build script tells Cargo it reads, through
/// `cargo:rerun-if-changed=`, as written: relative to its package's
/// directory.
fn build_script_inputs(source: &str) -> Vec<String> {
    const DIRECTIVE: &str = RERUN_IF_CHANGED;
    source
        .match_indices(DIRECTIVE)
        .filter_map(|(start, _)| {
            let rest = &source[start + DIRECTIVE.len()..];
            let end = rest
                .find(|c: char| c == '"' || c == '{' || c.is_whitespace())
                .unwrap_or(rest.len());
            let path = rest[..end].trim_start_matches("./").trim_end_matches('/');
            (!path.is_empty()).then(|| path.to_owned())
        })
        .collect()
}

fn build_script_computes_inputs(source: &str) -> bool {
    source.match_indices(RERUN_IF_CHANGED).any(|(start, _)| {
        source[start + RERUN_IF_CHANGED.len()..]
            .chars()
            .next()
            .is_none_or(|c| c == '{' || c == '"' || c.is_whitespace())
    })
}

/// Every input the build script names in a declaration of its own rather than through a literal
/// `cargo:rerun-if-changed=`: each file a JSON document selects, and each directory taken whole.
fn documented_build_script_inputs<T: RevisionTree>(
    tree: &T,
    source: &str,
    base: &str,
) -> Result<Vec<String>> {
    let mut inputs = json_build_script_inputs(tree, source, base)?;
    inputs.extend(directory_build_script_inputs(tree, source, base)?);
    Ok(inputs)
}

/// Reads `// seeddesk-build-inputs-dir: <directory>` declarations relative to `base`: every file
/// below the directory, so one added there joins without an edit to the script. Test Job mappings
/// stay out, as they do everywhere; a directory holding nothing else is refused.
fn directory_build_script_inputs<T: RevisionTree>(
    tree: &T,
    source: &str,
    base: &str,
) -> Result<Vec<String>> {
    let mut inputs = Vec::new();
    for declared in source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("// seeddesk-build-inputs-dir:"))
    {
        let directory = declared.trim();
        let prefix = relative_to_tree(base, directory)
            .filter(|path| {
                !directory.is_empty()
                    && !directory.contains(char::is_whitespace)
                    && format!("{path}/") != base
                    && !path.is_empty()
            })
            .map(|path| format!("{}/", path.trim_end_matches('/')))
            .with_context(|| format!("invalid build input directory: {directory:?}"))?;
        let before = inputs.len();
        inputs.extend(
            tree.entries()
                .keys()
                .filter(|path| path.starts_with(&prefix) && !is_test_job_mapping(path))
                .cloned(),
        );
        ensure!(
            inputs.len() > before,
            "the build input directory {prefix} holds no file"
        );
    }
    Ok(inputs)
}

/// Reads `// seeddesk-build-inputs-json: <document> <field>` directives relative to `base`.
fn json_build_script_inputs<T: RevisionTree>(
    tree: &T,
    source: &str,
    base: &str,
) -> Result<Vec<String>> {
    fn relative(base: &str, path: &str) -> Option<String> {
        let resolved = relative_to_tree(base, path)?;
        (!path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::ParentDir))
            && !resolved.is_empty())
        .then_some(resolved)
    }
    fn collect(
        value: &serde_json::Value,
        field: &str,
        base: &str,
        paths: &mut BTreeSet<String>,
    ) -> Result<()> {
        match value {
            serde_json::Value::Object(object) => {
                for (name, value) in object {
                    if name == field {
                        let path = value
                            .as_str()
                            .context("JSON build input must name a file")?;
                        paths.insert(relative(base, path).with_context(|| {
                            format!("JSON build input has an invalid path: {path}")
                        })?);
                    } else {
                        collect(value, field, base, paths)?;
                    }
                }
            }
            serde_json::Value::Array(array) => {
                for value in array {
                    collect(value, field, base, paths)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut inputs = BTreeSet::new();
    for declaration in source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("// seeddesk-build-inputs-json:"))
    {
        let words = declaration.split_whitespace().collect::<Vec<_>>();
        let document = match words[..] {
            [document, _] => relative(base, document),
            _ => None,
        }
        .context("invalid JSON build input declaration")?;
        let field = words[1];
        let value: serde_json::Value = serde_json::from_slice(&tree.read(&document)?)
            .with_context(|| format!("read JSON build inputs from {document}"))?;
        let mut selected = BTreeSet::new();
        collect(&value, field, base, &mut selected)?;
        anyhow::ensure!(
            !selected.is_empty(),
            "{document} declares no JSON build inputs for {field}"
        );
        for path in &selected {
            anyhow::ensure!(
                tree.entries().contains_key(path),
                "JSON build input {path} is missing"
            );
            tree.read(path)
                .with_context(|| format!("read JSON build input {path}"))?;
        }
        inputs.insert(document);
        inputs.extend(selected);
    }
    Ok(inputs.into_iter().collect())
}

/// Every position at which `needle` appears in `haystack` as a whole word, so
/// that `model` does not match inside `model_tests`.
fn occurrences<'a>(haystack: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    haystack
        .match_indices(needle)
        .filter(move |(start, _)| {
            !haystack[..*start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .map(|(start, _)| start)
}

/// Fixtures must not name real SeedDesk modules/protocols: this file is in the merge-manager
/// closure, and macro text is walked conservatively.
#[cfg(test)]
mod tests {
    use super::*;

    /// Root's make reads the top-level makefile before it enters `root/`, and
    /// a `GNUmakefile` or `makefile` would shadow it, so each is root code in
    /// the physical layout. The account goals it includes are not.
    #[test]
    fn physical_root_boundary_counts_the_top_level_makefiles_as_root_code() {
        let mut files = Tree::minimal();
        files.extend([
            ("root/boundary-v1.json", r#"{"version":1}"#),
            ("root/Cargo.toml", "[workspace]"),
            (
                "Makefile",
                "ifeq ($(shell /usr/bin/id -u),0)\nrun-fast:\n\t@$(MAKE) -C root $@\nelse\ninclude scripts/account.mk\nendif\n",
            ),
            ("scripts/account.mk", "check:\n\t@:\n"),
        ]);
        let base = Tree::new(&files);
        assert_eq!(
            root_closure(&base).unwrap(),
            BTreeSet::from([
                "Makefile".into(),
                "root/boundary-v1.json".into(),
                "root/Cargo.toml".into(),
            ])
        );
        let edit = |path: &'static str, body: &'static str| {
            let mut changed = files.clone();
            match changed.iter_mut().find(|(existing, _)| *existing == path) {
                Some(entry) => entry.1 = body,
                None => changed.push((path, body)),
            }
            root_closure_changes(&base, &Tree::new(&changed)).unwrap()
        };
        assert_eq!(
            edit("Makefile", "ifeq ($(shell touch /owned),0)\nendif\n"),
            vec!["Makefile".to_owned()]
        );
        for shadow in ["GNUmakefile", "makefile"] {
            assert!(could_be_a_standing_input(shadow));
            assert_eq!(edit(shadow, "run-fast:\n\t@:\n"), vec![shadow.to_owned()]);
            let mut added = files.clone();
            added.push((shadow, "run-fast:\n\t@:\n"));
            assert_eq!(
                root_closure_changes(&Tree::new(&added), &base).unwrap(),
                vec![shadow.to_owned()],
                "removing {shadow} changes what root's make reads"
            );
        }
        assert!(edit("scripts/account.mk", "check:\n\t@false\n").is_empty());
        assert!(edit("docs/makefile/NOTE.md", "notes").is_empty());
    }

    #[test]
    fn physical_root_boundary_classifies_only_its_directory_and_keeps_historical_removals() {
        let old = Tree::new(&Tree::minimal());
        let mut files = Tree::minimal();
        files.extend([
            ("root/boundary-v1.json", r#"{"version":1}"#),
            ("root/Cargo.toml", "[workspace]"),
            ("root/private.rs", "// independent root source"),
            ("root/tests/fixture.py", "# root-owned fixture"),
            ("src/text_history.rs", "// user source"),
        ]);
        files
            .iter_mut()
            .find(|(path, _)| *path == "src/hardware.rs")
            .unwrap()
            .1 = "// independently owned account code";
        let modern = Tree::new(&files);
        assert_eq!(
            root_closure(&modern).unwrap(),
            BTreeSet::from([
                "root/boundary-v1.json".into(),
                "root/Cargo.toml".into(),
                "root/private.rs".into(),
                "root/tests/fixture.py".into(),
            ])
        );
        let mut changed = files.clone();
        changed
            .iter_mut()
            .find(|(path, _)| *path == "src/text_history.rs")
            .unwrap()
            .1 = "// edit";
        assert!(root_closure_changes(&modern, &Tree::new(&changed))
            .unwrap()
            .is_empty());
        let before = root_closure(&old).unwrap();
        assert!(before.contains("src/hardware.rs"));
        for changes in [
            root_closure_changes(&old, &modern),
            root_closure_changes(&modern, &old),
        ] {
            let changes = changes.unwrap();
            assert!(changes.contains(&"root/private.rs".to_owned()));
            assert!(changes.contains(&"src/hardware.rs".to_owned()));
        }
    }

    #[test]
    fn malformed_physical_boundary_markers_refuse_classification() {
        for marker in [
            r#"{"version":2}"#,
            r#"{"version":1,"extra":true}"#,
            "invalid",
        ] {
            let mut files = Tree::minimal();
            files.extend([
                ("root/boundary-v1.json", marker),
                ("root/Cargo.toml", "[workspace]"),
            ]);
            for root_only in [false, true] {
                assert!(binary_closure(&Tree::new(&files), root_only, false)
                    .err()
                    .unwrap()
                    .is::<SourceWalkRefusal>());
            }
        }
    }

    #[test]
    fn account_native_program_borrows_source_without_the_desktop_library() {
        let files = [
            ("Cargo.toml", "[package]\nname='seeddesk'\n[[bin]]\nname='seeddeskctl'\npath='src/bin/seeddeskctl.rs'\n"),
            ("Cargo.lock", "desktop lock"),
            ("build.rs", "fn main() {}"),
            ("src/lib.rs", "pub mod broker_fixture;"),
            ("src/broker_fixture.rs", "pub const VALUE: u8 = 1;"),
            ("src/bin/seeddesk.rs", "fn main() {}"),
            ("src/bin/seeddeskctl.rs", "fn main() {}"),
            ("src/bin/seeddesk-merge-manager.rs", "fn main() {}"),
                ("crates/seeddesk-workflow/src/bin/scheduler-history.rs", "fn main() {}"),
            ("src/borrowed_fixture.rs", "use seeddesk::broker_fixture::VALUE;\n#[cfg(feature=\"unavailable-in-this-compilation\")] fn unused() { unrelated_fixture::VALUE; }"),
            ("crates/unrelated_fixture/Cargo.toml", "[package]\nname='unrelated-fixture'\n"),
            ("crates/unrelated_fixture/src/lib.rs", "pub const VALUE:u8=1;"),
            ("host/native_fixture/Cargo.toml", "[package]\nname='isolated-fixture'\n[workspace]\n[[bin]]\nname='isolated-fixture'\npath='main.rs'\n[lib]\npath='lib.rs'\n"),
            ("host/native_fixture/Cargo.lock", "isolated lock"),
            ("host/native_fixture/main.rs", "extern crate self as seeddesk;\n#[path=\"../../src/borrowed_fixture.rs\"] mod borrowed_fixture;\nmod broker_fixture;\nuse isolated_fixture::VALUE;"),
            ("host/native_fixture/broker_fixture.rs", "pub const VALUE: u8 = 2;"),
            ("host/native_fixture/lib.rs", "pub const VALUE: u8 = 3;"),
            ("scripts/compiler_fixture.py", "import helper_fixture"),
            ("scripts/helper_fixture.py", "# actual native compiler dependency"),
            ("host/programs.json", r#"{"version":1,"programs":[{"id":"root-fixture","manifest":"host/native_fixture/Cargo.toml","source":"host/native_fixture/main.rs","binary":"isolated-fixture","root":true,"compiler_recipe":"scripts/compiler_fixture.py"},{"id":"account-fixture","manifest":"Cargo.toml","source":"src/bin/seeddeskctl.rs","binary":"seeddeskctl","root":false}]}"#),
        ];
        let closure = root_closure(&Tree::new(&files)).unwrap();
        for path in [
            "src/borrowed_fixture.rs",
            "host/native_fixture/Cargo.toml",
            "host/native_fixture/Cargo.lock",
            "scripts/helper_fixture.py",
        ] {
            assert!(closure.contains(path), "missing actual root input {path}");
        }
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/lib.rs",
            "src/broker_fixture.rs",
            "src/bin/seeddesk.rs",
            "src/bin/seeddeskctl.rs",
            "crates/unrelated_fixture/Cargo.toml",
            "crates/unrelated_fixture/src/lib.rs",
        ] {
            assert!(
                !closure.contains(path),
                "account input entered root closure: {path}"
            );
        }
        let malformed_account_library = files
            .iter()
            .map(|(path, source)| {
                (
                    *path,
                    if *path == "src/lib.rs" {
                        "#[path=computed_fixture()] mod broker_fixture;"
                    } else {
                        *source
                    },
                )
            })
            .collect::<Vec<_>>();
        assert!(root_closure(&Tree::new(&malformed_account_library)).is_ok());
        let dependent = files.iter().map(|(path, source)| (*path, if *path == "host/native_fixture/Cargo.toml" {
            "[package]\nname='isolated-fixture'\n[workspace]\n[[bin]]\nname='isolated-fixture'\npath='main.rs'\n[lib]\npath='lib.rs'\n[dependencies]\nseeddesk={path='../..'}\n"
        } else { *source })).collect::<Vec<_>>();
        let closure = root_closure(&Tree::new(&dependent)).unwrap();
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/lib.rs",
            "src/broker_fixture.rs",
        ] {
            assert!(
                closure.contains(path),
                "actual desktop-library dependency is missing: {path}"
            );
        }
    }

    #[test]
    fn a_walk_observation_reuses_only_unchanged_reads_and_path_inventory() {
        let old = Tree::new(&[("input.rs", "old"), ("account.rs", "account")]);
        let reads = BTreeSet::from(["input.rs".to_owned()]);
        // Tree fixture identifiers represent content length; use unequal
        // lengths so this test changes the observed object identity too.
        assert!(source_observation_matches(
            &old,
            &Tree::new(&[
                ("input.rs", "old"),
                ("account.rs", "different account body")
            ]),
            &reads
        ));
        assert!(!source_observation_matches(
            &old,
            &Tree::new(&[
                ("input.rs", "different root body"),
                ("account.rs", "account")
            ]),
            &reads
        ));
        assert!(!source_observation_matches(
            &old,
            &Tree::new(&[
                ("input.rs", "old"),
                ("account.rs", "account"),
                ("new_module.rs", "new")
            ]),
            &reads
        ));
    }

    #[test]
    fn native_role_cannot_hide_a_different_cargo_target() {
        let files = [
            (
                "host/programs.json",
                r#"{"version":1,"programs":[{"id":"fixture","manifest":"host/fixture/Cargo.toml","source":"host/fixture/main.rs","binary":"fixture","root":true,"compiler_recipe":"scripts/fixture.py"}]}"#,
            ),
            (
                "host/fixture/Cargo.toml",
                "[package]\nname='fixture'\n[[bin]]\nname='fixture'\npath='other.rs'\n",
            ),
            ("host/fixture/main.rs", "fn main() {}"),
            ("host/fixture/other.rs", "fn main() {}"),
            ("scripts/fixture.py", "# fixture compiler"),
        ];
        assert!(native_programs(&Tree::new(&files))
            .unwrap_err()
            .is::<SourceWalkRefusal>());
    }

    #[test]
    fn indirect_root_dependency_admits_the_common_root_build_inputs() {
        let mut files = Tree::minimal();
        files.extend([
            ("host/programs.json", r#"{"version":1,"programs":[{"id":"fixture","manifest":"host/fixture/Cargo.toml","source":"host/fixture/main.rs","binary":"fixture","root":true,"compiler_recipe":"scripts/fixture.py"},{"id":"account","manifest":"Cargo.toml","source":"src/bin/seeddeskctl.rs","binary":"seeddeskctl","root":false}]}"#),
            ("host/fixture/Cargo.toml", "[package]\nname='fixture'\n[[bin]]\nname='fixture'\npath='main.rs'\n[dependencies]\nfixture-bridge={path='../fixture_bridge'}\n"),
            ("host/fixture/main.rs", "use fixture_bridge::VALUE;"),
            ("host/fixture_bridge/Cargo.toml", "[package]\nname='fixture-bridge'\n[dependencies]\nseeddesk={path='../..'}\n"),
            ("host/fixture_bridge/src/lib.rs", "pub const VALUE:u8=1;"),
            ("scripts/fixture.py", "# fixture compiler"),
            ("Cargo.lock", "root lock"),
            ("build.rs", "fn main() {}"),
        ]);
        files.iter_mut().find(|(path,_)| *path == "Cargo.toml").unwrap().1 = "[package]\nname='seeddesk'\n[[bin]]\nname='seeddeskctl'\npath='src/bin/seeddeskctl.rs'\n";
        let closure = root_closure(&Tree::new(&files)).unwrap();
        for path in ["Cargo.toml", "Cargo.lock", "build.rs", "src/lib.rs"] {
            assert!(closure.contains(path), "missing indirect root input {path}");
        }
    }

    #[test]
    fn root_setup_follows_the_sudo_recipe_and_raw_source_declaration() {
        let tree = Tree::new(&[
            ("Makefile", "ifeq (0,0)\nrun-fast: prepare-fixture\n\t/bin/sh ./scripts/root-setup.sh\nprepare-fixture:\n\t./scripts/prepare-fixture.sh\ncheck:\n\t./scripts/gate-fixture.sh\nelse\ninclude scripts/account.mk\nendif\n"),
            ("scripts/account.mk", "account-only recipes"),
            ("scripts/prepare-fixture.sh", "# actual prerequisite\nas_user env \\\n    FLAG=value \\\n    ./scripts/account-gate-fixture.sh\n"),
            ("scripts/account-gate-fixture.sh", "python3 scripts/account_gate_fixture.py"),
            ("scripts/account_gate_fixture.py", "# account-only gate"),
            ("scripts/gate-fixture.sh", "python3 scripts/gate_fixture.py"),
            ("scripts/gate_fixture.py", "# account gate"),
            ("scripts/root-setup.sh", "exec /usr/bin/python3 -I -B \"$ROOT/host/setup_fixture/entry.py\""),
            ("host/setup_fixture/entry.py", "producer = 'scripts/producer_fixture.py'"),
            ("scripts/producer_fixture.py", "from sources_fixture import RootSetupSources\nSOURCES = RootSetupSources('host/setup_fixture/sources.json')"),
            ("scripts/sources_fixture.py", "class RootSetupSources: pass"),
            ("host/setup_fixture/sources.json", r#"{"version":1,"files":[{"source":"host/setup_fixture/apply.py","name":"apply.py","root":true}]}"#),
            ("host/setup_fixture/apply.py", "# fixed root recipe"),
        ]);
        let mut closure = BTreeSet::new();
        root_setup_closure(&tree, &[], &mut closure).unwrap();
        for path in [
            "Makefile",
            "scripts/root-setup.sh",
            "host/setup_fixture/entry.py",
            "host/setup_fixture/sources.json",
            "host/setup_fixture/apply.py",
            "scripts/sources_fixture.py",
        ] {
            assert!(closure.contains(path), "missing declared sudo input {path}");
        }
        assert!(closure.contains("scripts/prepare-fixture.sh"));
        assert!(!closure.contains("scripts/gate-fixture.sh"));
        assert!(!closure.contains("scripts/account-gate-fixture.sh"));
        assert!(!closure.contains("scripts/account_gate_fixture.py"));
        assert!(!closure.contains("scripts/gate_fixture.py"));
        assert!(!closure.contains("scripts/account.mk"));
        assert!(closure.contains("scripts/producer_fixture.py"));
    }

    struct Tree {
        entries: BTreeMap<String, String>,
        contents: BTreeMap<String, Vec<u8>>,
    }

    impl Tree {
        fn new(files: &[(&str, &str)]) -> Self {
            let mut entries = BTreeMap::new();
            let mut contents = BTreeMap::new();
            for (path, body) in files {
                entries.insert((*path).to_owned(), format!("blob:{}", body.len()));
                contents.insert((*path).to_owned(), body.as_bytes().to_vec());
            }
            Self { entries, contents }
        }

        /// The smallest tree that is a SeedDesk revision at all: a broker that
        /// reaches one module, and a module nothing standing reaches.
        fn minimal() -> Vec<(&'static str, &'static str)> {
            vec![
                (
                    "src/bin/seeddesk.rs",
                    "fn main() { seeddesk::hardware::run() }",
                ),
                (
                    "src/bin/seeddeskctl.rs",
                    "fn main() { seeddesk::hardware::run() }",
                ),
                ("src/bin/seeddesk-merge-manager.rs", "fn main() {}"),
                (
                    "crates/seeddesk-workflow/src/bin/scheduler-history.rs",
                    "fn main() {}",
                ),
                ("src/lib.rs", "pub mod hardware;\npub mod notepad;"),
                ("src/hardware.rs", "pub fn run() {}"),
                ("src/notepad.rs", "pub fn edit() {}"),
                ("Cargo.toml", "[package]"),
                ("Cargo.lock", "# lock"),
                ("build.rs", "fn main() {}"),
            ]
        }

        fn with(path: &str, body: &'static str) -> Vec<(&'static str, &'static str)> {
            let mut files = Self::minimal();
            for entry in &mut files {
                if entry.0 == path {
                    entry.1 = body;
                }
            }
            files
        }
    }

    impl RevisionTree for Tree {
        fn entries(&self) -> &BTreeMap<String, String> {
            &self.entries
        }

        fn read(&self, path: &str) -> Result<Vec<u8>> {
            self.contents
                .get(path)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("{path} is not in this tree"))
        }
    }

    /// Every module file the closure's modules declare for tests alone, and
    /// everything those declare in turn: what the closure deliberately leaves
    /// out, so a test can tell it from a file the walk does not understand.
    fn test_module_tree<T: RevisionTree>(tree: &T, closure: &BTreeSet<String>) -> BTreeSet<String> {
        let declared = |module: &ModuleFile| {
            submodule_edges(&read_source(tree, &module.path).unwrap(), module)
                .expect("readable declarations")
        };
        let walked = binary_closure(tree, false, false).unwrap();
        let mut queue = walked
            .modules
            .iter()
            .filter(|module| module.path.ends_with(".rs"))
            .flat_map(|module| declared(module).test_only)
            .collect::<Vec<_>>();
        let mut found = BTreeSet::new();
        let mut visited = BTreeSet::new();
        while let Some(module) = queue.pop() {
            if closure.contains(&module.path)
                || !tree.entries().contains_key(&module.path)
                || !visited.insert(module.clone())
            {
                continue;
            }
            found.insert(module.path.clone());
            let Submodules {
                compiled,
                test_only,
            } = declared(&module);
            queue.extend(compiled.into_iter().chain(test_only));
        }
        found
    }

    /// The closure is what the standing binaries reach, not what the crate
    /// declares. A lib module none of them uses is carried by a preview.
    #[test]
    fn a_module_no_standing_binary_uses_is_outside_the_closure() {
        let closure = standing_closure(&Tree::new(&Tree::minimal())).unwrap();
        assert!(closure.contains("src/hardware.rs"));
        assert!(!closure.contains("src/notepad.rs"));
        assert!(closure.contains("src/lib.rs"));
        assert!(closure.contains("Cargo.lock"));
    }

    /// A file a standing binary compiles in is part of it, resolved from the
    /// including file's directory as rustc resolves it; one only an unreached
    /// module compiles in is not.
    #[test]
    fn a_file_a_standing_binary_compiles_in_joins_the_closure() {
        let mut files = Tree::with(
            "src/bin/seeddeskctl.rs",
            "const LIST: &str = include_str!(\"../../config/fixture-list.json\");\nfn main() {}",
        );
        files.extend([
            ("config/fixture-list.json", "{}"),
            (
                "src/notepad.rs",
                "const PAPER: &[u8] = include_bytes!(\"../config/fixture-paper.bin\");",
            ),
            ("config/fixture-paper.bin", "paper"),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("config/fixture-list.json"));
        assert!(!closure.contains("config/fixture-paper.bin"));
        assert!(could_be_a_standing_input("config/fixture-list.json"));
    }

    #[test]
    fn an_include_outside_the_repository_or_computed_names_nothing() {
        assert!(include_edges(
            "include_str!(\"../../../outside.json\"); include_bytes!(env!(\"FIXTURE\"));",
            "src/bin/seeddeskctl.rs",
        )
        .unwrap()
        .is_empty());
        for prefix in ["r", "br", "cr"] {
            for hashes in ["", "#", "##"] {
                let source = format!("const TEXT = {prefix}{hashes}\"include!(unknown) /* unfinished\"{hashes}; include_str!(\"fixture.bin\");");
                assert_eq!(
                    include_edges(&source, "src/fixture-standing.rs").unwrap(),
                    ["src/fixture.bin"]
                );
            }
        }
        assert_eq!(
            include_edges("include_str!(\"./fixture.txt\")", "src/hardware.rs").unwrap(),
            ["src/fixture.txt"]
        );
    }

    #[test]
    fn manifest_comments_are_not_rust_include_tokens() {
        let files = Tree::with(
            "Cargo.toml",
            "[package]\n# Reads fixture-protocols/*.xml; include_str!(unknown) is only prose\n",
        );
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("Cargo.toml"));
        assert!(closure.contains("src/hardware.rs"));
    }

    #[test]
    fn ordinary_strings_and_comments_do_not_invent_module_references() {
        let files = Tree::with(
            "src/hardware.rs",
            r###"
// use crate::notepad;
/* seeddesk::notepad::run(); */
const EXAMPLE: &str = r#"use crate::notepad;
mod fixture_phantom;
include!(unknown);
"#;
pub fn run() {}
"###,
        );
        let base = Tree::new(&files);
        assert!(!standing_closure(&base).unwrap().contains("src/notepad.rs"));
        assert!(!root_closure(&base).unwrap().contains("src/notepad.rs"));
        assert!(
            standing_closure_changes(&base, &changed(&files, "src/notepad.rs"))
                .unwrap()
                .is_empty()
        );
        // A real reference, including one separated by comments, keeps its
        // dependency even when the edge is removed in the candidate.
        let reached = Tree::new(&Tree::with(
            "src/hardware.rs",
            "pub fn run() { crate::notepad /* gap */ ::run(); }",
        ));
        assert!(standing_closure(&reached)
            .unwrap()
            .contains("src/notepad.rs"));
        assert_eq!(
            standing_closure_changes(&reached, &changed(&files, "src/notepad.rs")).unwrap(),
            ["src/hardware.rs", "src/notepad.rs"]
        );
        for source in ["use\ncrate /* gap */ ::{notepad};", "use crate::{notepad};"] {
            let tree = Tree::new(&Tree::with("src/hardware.rs", source));
            assert!(standing_closure(&tree).unwrap().contains("src/notepad.rs"));
        }
    }

    #[test]
    fn macros_and_attributes_keep_conservative_literal_reference_edges() {
        for source in [
            "fixture_generate!(\"crate::notepad::run()\");",
            "#[fixture_generate(\"crate::notepad::run()\")] fn run() {}",
            "macro_rules! fixture_generate { () => { other!(r\"crate::notepad::run()\"); }; }",
        ] {
            let files = Tree::with("src/hardware.rs", source);
            assert!(
                standing_closure(&Tree::new(&files))
                    .unwrap()
                    .contains("src/notepad.rs"),
                "{source}"
            );
        }
        let source = "#[doc = \"crate::notepad::run()\"]\npub fn run() {}";
        assert!(
            !standing_closure(&Tree::new(&Tree::with("src/hardware.rs", source)))
                .unwrap()
                .contains("src/notepad.rs")
        );
    }

    #[test]
    fn immutable_blob_reads_recover_after_a_git_failure() {
        let repository = tempfile::tempdir().unwrap();
        source_checkout_git(repository.path(), &["init", "--quiet"]);
        let path = repository.path().join("fixture.rs");
        seeddesk_atomic_file::write(&path, "first").unwrap();
        let object = git(repository.path(), &["hash-object", "-w", "fixture.rs"]).unwrap();
        let object = String::from_utf8(object).unwrap().trim().to_owned();
        let tree = GitRevisionTree {
            repository: repository.path().to_owned(),
            entries: BTreeMap::from([
                ("fixture.rs".to_owned(), object),
                ("missing.rs".to_owned(), "0".repeat(40)),
            ]),
            objects: Mutex::new(None),
        };
        assert!(tree.objects.lock().unwrap().is_none(), "starts lazily");
        assert_eq!(tree.read("fixture.rs").unwrap(), b"first");
        seeddesk_atomic_file::write(&path, "edited while classifying").unwrap();
        assert_eq!(tree.read("fixture.rs").unwrap(), b"first");
        let error = tree.read("missing.rs").unwrap_err();
        assert!(!error.is::<SourceWalkRefusal>(), "{error:#}");
        assert!(
            tree.objects.lock().unwrap().is_none(),
            "discards failed reader"
        );
        assert_eq!(tree.read("fixture.rs").unwrap(), b"first");
    }

    #[test]
    fn diagnostic_evidence_keeps_the_ordinary_walk_and_one_reader_per_edge() {
        let tree = Tree::new(&Tree::with(
            "src/hardware.rs",
            "include_str!(\"../config/fixture-data.json\");",
        ));
        // Add the payload without relying on how the fixture identifies text.
        let mut files = Tree::with(
            "src/hardware.rs",
            "include_str!(\"../config/fixture-data.json\");",
        );
        files.push(("config/fixture-data.json", "{}"));
        let tree_with_payload = Tree::new(&files);
        for root_only in [false, true] {
            let evidence = closure_evidence(&tree_with_payload, root_only).unwrap();
            let ordinary = if root_only {
                root_closure(&tree_with_payload)
            } else {
                standing_closure(&tree_with_payload)
            }
            .unwrap();
            assert_eq!(evidence.inputs, ordinary);
            assert_eq!(
                evidence.reached_from["config/fixture-data.json"],
                "src/hardware.rs"
            );
            assert!(evidence
                .reached_from
                .keys()
                .all(|path| evidence.inputs.contains(path)));
        }
        assert!(!closure_evidence(&tree, false)
            .unwrap()
            .inputs
            .contains("config/fixture-data.json"));
    }

    #[test]
    fn include_literal_tokens_cover_trivia_delimiters_and_rust_strings() {
        for name in ["include", "include_str", "include_bytes"] {
            for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
                for literal in [
                    "\"../fixture-payload.bin\"",
                    "r\"../fixture-payload.bin\"",
                    "r#\"../fixture-payload.bin\"#",
                    "r##\"../fixture-payload.bin\"##",
                    "\"..\\x2f\\u{66}ixture-\\\n    payload.bin\"",
                ] {
                    let source = format!("{name} /* outer /* nested */ comment */ ! // break\n{open}\n{literal}, /* trailing */ {close}");
                    assert_eq!(
                        include_edges(&source, "src/fixture-standing.rs").unwrap(),
                        ["fixture-payload.bin"],
                        "{source}"
                    );
                }
            }
        }
        assert!(include_edges(
            "other_include_str!(\"fixture.bin\"); let s = \"include_str!(\\\"hidden.bin\\\")\";",
            "src/fixture-standing.rs"
        )
        .unwrap()
        .is_empty());
        for source in [
            "include!(some_path)",
            "include_str!(\"unfinished)",
            "include_bytes!(r#\"unfinished\")",
            "include_str!(\"bad\\q\")",
            "include!(\"fixture.bin\", other)",
            "include!(\"fixture.bin\"]",
            "include!(/* unfinished",
        ] {
            assert!(
                include_edges(source, "src/fixture-standing.rs").is_err(),
                "{source}"
            );
        }
    }

    #[test]
    fn wrapped_and_raw_payload_only_changes_join_the_standing_closure() {
        for source in ["pub fn run() {} const DATA: &str = include_str!(\n \"../config/fixture-new-payload.json\"\n);", "pub fn run() {} const DATA: &[u8] = include_bytes! { r##\"../config/fixture-new-payload.json\"## };", "pub fn run() {} include! [ \"../config/fixture-new-payload.json\" ];"] {
            let mut files = Tree::minimal();
            for entry in &mut files { if entry.0 == "src/hardware.rs" { entry.1 = source; } }
            files.push(("config/fixture-new-payload.json", "old"));
            files.push(("src/notepad.rs", "include_str!(r\"../config/fixture-unreached.json\");"));
            files.push(("config/fixture-unreached.json", "old"));
            let base = Tree::new(&files);
            for entry in &mut files { if entry.0.starts_with("config/fixture-") { entry.1 = "changed"; } }
            assert_eq!(standing_closure_changes(&base, &Tree::new(&files)).unwrap(), ["config/fixture-new-payload.json"]);
        }
        let files = Tree::with(
            "src/hardware.rs",
            "pub fn run() {} const DATA: &str = include_str!(unknown_path);",
        );
        assert!(standing_closure(&Tree::new(&files))
            .unwrap_err()
            .downcast_ref::<SourceWalkRefusal>()
            .is_some());
    }

    /// Guards against stale static path lists offering previews for newly reached modules:
    /// recomputing from the revision adds a module to the closure in the same commit that reaches
    /// it.
    #[test]
    fn a_module_the_broker_starts_using_joins_the_closure_immediately() {
        let files = Tree::with("src/hardware.rs", "pub fn run() { crate::notepad::edit() }");
        assert!(standing_closure(&Tree::new(&files))
            .unwrap()
            .contains("src/notepad.rs"));
    }

    /// Grouped imports name a module inside braces with no `::` after it, and
    /// they are how this crate imports nearly everything.
    #[test]
    fn a_grouped_import_reaches_every_module_it_names() {
        let files = Tree::with(
            "src/hardware.rs",
            "use crate::{notepad, other};\npub fn run() { notepad::edit() }",
        );
        assert!(standing_closure(&Tree::new(&files))
            .unwrap()
            .contains("src/notepad.rs"));
    }

    #[test]
    fn a_wrapped_grouped_import_reaches_its_modules() {
        let files = Tree::with(
            "src/hardware.rs",
            "use crate::{\n    other::Thing,\n    notepad,\n};\npub fn run() {}",
        );
        assert!(standing_closure(&Tree::new(&files))
            .unwrap()
            .contains("src/notepad.rs"));
    }

    /// An alias names the module once and never again.
    #[test]
    fn an_aliased_import_still_reaches_its_module() {
        let files = Tree::with(
            "src/hardware.rs",
            "use crate::notepad as editor;\npub fn run() { editor::edit() }",
        );
        assert!(standing_closure(&Tree::new(&files))
            .unwrap()
            .contains("src/notepad.rs"));
    }

    #[test]
    fn a_longer_identifier_is_not_a_module_reference() {
        let files = Tree::with(
            "src/hardware.rs",
            "pub fn run() { let my_notepad = 1; my_notepad::nothing(); }",
        );
        assert!(!standing_closure(&Tree::new(&files))
            .unwrap()
            .contains("src/notepad.rs"));
    }

    /// A binary's own `mod` declarations are edges. The crate root's are not:
    /// the lib compiles every module it declares, but a standing binary links
    /// only the ones it uses, which is the distinction the closure draws.
    #[test]
    fn binary_submodules_are_reached_and_crate_root_declarations_are_not() {
        let mut files = Tree::with(
            "src/bin/seeddeskctl.rs",
            "mod helper;\nfn main() { helper::help() }",
        );
        files.push(("src/bin/helper.rs", "pub fn help() {}"));
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("src/bin/helper.rs"));
        assert!(
            !closure.contains("src/notepad.rs"),
            "the crate root declares it, but nothing standing links it"
        );
    }

    #[test]
    fn reached_library_submodules_follow_ordinary_and_explicit_layouts() {
        let mut files = Tree::with(
            "src/hardware.rs",
            "#[path = \"hardware/notepad.rs\"]\nmod helper;\npub fn run() { helper::help() }",
        );
        files.push((
            "src/hardware/notepad.rs",
            "mod pencil;\npub fn help() { pencil::write() }",
        ));
        files.push(("src/hardware/pencil/mod.rs", "mod lead;\npub fn write() {}"));
        files.push(("src/hardware/pencil/lead.rs", "pub fn write() {}"));
        // Neither the logical module name nor the selected file's stem
        // introduces another directory for a path-loaded module's children.
        files.push(("src/hardware/notepad/pencil/mod.rs", ""));
        files.push(("src/hardware/helper/pencil/mod.rs", ""));

        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("src/hardware/notepad.rs"));
        assert!(closure.contains("src/hardware/pencil/mod.rs"));
        assert!(closure.contains("src/hardware/pencil/lead.rs"));
        assert!(!closure.contains("src/hardware/notepad/pencil/mod.rs"));
        assert!(!closure.contains("src/hardware/helper/pencil/mod.rs"));
    }

    #[test]
    fn path_loaded_children_keep_their_loading_context() {
        for declarations in [
            "mod pencil;\n#[path = \"hardware/pencil.rs\"]\nmod alias;",
            "#[path = \"hardware/pencil.rs\"]\nmod alias;\nmod pencil;",
        ] {
            let mut files = Tree::with("src/hardware.rs", declarations);
            files.extend([
                (
                    "src/hardware/pencil.rs",
                    "mod lead;\n#[cfg(test)]\nmod checks;",
                ),
                ("src/hardware/lead.rs", "mod graphite;"),
                ("src/hardware/lead/graphite.rs", ""),
                ("src/hardware/pencil/lead.rs", "mod graphite;"),
                ("src/hardware/pencil/lead/graphite.rs", ""),
                ("src/hardware/checks.rs", "mod ink;"),
                ("src/hardware/checks/ink.rs", ""),
                ("src/hardware/pencil/checks.rs", "mod ink;"),
                ("src/hardware/pencil/checks/ink.rs", ""),
                ("src/hardware/graphite.rs", "unreached"),
            ]);
            let base = Tree::new(&files);
            let standing = standing_closure(&base).unwrap();
            let root = root_closure(&base).unwrap();
            for path in [
                "src/hardware/lead.rs",
                "src/hardware/lead/graphite.rs",
                "src/hardware/pencil/lead.rs",
                "src/hardware/pencil/lead/graphite.rs",
            ] {
                assert!(standing.contains(path), "{path} under {declarations}");
                assert!(root.contains(path), "{path} under {declarations}");
                let changed = files
                    .iter()
                    .map(|(p, body)| {
                        (
                            *p,
                            if *p == path {
                                "changed module input"
                            } else {
                                *body
                            },
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    standing_closure_changes(&base, &Tree::new(&changed)).unwrap(),
                    [path]
                );
                assert_eq!(
                    root_closure_changes(&base, &Tree::new(&changed)).unwrap(),
                    [path]
                );
            }
            let tests = test_module_tree(&base, &standing);
            for path in [
                "src/hardware/checks.rs",
                "src/hardware/checks/ink.rs",
                "src/hardware/pencil/checks.rs",
                "src/hardware/pencil/checks/ink.rs",
            ] {
                assert!(tests.contains(path));
                assert!(!standing.contains(path));
                assert!(!root.contains(path));
            }
            assert!(!standing.contains("src/hardware/graphite.rs"));
        }
    }

    #[test]
    fn unsupported_paths_in_path_loaded_children_remain_typed_refusals() {
        for declaration in [
            "#[path = \"/outside/fixture_ink.rs\"]\nmod ink;",
            "#[path = \"../../fixture_ink.rs\"]\nmod ink;",
            "#[path = unquoted]\nmod ink;",
        ] {
            let mut files = Tree::with(
                "src/hardware.rs",
                "#[path = \"../fixed/fixture_pencil.rs\"]\nmod pencil;",
            );
            files.push(("fixed/fixture_pencil.rs", declaration));
            let tree = Tree::new(&files);
            assert!(standing_closure(&tree)
                .unwrap_err()
                .is::<SourceWalkRefusal>());
            assert!(root_closure(&tree).unwrap_err().is::<SourceWalkRefusal>());
        }
    }

    #[test]
    fn an_installed_native_binary_reaches_its_modules_and_compiler_recipe() {
        let native = STANDING_BINARIES
            .iter()
            .find(|binary| !binary.required)
            .unwrap();
        let mut files = Tree::minimal();
        files.extend([
            (
                native.sources[0],
                "mod fixture_worker;\n#[cfg(test)]\nmod fixture_checks;",
            ),
            (native.build_inputs[0], "compiler recipe"),
            ("host/spawner/fixture_worker.rs", "mod fixture_child;"),
            (
                "host/spawner/fixture_worker/fixture_child.rs",
                "pub fn work() {}",
            ),
            ("host/spawner/fixture_checks.rs", "test source"),
            ("host/spawner/fixture_unused.rs", "unused source"),
            ("host/spawner/tjm.json", "{}"),
            ("scripts/fixture_unrelated.py", "unrelated gate script"),
        ]);
        let base = Tree::new(&files);
        let standing = standing_closure(&base).unwrap();
        let root = root_closure(&base).unwrap();
        for (path, body) in &files {
            if *path == native.sources[0]
                || native.build_inputs.contains(path)
                || path.contains("fixture_worker")
            {
                assert!(standing.contains(*path));
                assert!(root.contains(*path));
                assert!(could_be_a_standing_input(path));
                let changed = format!("{body}\n// changed input");
                let after = files
                    .iter()
                    .map(|(p, b)| (*p, if p == path { changed.as_str() } else { *b }))
                    .collect::<Vec<_>>();
                assert_eq!(
                    standing_closure_changes(&base, &Tree::new(&after)).unwrap(),
                    [*path]
                );
                assert_eq!(
                    root_closure_changes(&base, &Tree::new(&after)).unwrap(),
                    [*path]
                );
            } else if path.starts_with("host/") || path.starts_with("scripts/") {
                assert!(!standing.contains(*path));
                assert!(!root.contains(*path));
            }
        }
        let repository = tempfile::tempdir().unwrap();
        assert!(matches!(
            root_code_changes_for_range(
                repository.path(),
                &"a".repeat(40),
                &"b".repeat(40),
                &[native.build_inputs[0].to_owned()],
            ),
            RootCodeChanges::Unknown { .. }
        ));
    }

    #[test]
    fn native_roots_may_be_absent_in_old_revisions_but_not_incomplete() {
        let native = STANDING_BINARIES
            .iter()
            .find(|binary| !binary.required)
            .unwrap();
        let old = Tree::new(&Tree::minimal());
        assert!(!standing_closure(&old).unwrap().contains(native.sources[0]));
        let mut files = Tree::minimal();
        files.extend([
            (native.sources[0], "fn main() {}"),
            (native.build_inputs[0], "recipe"),
        ]);
        let installed = Tree::new(&files);
        for changes in [
            standing_closure_changes(&old, &installed).unwrap(),
            root_closure_changes(&old, &installed).unwrap(),
            standing_closure_changes(&installed, &old).unwrap(),
            root_closure_changes(&installed, &old).unwrap(),
        ] {
            assert_eq!(
                changes.into_iter().collect::<BTreeSet<_>>(),
                BTreeSet::from([
                    native.sources[0].to_owned(),
                    native.build_inputs[0].to_owned()
                ])
            );
        }
        for absent in [native.sources[0], native.build_inputs[0]] {
            let incomplete = files
                .iter()
                .copied()
                .filter(|(path, _)| *path != absent)
                .collect::<Vec<_>>();
            let tree = Tree::new(&incomplete);
            assert!(standing_closure(&tree)
                .unwrap_err()
                .is::<SourceWalkRefusal>());
            assert!(root_closure(&tree).unwrap_err().is::<SourceWalkRefusal>());
        }
    }

    #[test]
    fn native_compiler_recipe_inputs_follow_imports_without_an_input_list() {
        let native = STANDING_BINARIES
            .iter()
            .find(|binary| !binary.required)
            .unwrap();
        let mut files = Tree::minimal();
        files.extend([
            (native.sources[0], "fn main() {}"),
            (
                native.build_inputs[0],
                "from fixture_compiler import build\nbuild()",
            ),
            (
                "scripts/fixture_compiler.py",
                "import fixture_compile_policy\ndef build(): pass",
            ),
            (
                "scripts/fixture_compile_policy.py",
                "import fixture_compiler\nFLAGS = ('-O',)",
            ),
            ("scripts/fixture_unused.py", "unrelated account tool"),
        ]);
        let base = Tree::new(&files);
        for path in [
            "scripts/fixture_compiler.py",
            "scripts/fixture_compile_policy.py",
        ] {
            assert!(!standing_closure(&base).unwrap().contains(path));
            assert!(root_closure(&base).unwrap().contains(path));
            let after = changed(&files, path);
            assert!(standing_closure_changes(&base, &after).unwrap().is_empty());
            assert_eq!(root_closure_changes(&base, &after).unwrap(), [path]);
        }
        assert!(!root_closure(&base)
            .unwrap()
            .contains("scripts/fixture_unused.py"));
        let mut disconnected = files.clone();
        disconnected
            .iter_mut()
            .find(|(path, _)| *path == native.build_inputs[0])
            .unwrap()
            .1 = "# import fixture_compiler\nexample = 'import fixture_compiler'";
        let disconnected = Tree::new(&disconnected);
        assert!(!root_closure(&disconnected)
            .unwrap()
            .contains("scripts/fixture_compiler.py"));
        assert_eq!(
            root_closure_changes(&base, &disconnected).unwrap(),
            [native.build_inputs[0]]
        );
    }

    #[test]
    fn scheduler_history_is_optional_standing_account_code() {
        let source = "crates/seeddesk-workflow/src/bin/scheduler-history.rs";
        let module = "crates/seeddesk-workflow/src/bin/fixture_history.rs";
        let mut files = Tree::with(
            source,
            "mod fixture_history;\nfn main() { fixture_history::run() }",
        );
        files.push((module, "pub fn run() {}"));
        let tree = Tree::new(&files);
        let standing = standing_closure(&tree).unwrap();
        let root = root_closure(&tree).unwrap();
        for path in [source, module] {
            assert!(standing.contains(path));
            assert!(!root.contains(path));
            assert_eq!(
                standing_closure_changes(&tree, &changed(&files, path)).unwrap(),
                [path]
            );
        }
        files.retain(|(path, _)| *path != source);
        let without_bin = Tree::new(&files);
        let without = standing_closure(&without_bin).unwrap();
        assert!(!without.contains(source));
        assert!(!without.contains(module));
        assert_eq!(
            standing_closure_changes(&tree, &without_bin).unwrap(),
            [source]
        );
        files.retain(|(path, _)| *path != module);
        assert_eq!(
            standing_closure_changes(&tree, &Tree::new(&files)).unwrap(),
            [module, source]
        );
    }

    /// The daemon, a required standing binary that never runs as root,
    /// which a revision may hold in either of its places.
    fn merge_manager() -> &'static StandingBinary {
        STANDING_BINARIES
            .iter()
            .find(|binary| binary.required && binary.sources.len() > 1)
            .unwrap()
    }

    fn daemon_package(
        manifest: &'static str,
        main: &'static str,
    ) -> Vec<(&'static str, &'static str)> {
        let daemon = merge_manager();
        let mut files = Tree::minimal();
        files.retain(|(path, _)| *path != daemon.sources[0]);
        files.extend([
            ("crates/seeddesk-merge-manager/Cargo.toml", manifest),
            (daemon.sources[1], main),
        ]);
        files
    }

    /// Both daemon placements (`src/bin/` path-loaded children vs standalone `main.rs` package)
    /// reach identical root modules and leave tests, integration tests, and Test Job mappings
    /// previewable.
    /// A standalone package adds only its manifest, and moving the daemon changes nothing running
    /// as root.
    #[test]
    fn the_merge_manager_is_walked_alike_in_the_root_package_and_its_own() {
        const LEDGER: &str = "use seeddesk::notepad;\npub fn post() { notepad::edit() }";
        let daemon = merge_manager();
        let mut inside = Tree::with(
            daemon.sources[0],
            concat!(
                "#[path = \"seeddesk-merge-manager/fixture_ledger.rs\"]\n",
                "mod fixture_ledger;\n",
                "#[cfg(test)]\n",
                "#[path = \"seeddesk-merge-manager/fixture_audits.rs\"]\n",
                "mod fixture_audits;\n",
                "fn main() { fixture_ledger::post() }",
            ),
        );
        inside.extend([
            ("src/bin/seeddesk-merge-manager/fixture_ledger.rs", LEDGER),
            (
                "src/bin/seeddesk-merge-manager/fixture_audits.rs",
                "fn audit() {}",
            ),
            ("src/bin/seeddesk-merge-manager/tjm.json", "{}"),
        ]);
        let mut own = daemon_package(
            "[package]\nname = \"seeddesk-merge-manager\"\n[dependencies]\nseeddesk = { path = \"../..\", default-features = false }",
            concat!(
                "mod fixture_ledger;\n",
                "#[cfg(test)]\n",
                "mod fixture_audits;\n",
                "fn main() { fixture_ledger::post() }",
            ),
        );
        own.extend([
            (
                "crates/seeddesk-merge-manager/src/fixture_ledger.rs",
                LEDGER,
            ),
            (
                "crates/seeddesk-merge-manager/src/fixture_audits.rs",
                "fn audit() {}",
            ),
            (
                "crates/seeddesk-merge-manager/tests/fixture_pipeline.rs",
                "fn pipeline() { seeddesk::notepad::edit() }",
            ),
            ("crates/seeddesk-merge-manager/tjm.json", "{}"),
            ("crates/seeddesk-merge-manager/src/tjm.json", "{}"),
        ]);
        let (inside_tree, own_tree) = (Tree::new(&inside), Tree::new(&own));

        let moved = |path: &String| {
            if path == daemon.sources[0] {
                daemon.sources[1].to_owned()
            } else if let Some(rest) = path.strip_prefix("src/bin/seeddesk-merge-manager/") {
                format!("crates/seeddesk-merge-manager/src/{rest}")
            } else {
                path.clone()
            }
        };
        let inside_closure = standing_closure(&inside_tree).unwrap();
        let mut expected = inside_closure.iter().map(moved).collect::<BTreeSet<_>>();
        expected.insert("crates/seeddesk-merge-manager/Cargo.toml".to_owned());
        let own_closure = standing_closure(&own_tree).unwrap();
        assert_eq!(own_closure, expected);
        for reached in [
            daemon.sources[1],
            "crates/seeddesk-merge-manager/src/fixture_ledger.rs",
            "src/notepad.rs",
        ] {
            assert!(own_closure.contains(reached), "{reached} is built in");
        }
        assert!(inside_closure.contains("src/notepad.rs"));
        assert_eq!(
            root_closure(&inside_tree).unwrap(),
            root_closure(&own_tree).unwrap()
        );

        for (path, standing) in [
            ("crates/seeddesk-merge-manager/src/fixture_ledger.rs", true),
            ("crates/seeddesk-merge-manager/Cargo.toml", true),
            ("src/notepad.rs", true),
            ("crates/seeddesk-merge-manager/src/fixture_audits.rs", false),
            (
                "crates/seeddesk-merge-manager/tests/fixture_pipeline.rs",
                false,
            ),
            ("crates/seeddesk-merge-manager/tjm.json", false),
            ("crates/seeddesk-merge-manager/src/tjm.json", false),
        ] {
            let after = changed(&own, path);
            let expected = if standing {
                vec![path.to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(
                standing_closure_changes(&own_tree, &after).unwrap(),
                expected,
                "{path}"
            );
            assert!(
                root_closure_changes(&own_tree, &after).unwrap().is_empty(),
                "{path} never runs as root"
            );
        }

        // The move itself is a change to the daemon, read on both sides.
        let moving = standing_closure_changes(&inside_tree, &own_tree).unwrap();
        for path in daemon.sources {
            assert!(moving.contains(&(*path).to_owned()), "{path} moved");
        }
    }

    #[test]
    fn a_revision_holding_the_merge_manager_in_both_places_or_neither_is_refused() {
        let daemon = merge_manager();
        let mut both = Tree::minimal();
        both.extend([
            ("crates/seeddesk-merge-manager/Cargo.toml", "[package]"),
            (daemon.sources[1], "fn main() {}"),
        ]);
        let mut neither = Tree::minimal();
        neither.retain(|(path, _)| *path != daemon.sources[0]);
        for (files, wording) in [(both, "at both"), (neither, "does not contain")] {
            let error = standing_closure(&Tree::new(&files)).unwrap_err();
            assert!(error.is::<SourceWalkRefusal>(), "{error:#}");
            assert!(error.to_string().contains(wording), "{error:#}");
        }
    }

    #[test]
    fn commented_and_raw_library_modules_remain_in_both_closures() {
        for declaration in [
            "pub mod fixture_driftwood; // explanation",
            "mod fixture_driftwood; /* explanation */",
            "pub(crate) /* visibility */ mod /* name */ r#fixture_driftwood /* terminator */ ;",
            "#[macro_use] pub mod r#fixture_driftwood;",
            "#[path = \"fixture//fixture_driftwood.rs\"] pub mod fixture_driftwood; // path",
        ] {
            let mut files = Tree::minimal();
            files.retain(|(path, _)| {
                !matches!(
                    *path,
                    "Cargo.toml" | "src/bin/seeddesk.rs" | "src/bin/seeddeskctl.rs"
                )
            });
            files.extend([
                (
                    "Cargo.toml",
                    "[package]\n[dependencies]\nfixture-tide = { path = \"crates/fixture-tide\" }",
                ),
                (
                    "src/bin/seeddesk.rs",
                    "fn main() { fixture_tide::fixture_driftwood::run() }",
                ),
                (
                    "src/bin/seeddeskctl.rs",
                    "fn main() { fixture_tide::fixture_driftwood::run() }",
                ),
                (
                    "crates/fixture-tide/Cargo.toml",
                    "[package]\nname = \"fixture-tide\"",
                ),
                ("crates/fixture-tide/src/lib.rs", declaration),
            ]);
            let module = if declaration.contains("#[path") {
                "crates/fixture-tide/src/fixture/fixture_driftwood.rs"
            } else {
                "crates/fixture-tide/src/fixture_driftwood.rs"
            };
            let child = if declaration.contains("#[path") {
                "crates/fixture-tide/src/fixture/fixture_pebble.rs"
            } else {
                "crates/fixture-tide/src/fixture_driftwood/fixture_pebble.rs"
            };
            files.extend([
                (module, "mod fixture_pebble; // child\npub fn run() {}"),
                (child, "pub fn pebble() {}"),
            ]);
            let base = Tree::new(&files);
            for path in [module, child] {
                let candidate = changed(&files, path);
                assert_eq!(
                    standing_closure_changes(&base, &candidate).unwrap(),
                    vec![path.to_owned()],
                    "{declaration}"
                );
                assert_eq!(
                    root_closure_changes(&base, &candidate).unwrap(),
                    vec![path.to_owned()],
                    "{declaration}"
                );
            }
        }
        let module = ModuleFile::beside_file("src/fixture_shore.rs".to_owned());
        let parsed = declarations("#[cfg(test)] /* attribute */ mod r#fixture_foam; // test\nmod fixture_inline {}\nfn ordinary() {}", &module).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].test_only);
        assert_eq!(parsed[0].name, "fixture_foam");
        let Err(error) = declarations("pub mod fixture_foam ???;", &module) else {
            panic!("a malformed module declaration must be refused");
        };
        assert!(error.is::<SourceWalkRefusal>());
        assert_eq!(
            declarations("/* leading\ncomment */ pub mod fixture_foam;", &module)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn character_literals_do_not_turn_quoted_comment_delimiters_into_comments() {
        for literal in [
            r#"'"'"#,
            r#"'\"'"#,
            r#"'\''"#,
            r#"b'"'"#,
            r#"'\u{22}'"#,
            r#"b'\x22'"#,
        ] {
            for ending in ["", "fn ends(s: &str) -> bool { s.starts_with(\"*/\") }\n"] {
                let kind = if literal.starts_with('b') {
                    "u8"
                } else {
                    "char"
                };
                let declaration = format!(
                    "fn opens(c: {kind}) -> bool {{ c == {literal} }}\nfn starts(s: &str) -> bool {{ s.starts_with(\"/*\") }}\npub mod fixture_driftwood;\n{ending}fn labelled<'a>(s: &'a str) {{ 'outer: loop {{ break 'outer; }} }}\n"
                );
                let mut files = Tree::minimal();
                files.retain(|(path, _)| {
                    !matches!(
                        *path,
                        "Cargo.toml" | "src/bin/seeddesk.rs" | "src/bin/seeddeskctl.rs"
                    )
                });
                files.extend([
                    ("Cargo.toml", "[package]\n[dependencies]\nfixture-tide = { path = \"crates/fixture-tide\" }"),
                    ("src/bin/seeddesk.rs", "fn main() { fixture_tide::fixture_driftwood::run() }"),
                    ("src/bin/seeddeskctl.rs", "fn main() { fixture_tide::fixture_driftwood::run() }"),
                    ("crates/fixture-tide/Cargo.toml", "[package]\nname = \"fixture-tide\""),
                    ("crates/fixture-tide/src/lib.rs", declaration.as_str()),
                    ("crates/fixture-tide/src/fixture_driftwood.rs", "mod fixture_pebble;\npub fn run() {}"),
                    ("crates/fixture-tide/src/fixture_driftwood/fixture_pebble.rs", "pub fn pebble() {}"),
                ]);
                let base = Tree::new(&files);
                let child = "crates/fixture-tide/src/fixture_driftwood/fixture_pebble.rs";
                let candidate = changed(&files, child);
                assert_eq!(
                    standing_closure_changes(&base, &candidate).unwrap(),
                    [child.to_owned()],
                    "{declaration}"
                );
                assert_eq!(
                    root_closure_changes(&base, &candidate).unwrap(),
                    [child.to_owned()],
                    "{declaration}"
                );
            }
        }
    }

    #[test]
    fn root_library_declarations_resolve_directory_modules_and_aliased_paths() {
        for (declaration, module, child) in [
            (
                "pub mod fixture_coral;",
                "src/fixture_coral/mod.rs",
                "src/fixture_coral/fixture_leaf.rs",
            ),
            (
                "#[path = \"fixture_archive/root_source.rs\"]\npub mod fixture_coral;",
                "src/fixture_archive/root_source.rs",
                "src/fixture_archive/fixture_leaf.rs",
            ),
        ] {
            let root = format!(
                "{declaration}\npub mod fixture_unused;\n#[cfg(test)]\nmod fixture_testing;"
            );
            let mut files: Vec<(&str, &str)> = Tree::minimal();
            for (path, source) in &mut files {
                match *path {
                    "src/lib.rs" => *source = &root,
                    "src/bin/seeddesk.rs" => {
                        *source = "fn main() { seeddesk::fixture_coral::run() }";
                    }
                    _ => {}
                }
            }
            files.extend([
                (module, "mod fixture_leaf;\npub fn run() {}"),
                (child, "pub fn leaf() {}"),
                ("src/fixture_unused.rs", "pub fn spare() {}"),
                ("src/fixture_testing.rs", "fn test_only() {}"),
            ]);
            let base = Tree::new(&files);
            for path in [module, child] {
                assert_eq!(
                    standing_closure_changes(&base, &changed(&files, path)).unwrap(),
                    [path]
                );
            }
            for path in ["src/fixture_unused.rs", "src/fixture_testing.rs"] {
                assert!(standing_closure_changes(&base, &changed(&files, path))
                    .unwrap()
                    .is_empty());
            }
        }
    }

    #[test]
    fn unreadable_root_module_declarations_refuse_source_classification() {
        let tree = Tree::new(&Tree::with(
            "src/lib.rs",
            "#[path = unquoted]\nmod fixture_coral;",
        ));
        assert!(standing_closure(&tree)
            .unwrap_err()
            .is::<SourceWalkRefusal>());
    }

    /// A package depending on the root reaches the root modules it names under any dependency key
    /// (including workspace tables), whereas a dev-dependency-only link reaches none.
    /// The daemon's package serves as a stand-in for any such package here.
    #[test]
    fn a_package_built_from_the_root_reaches_root_modules_by_any_name() {
        for (manifest, main, reached) in [
            (
                "[package]\n[dependencies]\nseeddesk = { path = \"../..\" }",
                "use seeddesk::notepad;\nfn main() {}",
                true,
            ),
            (
                "[package]\n[dependencies.seeddesk]\npath = \"../..\"",
                "use seeddesk::notepad;\nfn main() {}",
                true,
            ),
            (
                "[package]\n[dependencies]\nledger-root = { package = \"seeddesk\", path = \"../..\" }",
                "use ledger_root::notepad;\nfn main() {}",
                true,
            ),
            (
                "[package]\n[dependencies]\nledger-root = { path = \"../..\" }",
                "use ledger_root::notepad;\nfn main() {}",
                true,
            ),
            (
                "[package]\n[dependencies]\nseeddesk.workspace = true",
                "use seeddesk::notepad;\nfn main() {}",
                true,
            ),
            (
                "[package]\n[dev-dependencies]\nseeddesk = { path = \"../..\" }",
                "use seeddesk::notepad;\nfn main() {}",
                false,
            ),
        ] {
            let mut files = daemon_package(manifest, main);
            for entry in &mut files {
                if entry.0 == "Cargo.toml" {
                    entry.1 = "[package]\n[workspace.dependencies]\nseeddesk = { path = \".\" }";
                }
            }
            let closure = standing_closure(&Tree::new(&files)).unwrap();
            assert_eq!(closure.contains("src/notepad.rs"), reached, "{manifest}");
        }
    }

    /// A library built from the root package and reached module by module
    /// brings the root modules its reached modules name, and none that only
    /// its other modules name.
    #[test]
    fn a_library_built_from_the_root_brings_the_root_modules_it_names() {
        let mut files = daemon_package(
            "[package]\n[dependencies]\nseeddesk = { path = \"../..\" }\nfixture-workflow = { path = \"../fixture-workflow\" }",
            "fn main() { fixture_workflow::fixture_ranges::range() }",
        );
        files.extend([
            (
                "crates/fixture-workflow/Cargo.toml",
                "[package]\nname = \"fixture-workflow\"\n[dependencies]\nseeddesk = { path = \"../..\" }",
            ),
            (
                "crates/fixture-workflow/src/lib.rs",
                "pub mod fixture_ranges;\npub mod fixture_spare;",
            ),
            (
                "crates/fixture-workflow/src/fixture_ranges.rs",
                "pub fn range() { seeddesk::notepad::edit() }",
            ),
            (
                "crates/fixture-workflow/src/fixture_spare.rs",
                "pub fn spare() { seeddesk::fixture_quarry::dig() }",
            ),
            ("src/fixture_quarry.rs", "pub fn dig() {}"),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        for path in [
            "crates/fixture-workflow/Cargo.toml",
            "crates/fixture-workflow/src/fixture_ranges.rs",
            "src/notepad.rs",
        ] {
            assert!(closure.contains(path), "{path} is built in");
        }
        for path in [
            "crates/fixture-workflow/src/fixture_spare.rs",
            "src/fixture_quarry.rs",
        ] {
            assert!(!closure.contains(path), "{path} is carried by a preview");
        }
    }

    #[test]
    fn source_refusals_are_typed_and_io_failures_remain_inspection_errors() {
        for body in [
            "#[path = \"/outside/pencil.rs\"]\nmod pencil;",
            "#[path = \"../apps/pencil.rs\"]\nmod pencil;",
            "#[path = unquoted]\nmod pencil;",
        ] {
            let tree = Tree::new(&Tree::with("src/hardware.rs", body));
            assert!(standing_closure(&tree)
                .unwrap_err()
                .is::<SourceWalkRefusal>());
        }
        for bytes in [vec![0xff], vec![b' '; MAX_SOURCE_BYTES + 1]] {
            let mut tree = Tree::new(&Tree::minimal());
            tree.contents.insert("src/hardware.rs".to_owned(), bytes);
            assert!(standing_closure(&tree)
                .unwrap_err()
                .is::<SourceWalkRefusal>());
        }
        let mut files = Tree::with(
            "build.rs",
            "fn main() { println!(\"cargo:rerun-if-changed=outside/pencil.txt\"); }",
        );
        files.push(("outside/pencil.txt", "input"));
        assert!(standing_closure(&Tree::new(&files))
            .unwrap_err()
            .is::<SourceWalkRefusal>());

        struct Unreadable(Tree);
        impl RevisionTree for Unreadable {
            fn entries(&self) -> &BTreeMap<String, String> {
                self.0.entries()
            }
            fn read(&self, _: &str) -> Result<Vec<u8>> {
                // The wording cannot turn an I/O error into a source refusal.
                bail!("module path outside the repository")
            }
        }
        assert!(!standing_closure(&Unreadable(Tree::new(&Tree::minimal())))
            .unwrap_err()
            .is::<SourceWalkRefusal>());
        let repository = tempfile::tempdir().unwrap();
        assert!(!standing_closure_changes_between(
            repository.path(),
            &"a".repeat(40),
            &"b".repeat(40)
        )
        .unwrap_err()
        .is::<SourceWalkRefusal>());
    }

    #[test]
    fn a_commit_pairs_answer_is_walked_once_and_the_oldest_pair_is_forgotten_first() {
        let answers = CommitPairAnswers::new();
        let walks = std::cell::Cell::new(0);
        let ask = |base: &str, head: &str| {
            answers
                .get_or_walk(base, head, || {
                    walks.set(walks.get() + 1);
                    Ok(vec![format!("{base}..{head}")])
                })
                .unwrap()
        };
        let oid = |number: usize| format!("{number:040x}");
        let first = ask(&oid(0), &oid(1));
        assert_eq!(first, [format!("{}..{}", oid(0), oid(1))]);
        assert_eq!(ask(&oid(0), &oid(1)), first);
        assert_eq!(walks.get(), 1);
        // The direction of a range is part of the question.
        assert_ne!(ask(&oid(1), &oid(0)), first);
        assert_eq!(walks.get(), 2);

        for number in 2..=COMMIT_PAIR_ANSWERS {
            ask(&oid(0), &oid(number));
        }
        assert_eq!(walks.get(), COMMIT_PAIR_ANSWERS + 1);
        assert_eq!(answers.0.lock().unwrap().len(), COMMIT_PAIR_ANSWERS);
        ask(&oid(0), &oid(COMMIT_PAIR_ANSWERS));
        assert_eq!(walks.get(), COMMIT_PAIR_ANSWERS + 1);
        ask(&oid(0), &oid(1));
        assert_eq!(walks.get(), COMMIT_PAIR_ANSWERS + 2, "forgotten, so walked");

        // A name can move, and a failed walk says nothing about the commits.
        ask("HEAD", &oid(1));
        ask("HEAD", &oid(1));
        assert_eq!(walks.get(), COMMIT_PAIR_ANSWERS + 4);
        assert!(answers
            .get_or_walk(&oid(900), &oid(901), || bail!("unreadable"))
            .is_err());
        assert_eq!(
            ask(&oid(900), &oid(901)),
            [format!("{}..{}", oid(900), oid(901))]
        );
    }

    /// The daemon asks about one range while submitting, integrating,
    /// validating, landing and repairing it; only the first reads Git.
    #[test]
    fn a_standing_range_is_answered_again_without_its_repository() {
        let repository = tempfile::tempdir().unwrap();
        let run = |arguments: &[&str]| source_checkout_git(repository.path(), arguments);
        run(&["init", "--quiet"]);
        let commit = |files: &[(&str, &str)]| {
            for (path, contents) in files {
                let path = repository.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                seeddesk_atomic_file::write(&path, contents).unwrap();
            }
            run(&["add", "--all"]);
            run(&[
                "-c",
                "user.name=Closure",
                "-c",
                "user.email=closure@example.invalid",
                "commit",
                "--quiet",
                "--message",
                "fixture",
            ]);
            run(&["rev-parse", "HEAD"])
        };
        let base = commit(&Tree::minimal());
        let head = commit(&[("src/hardware.rs", "pub fn run() { /* changed */ }")]);
        let changed = standing_closure_changes_between(repository.path(), &base, &head).unwrap();
        assert_eq!(changed, ["src/hardware.rs"]);

        let gone = repository.path().join("no-repository-here");
        assert_eq!(
            standing_closure_changes_between(&gone, &base, &head).unwrap(),
            changed
        );
        assert!(standing_closure_changes_between(&gone, &head, &base).is_err());
    }

    #[test]
    fn reached_rust_modules_need_no_source_directory_exception() {
        let files = |pencil: &'static str, unused: &'static str| {
            let mut files = Tree::with(
                "src/hardware.rs",
                "#[path = \"../fixed/pencil.rs\"]\nmod pencil;\npub fn run() {}",
            );
            files.extend([
                ("fixed/pencil.rs", pencil),
                ("fixed/unused_pencil.rs", unused),
            ]);
            Tree::new(&files)
        };
        let base = files("pub fn write() {}", "pub fn wait() {}");
        let reached = files("pub fn write() { /* changed */ }", "pub fn wait() {}");
        let unused = files("pub fn write() {}", "pub fn wait() { /* changed */ }");
        assert!(could_be_a_standing_input("fixed/pencil.rs"));
        assert_eq!(
            standing_closure_changes(&base, &reached).unwrap(),
            ["fixed/pencil.rs"]
        );
        assert_eq!(
            root_closure_changes(&base, &reached).unwrap(),
            ["fixed/pencil.rs"]
        );
        assert!(standing_closure_changes(&base, &unused).unwrap().is_empty());
        assert!(root_closure_changes(&base, &unused).unwrap().is_empty());
        for target in ["/fixed/pencil.rs", "../../fixed/pencil.rs"] {
            let source = format!("#[path = \"{target}\"]\nmod pencil;");
            assert!(submodule_edges(&source, &ModuleFile::ordinary("src/hardware.rs")).is_err());
        }
    }

    #[test]
    fn application_sources_keep_the_prefilter_without_reading_git() {
        let repository = tempfile::tempdir().unwrap();
        for path in [
            "apps/fixture-pencils/src/main.rs",
            "app-repositories/fixture-tools/apps/fixture-pencils/src/main.rs",
        ] {
            assert!(!could_be_a_standing_input(path));
            assert_eq!(
                root_code_changes_for_range(
                    repository.path(),
                    &"a".repeat(40),
                    &"b".repeat(40),
                    &[path.to_owned()],
                ),
                RootCodeChanges::Known { paths: Vec::new() }
            );
            let source = format!("#[path = \"../{path}\"]\nmod pencil;");
            assert!(submodule_edges(&source, &ModuleFile::ordinary("src/hardware.rs")).is_err());
        }
    }

    /// A reached workspace crate pulls in its manifest, crate root, and non-Rust inputs compiled by
    /// reached modules, excluding unreached files and gate-only Test Job mappings.
    /// An unused workspace crate remains previewable.
    #[test]
    fn a_reached_local_crate_joins_the_closure() {
        let crate_files = |mapping: &'static str| {
            let mut files = Tree::with(
                "src/hardware.rs",
                "pub fn run() { fixture_controls::press() }",
            );
            files.extend([
                ("crates/fixture-controls/Cargo.toml", "[package]"),
                (
                    "crates/fixture-controls/src/lib.rs",
                    "pub fn press() {}\nconst MARK: &[u8] = include_bytes!(\"../assets/mark.bin\");",
                ),
                ("crates/fixture-controls/assets/mark.bin", "pixels"),
                ("crates/fixture-controls/assets/unused.bin", "pixels"),
                ("crates/fixture-controls/tjm.json", mapping),
                ("crates/fixture-controls/src/tjm.json", mapping),
                ("crates/unused-controls/Cargo.toml", "[package]"),
                ("crates/unused-controls/src/lib.rs", "pub fn wait() {}"),
            ]);
            files
        };
        let base = Tree::new(&crate_files("{}"));
        let closure = standing_closure(&base).unwrap();
        assert!(closure.contains("crates/fixture-controls/Cargo.toml"));
        assert!(closure.contains("crates/fixture-controls/src/lib.rs"));
        assert!(closure.contains("crates/fixture-controls/assets/mark.bin"));
        assert!(!closure.contains("crates/fixture-controls/assets/unused.bin"));
        assert!(!closure.contains("crates/fixture-controls/tjm.json"));
        assert!(!closure.contains("crates/fixture-controls/src/tjm.json"));
        assert!(!closure.contains("crates/unused-controls/src/lib.rs"));

        // A new app naming its jobs beside a crate the broker links is no
        // change to the broker.
        let named = Tree::new(&crate_files(
            "{\"lib.rs\": {\"jobs\": [\"tests-app-notepad\"]}}",
        ));
        assert!(standing_closure_changes(&base, &named).unwrap().is_empty());
    }

    fn shelf(root_source: &'static str) -> Vec<(&'static str, &'static str)> {
        let mut files = Tree::with("src/hardware.rs", root_source);
        files.extend([
            (
                "crates/fixture-shelf/Cargo.toml",
                "[package]\nname = \"fixture-shelf\"",
            ),
            (
                "crates/fixture-shelf/src/lib.rs",
                "pub mod pencil;\npub mod eraser;\npub mod ruler;\npub mod scale;\nmod drawer;\n#[cfg(test)]\nmod checks;\npub use drawer::sharpen;",
            ),
            (
                "crates/fixture-shelf/src/pencil.rs",
                "mod lead;\npub use lead::Lead;",
            ),
            ("crates/fixture-shelf/src/pencil/lead.rs", "pub struct Lead;"),
            ("crates/fixture-shelf/src/eraser.rs", "pub fn rub() {}"),
            (
                "crates/fixture-shelf/src/ruler/mod.rs",
                "pub fn measure() { crate::scale::read() }",
            ),
            ("crates/fixture-shelf/src/scale.rs", "pub fn read() {}"),
            ("crates/fixture-shelf/src/drawer.rs", "pub fn sharpen() {}"),
            ("crates/fixture-shelf/src/checks.rs", "fn check() {}"),
            (
                "crates/fixture-shelf/tests/shelf.rs",
                "fn integration() { fixture_shelf::eraser::rub() }",
            ),
            ("crates/fixture-shelf/README.md", "A shelf."),
            // A root module of the same name as one of the library's, which
            // the library's own `crate::` paths never name.
            ("src/scale.rs", "pub fn read() {}"),
        ]);
        files
    }

    #[test]
    fn python_package_sources_and_recipe_helpers_are_standing_root_inputs() {
        let mut files = Tree::minimal();
        files.extend([
            ("scripts/host_privileged_service.py", "from fixture_package import helper\nSOURCES = PythonPackageSources(\"host/fixture-service\")"),
            ("scripts/fixture_package.py", "import fixture_second as second, fixture_tree.child"),
            ("scripts/fixture_second.py", "def helper(): pass"),
            ("scripts/fixture_tree/__init__.py", "from . import child"),
            ("scripts/fixture_tree/child.py", "def helper(): pass"),
            ("host/fixture-service/entry.py", "import fixture_module"),
            ("host/fixture-service/nested/new_module.py", "def fixed(): pass"),
            ("host/fixture-unused/entry.py", "def unused(): pass"),
            ("scripts/fixture_gate.py", "def gate(): pass"),
            ("host/fixture-service/tjm.json", "{}"),
        ]);
        let base = Tree::new(&files);
        for path in [
            "scripts/host_privileged_service.py",
            "scripts/fixture_package.py",
            "scripts/fixture_second.py",
            "scripts/fixture_tree/__init__.py",
            "scripts/fixture_tree/child.py",
            "host/fixture-service/entry.py",
            "host/fixture-service/nested/new_module.py",
        ] {
            assert!(standing_closure(&base).unwrap().contains(path));
            assert!(root_closure(&base).unwrap().contains(path));
            assert!(could_be_a_standing_input(path));
            let candidate = changed(&files, path);
            assert_eq!(standing_closure_changes(&base, &candidate).unwrap(), [path]);
            assert_eq!(root_closure_changes(&base, &candidate).unwrap(), [path]);
        }
        for path in [
            "host/fixture-unused/entry.py",
            "scripts/fixture_gate.py",
            "host/fixture-service/tjm.json",
        ] {
            assert!(!standing_closure(&base).unwrap().contains(path));
            assert!(standing_closure_changes(&base, &changed(&files, path))
                .unwrap()
                .is_empty());
        }
        let mut next = files.clone();
        next.iter_mut()
            .find(|(p, _)| *p == "scripts/host_privileged_service.py")
            .unwrap()
            .1 = "SOURCES = PythonPackageSources(\"host/fixture-unused/entry.py\")";
        next.iter_mut()
            .find(|(p, _)| *p == "host/fixture-service/entry.py")
            .unwrap()
            .1 = "def removed_edge(): pass";
        assert!(standing_closure_changes(&base, &Tree::new(&next))
            .unwrap()
            .contains(&"host/fixture-service/entry.py".to_owned()));
        for declaration in [
            "SOURCES = PythonPackageSources(path)",
            "SOURCES = PythonPackageSources(\"../escape\")",
            "SOURCES = PythonPackageSources(\"\")",
            "SOURCES = PythonPackageSources(",
            "return PythonPackageSources(path).read(root)",
            "source_factory = PythonPackageSources",
            "from host_python_package import PythonPackageSources as Inputs",
            "from host_python_package import *",
            "return module.PythonPackageSources(\"host/fixture-service\", extra)",
        ] {
            assert!(python_package_declaration(declaration).is_err());
        }
        for recipe in [
            "source = root / \"host/fixture-service\"",
            "return (root / \"host/fixture-service/entry.py\").read_text()",
            "return PythonPackageSources(\"host/fixture-service\").read(root)",
            "return module.PythonPackageSources(\"host/fixture-service\").read(root)",
            "return (root / \"host\" / \"fixture-service\" / \"entry.py\").read_text()",
        ] {
            let mut historical = files.clone();
            historical
                .iter_mut()
                .find(|(p, _)| *p == "scripts/host_privileged_service.py")
                .unwrap()
                .1 = recipe;
            let tree = Tree::new(&historical);
            assert!(standing_closure(&tree)
                .unwrap()
                .contains("host/fixture-service/entry.py"));
            assert!(root_closure(&tree)
                .unwrap()
                .contains("host/fixture-service/entry.py"));
        }
        for recipe in [
            "source = root / path",
            "source = root / \"../escape\"",
            "source = root / \"host\" / \"fixture.py\"",
            "return Path(root, path).read_text()",
            "return Path(root, \"host/fixture-service\").read_text()",
            "return root.joinpath(\"host/fixture-service\").read_text()",
        ] {
            let mut malformed = files.clone();
            malformed
                .iter_mut()
                .find(|(p, _)| *p == "scripts/host_privileged_service.py")
                .unwrap()
                .1 = recipe;
            assert!(standing_closure(&Tree::new(&malformed))
                .unwrap_err()
                .is::<SourceWalkRefusal>());
        }
    }

    #[test]
    fn declared_host_payloads_leave_assembly_tooling_out_of_the_root_closure() {
        let mut files = Tree::minimal();
        files.extend([
            ("scripts/host_dependency_packages.py", "import fixture_assembler\nimport fixture_gate"),
            ("scripts/fixture_gate.py", "def check(): pass"),
            ("scripts/fixture_assembler.py", "return HostPackageSources(\"host/fixture-manifest.json\").read(root)"),
            ("host/fixture-manifest.json", r#"{"version":1,"files":[{"source":"host/fixture-root.py","path":"usr/lib/fixture.py","root":true},{"source":"host/fixture.service","path":"usr/lib/systemd/system/fixture.service","root":true},{"source":"host/fixture-postinst","path":"postinst","root":true},{"source":"host/fixture-account.py","path":"usr/lib/account.py","root":false}]}"#),
            ("host/fixture-root.py", "import fixture_support"),
            ("host/fixture_support.py", "def fixed(): pass"),
            ("host/fixture.service", "[Service]\nExecStart=/usr/lib/fixture.py"),
            ("host/fixture-postinst", "#!/bin/sh\nexit 0"),
            ("host/fixture-account.py", "def account(): pass"),
        ]);
        let tree = Tree::new(&files);
        let standing = standing_closure(&tree).unwrap();
        let root = root_closure(&tree).unwrap();
        for path in [
            "host/fixture-manifest.json",
            "host/fixture-root.py",
            "host/fixture_support.py",
            "host/fixture.service",
            "host/fixture-postinst",
        ] {
            assert!(standing.contains(path));
            assert!(root.contains(path));
            assert_eq!(
                root_closure_changes(&tree, &changed(&files, path)).unwrap(),
                [path]
            );
        }
        assert!(standing.contains("host/fixture-account.py"));
        assert!(!root.contains("host/fixture-account.py"));
        for path in [
            "scripts/host_dependency_packages.py",
            "scripts/fixture_assembler.py",
            "scripts/fixture_gate.py",
        ] {
            assert!(!standing.contains(path), "{path} is assembly tooling");
            assert!(standing_closure_changes(&tree, &changed(&files, path))
                .unwrap()
                .is_empty());
        }
        for source in [
            "return HostPackageSources(computed).read(root)",
            "return Path(root, computed).read_text()",
            "return root.joinpath(computed).read_text()",
        ] {
            let mut malformed = files.clone();
            malformed
                .iter_mut()
                .find(|(p, _)| *p == "scripts/fixture_assembler.py")
                .unwrap()
                .1 = source;
            assert!(standing_closure(&Tree::new(&malformed))
                .unwrap_err()
                .is::<SourceWalkRefusal>());
        }
    }

    #[test]
    fn host_manifests_admit_mode_0700_only_with_a_desktop_account_grant() {
        let manifest = |entry: &str| {
            let text = format!(
                r#"{{"version":1,"files":[{{"source":"host/fixture-wrapper","path":"usr/lib/fixture-wrapper",{entry}}}]}}"#
            );
            let mut files: Vec<(&str, &str)> = Tree::minimal();
            files.extend([
                (
                    "scripts/host_dependency_packages.py",
                    "import fixture_assembler",
                ),
                (
                    "scripts/fixture_assembler.py",
                    "return HostPackageSources(\"host/fixture-manifest.json\").read(root)",
                ),
                ("host/fixture-wrapper", "#!/bin/sh\nexec \"$@\""),
                ("host/fixture-manifest.json", text.as_str()),
            ]);
            standing_closure(&Tree::new(&files))
        };
        for accepted in [
            r#""root":true,"mode":448,"desktop_account_access":"r-x""#,
            r#""root":true,"mode":448,"desktop_account_access":"r--""#,
            r#""root":true,"mode":493"#,
        ] {
            assert!(
                manifest(accepted).unwrap().contains("host/fixture-wrapper"),
                "{accepted}"
            );
        }
        for refused in [
            r#""root":true,"mode":448"#,
            r#""root":true,"mode":493,"desktop_account_access":"r-x""#,
            r#""root":true,"desktop_account_access":"r-x""#,
            r#""root":true,"mode":448,"desktop_account_access":"rwx""#,
            r#""root":false,"mode":448,"desktop_account_access":"r-x""#,
        ] {
            assert!(
                manifest(refused).unwrap_err().is::<SourceWalkRefusal>(),
                "{refused}"
            );
        }
    }

    #[test]
    fn legacy_recipe_bodies_do_not_confuse_a_kernel_census_with_checkout_sources() {
        let mut files = Tree::minimal();
        files.extend([
            ("scripts/host_privileged_service.py", "def files(root, account):\n    return (root / \"host\" / \"fixture-entry.py\").read_text()\ndef census(root):\n    for name in names:\n        read(root / name)"),
            ("host/fixture-entry.py", "def fixed(): pass"),
        ]);
        assert!(root_closure(&Tree::new(&files))
            .unwrap()
            .contains("host/fixture-entry.py"));
        let mut census = files.clone();
        census.push(("scripts/host_dependency_packages.py", "def build(claim, output):\n    pass\ndef verify_host_files(wanted, root=Path('/')):\n    target = root / relative\n"));
        assert!(root_closure(&Tree::new(&census)).is_ok());
        assert_eq!(python_declarations("# PythonPackageSources(computed)\ntext = 'PythonPackageSources(computed)'\n\"\"\"\nSOURCES = HostPackageSources(computed)\n\"\"\"").unwrap(), []);
        let mut imported = files.clone();
        imported
            .iter_mut()
            .find(|(p, _)| *p == "scripts/host_privileged_service.py")
            .unwrap()
            .1 = "import fixture_assembler";
        imported.push((
            "scripts/fixture_assembler.py",
            "return (root / \"host/fixture-entry.py\").read_text()\ndef boot(root, name):\n    device = root / \"sys/block\" / name",
        ));
        assert!(root_closure(&Tree::new(&imported))
            .unwrap()
            .contains("host/fixture-entry.py"));
    }

    fn changed(files: &[(&str, &str)], path: &str) -> Tree {
        let bodies = files
            .iter()
            .map(|(p, body)| {
                let body = if *p == path {
                    if path.ends_with(".json") {
                        format!("{body}\n ")
                    } else {
                        format!("{body}\n// changed input")
                    }
                } else {
                    (*body).to_owned()
                };
                (*p, body)
            })
            .collect::<Vec<_>>();
        Tree::new(
            &bodies
                .iter()
                .map(|(p, body)| (*p, body.as_str()))
                .collect::<Vec<_>>(),
        )
    }

    /// Unreached modules of a reached library stay previewable like root library modules: the walk
    /// follows paths, grouped imports, root re-exports, and internal `crate::` paths.
    /// Every external child of a reached module joins the closure.
    #[test]
    fn a_reached_crate_contributes_only_the_modules_reached_code_names() {
        let files = shelf(
            "use fixture_shelf::{pencil::Lead, ruler};\npub fn run() { fixture_shelf::sharpen(); ruler::measure() }",
        );
        let base = Tree::new(&files);
        for closure in [
            standing_closure(&base).unwrap(),
            root_closure(&base).unwrap(),
        ] {
            for reached in [
                "crates/fixture-shelf/Cargo.toml",
                "crates/fixture-shelf/src/lib.rs",
                "crates/fixture-shelf/src/pencil.rs",
                "crates/fixture-shelf/src/pencil/lead.rs",
                "crates/fixture-shelf/src/ruler/mod.rs",
                "crates/fixture-shelf/src/scale.rs",
                "crates/fixture-shelf/src/drawer.rs",
            ] {
                assert!(closure.contains(reached), "{reached} is linked");
                assert!(could_be_a_standing_input(reached));
            }
            for carried in [
                "crates/fixture-shelf/src/eraser.rs",
                "crates/fixture-shelf/src/checks.rs",
                "crates/fixture-shelf/tests/shelf.rs",
                "crates/fixture-shelf/README.md",
                "src/scale.rs",
            ] {
                assert!(
                    !closure.contains(carried),
                    "{carried} is carried by a preview"
                );
            }
        }
        for (path, standing) in [
            ("crates/fixture-shelf/src/eraser.rs", false),
            ("crates/fixture-shelf/src/checks.rs", false),
            ("crates/fixture-shelf/tests/shelf.rs", false),
            ("crates/fixture-shelf/src/pencil/lead.rs", true),
            ("crates/fixture-shelf/src/scale.rs", true),
            ("crates/fixture-shelf/Cargo.toml", true),
        ] {
            let after = changed(&files, path);
            let expected = if standing {
                vec![path.to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(standing_closure_changes(&base, &after).unwrap(), expected);
            assert_eq!(root_closure_changes(&base, &after).unwrap(), expected);
        }

        // Named by the manifest alone, the library brings its crate root and
        // what that root names, and no module the source never uses.
        let mut by_manifest = shelf("pub fn run() {}");
        for entry in &mut by_manifest {
            if entry.0 == "Cargo.toml" {
                entry.1 = "[package]\n[dependencies]\nfixture-shelf = { path = \"crates/fixture-shelf\" }";
            }
        }
        let closure = standing_closure(&Tree::new(&by_manifest)).unwrap();
        assert!(closure.contains("crates/fixture-shelf/src/lib.rs"));
        assert!(closure.contains("crates/fixture-shelf/src/drawer.rs"));
        assert!(!closure.contains("crates/fixture-shelf/src/pencil.rs"));
        assert!(!closure.contains("crates/fixture-shelf/src/eraser.rs"));

        // A module the broker starts using joins in the same commit, and
        // one it stops using is still compared by the union of both trees.
        let using = shelf("pub fn run() { fixture_shelf::eraser::rub() }");
        let rewritten = changed(&using, "crates/fixture-shelf/src/eraser.rs");
        for changes in [
            standing_closure_changes(&base, &rewritten).unwrap(),
            standing_closure_changes(&rewritten, &base).unwrap(),
        ] {
            assert_eq!(
                changes,
                ["crates/fixture-shelf/src/eraser.rs", "src/hardware.rs"]
            );
        }
    }

    /// Unfollowable cases fall back to whole-crate inclusion: alias/glob imports, manifest-renamed
    /// or multi-line dependencies, `[patch]` targets reachable by registry crates, libraryless
    /// packages, and build scripts without rerun declarations.
    #[test]
    fn what_the_walk_cannot_follow_by_name_takes_the_whole_crate() {
        let whole = |files: Vec<(&'static str, &'static str)>, case: &str| {
            let closure = standing_closure(&Tree::new(&files)).unwrap();
            for path in [
                "crates/fixture-shelf/src/eraser.rs",
                "crates/fixture-shelf/src/checks.rs",
                "crates/fixture-shelf/tests/shelf.rs",
                "crates/fixture-shelf/README.md",
            ] {
                assert!(closure.contains(path), "{path} under {case}");
            }
        };
        for source in [
            "use fixture_shelf as shelf;\npub fn run() { shelf::eraser::rub() }",
            "extern crate fixture_shelf as shelf;",
            "use fixture_shelf::*;",
            "use fixture_shelf::{self as shelf, pencil};",
            "use fixture_shelf::{pencil, *};",
            "use fixture_shelf::{pencil",
            "pub fn run() { fixture_shelf::<u8> }",
        ] {
            whole(shelf(source), source);
        }
        for manifest in [
            "[package]\n[dependencies]\nshelf = { package = \"fixture-shelf\", path = \"crates/fixture-shelf\" }",
            "[package]\n[dependencies]\nshelf = { path = \"crates/fixture-shelf\" }",
            "[package]\n[dependencies.shelf]\npath = \"crates/fixture-shelf\"",
            "[package]\n[dependencies]\nfixture-shelf = {\n path = \"crates/fixture-shelf\"\n}",
            "[package]\n[patch.crates-io]\nfixture-shelf = { path = \"crates/fixture-shelf\" }",
        ] {
            let mut files = shelf("pub fn run() {}");
            for entry in &mut files {
                if entry.0 == "Cargo.toml" {
                    entry.1 = manifest;
                }
            }
            whole(files, manifest);
        }
        for (path, body) in [
            // No library: nothing links it module by module.
            ("crates/fixture-shelf/src/lib.rs", ""),
            // Cargo runs a build script that declares nothing again for any
            // file of its package, so the script may read them all.
            ("crates/fixture-shelf/build.rs", "fn main() {}"),
            (
                "crates/fixture-shelf/build.rs",
                "fn main() { println!(\"cargo:rerun-if-changed={}\", path()); }",
            ),
        ] {
            let mut files = shelf("pub fn run() { fixture_shelf::pencil::draw() }");
            if body.is_empty() {
                files.retain(|(p, _)| *p != path);
            } else {
                files.push((path, body));
            }
            whole(files, path);
        }
    }

    /// A build script runs whenever its package is built, so it, what it
    /// declares it reads — from its package's directory, where Cargo runs it
    /// — and the modules it loads join with the library.
    #[test]
    fn a_reached_crate_brings_its_build_script_and_what_it_reads() {
        let mut files = shelf("pub fn run() { fixture_shelf::pencil::draw() }");
        files.extend([
            (
                "crates/fixture-shelf/build.rs",
                "#[path = \"build/table.rs\"]\nmod table;\nfn main() {\n    println!(\"cargo:rerun-if-changed=data/grades.txt\");\n    println!(\"cargo::rerun-if-changed=../fixture-shared/sizes.txt\");\n}",
            ),
            ("crates/fixture-shelf/build/table.rs", "pub fn rows() {}"),
            ("crates/fixture-shelf/data/grades.txt", "HB"),
            ("crates/fixture-shelf/data/unread.txt", "2B"),
            ("crates/fixture-shared/sizes.txt", "A4"),
        ]);
        let base = Tree::new(&files);
        let closure = standing_closure(&base).unwrap();
        for path in [
            "crates/fixture-shelf/build.rs",
            "crates/fixture-shelf/build/table.rs",
            "crates/fixture-shelf/data/grades.txt",
            "crates/fixture-shared/sizes.txt",
        ] {
            assert!(closure.contains(path), "{path} is a build input");
        }
        assert!(!closure.contains("crates/fixture-shelf/data/unread.txt"));
        assert!(!closure.contains("crates/fixture-shelf/src/eraser.rs"));
        assert_eq!(
            standing_closure_changes(
                &base,
                &changed(&files, "crates/fixture-shelf/data/grades.txt")
            )
            .unwrap(),
            ["crates/fixture-shelf/data/grades.txt"]
        );
    }

    /// A build script that lists a directory computes the paths it hands Cargo. Naming the
    /// directory keeps its crate read module by module, with every file below it an input.
    #[test]
    fn a_directory_a_build_script_lists_joins_whole_and_its_crate_stays_read_by_module() {
        const SCRIPT: &str = "crates/fixture-shelf/build.rs";
        let mut files = shelf("pub fn run() { fixture_shelf::pencil::draw() }");
        files.extend([
            (
                SCRIPT,
                "// seeddesk-build-inputs-dir: grades\nfn main() { for path in list() { println!(\"cargo:rerun-if-changed={path}\"); } }",
            ),
            ("crates/fixture-shelf/grades/hard.txt", "HB"),
            ("crates/fixture-shelf/grades/soft/grade.txt", "2B"),
            ("crates/fixture-shelf/grades/tjm.json", "{}"),
            ("crates/fixture-shelf/grades-unread.txt", "4H"),
        ]);
        let base = Tree::new(&files);
        let closure = standing_closure(&base).unwrap();
        for path in [
            SCRIPT,
            "crates/fixture-shelf/grades/hard.txt",
            "crates/fixture-shelf/grades/soft/grade.txt",
        ] {
            assert!(closure.contains(path), "{path} is a build input");
        }
        for path in [
            "crates/fixture-shelf/grades/tjm.json",
            "crates/fixture-shelf/grades-unread.txt",
            "crates/fixture-shelf/src/eraser.rs",
        ] {
            assert!(!closure.contains(path), "{path} is no build input");
        }
        const ADDED: &str = "crates/fixture-shelf/grades/extra.txt";
        let mut added = files.clone();
        added.push((ADDED, "6B"));
        assert_eq!(
            standing_closure_changes(&base, &Tree::new(&added)).unwrap(),
            [ADDED]
        );

        for declared in ["missing", "", ".", "/grades", "../../..", "grades soft"] {
            let source = format!("// seeddesk-build-inputs-dir: {declared}\nfn main() {{}}");
            assert!(
                documented_build_script_inputs(&base, &source, "crates/fixture-shelf/").is_err(),
                "{declared:?} names no directory of inputs"
            );
        }
    }

    /// Crate-root exported macros (invoked by crate name) and `#[macro_use]` module macros (invoked
    /// bare) join whenever their crate does since calls do not name the defining module.
    /// Protocol descriptions and embedded files are resolved from reached library modules and the
    /// library's own directory.
    #[test]
    fn a_reached_crate_brings_what_it_compiles_in_without_being_named() {
        let mut files = shelf("pub fn run() { fixture_shelf::pencil::draw() }");
        for entry in &mut files {
            match entry.0 {
                "crates/fixture-shelf/src/lib.rs" => {
                    entry.1 = "pub mod pencil;\npub mod eraser;\npub mod ruler;\npub mod scale;\n#[macro_use]\nmod drawer;";
                }
                "crates/fixture-shelf/src/eraser.rs" => entry.1 = "mod rubber;",
                "crates/fixture-shelf/src/pencil.rs" => {
                    entry.1 = "wayland_scanner::generate_client_code!(\"protocols/fixture-shelf-v1.xml\");\nconst MARK: &[u8] = include_bytes!(\"../assets/mark.bin\");";
                }
                _ => {}
            }
        }
        files.extend([
            (
                "crates/fixture-shelf/src/eraser/rubber.rs",
                "#[macro_export]\nmacro_rules! rub { () => {} }",
            ),
            (
                "crates/fixture-shelf/protocols/fixture-shelf-v1.xml",
                "<protocol/>",
            ),
            (
                "crates/fixture-shelf/protocols/fixture-unused-v1.xml",
                "<protocol/>",
            ),
            ("crates/fixture-shelf/assets/mark.bin", "pixels"),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        for path in [
            "crates/fixture-shelf/src/eraser.rs",
            "crates/fixture-shelf/src/eraser/rubber.rs",
            "crates/fixture-shelf/src/drawer.rs",
            "crates/fixture-shelf/protocols/fixture-shelf-v1.xml",
            "crates/fixture-shelf/assets/mark.bin",
        ] {
            assert!(closure.contains(path), "{path} is compiled in");
        }
        for path in [
            "crates/fixture-shelf/src/ruler/mod.rs",
            "crates/fixture-shelf/protocols/fixture-unused-v1.xml",
        ] {
            assert!(!closure.contains(path), "{path} is carried by a preview");
        }
    }

    #[test]
    fn crate_references_name_modules_or_ask_for_the_whole_crate() {
        let modules = |names: &[&str]| {
            Some(CrateRequest::Modules(
                names.iter().map(|name| (*name).to_owned()).collect(),
            ))
        };
        for (source, expected) in [
            ("fn f() {}", None),
            ("fixture_shelfish::pencil::draw()", None),
            ("use fixture_shelf;", modules(&[])),
            ("fixture_shelf::Lead", modules(&["Lead"])),
            ("fixture_shelf :: pencil::draw()", modules(&["pencil"])),
            (
                "use fixture_shelf::{\n    pencil::{self, Lead},\n    r#ruler,\n    self,\n};",
                modules(&["pencil", "ruler"]),
            ),
            ("use fixture_shelf as shelf;", Some(CrateRequest::Whole)),
            (
                "use fixture_shelf::{self as shelf};",
                Some(CrateRequest::Whole),
            ),
            ("use fixture_shelf::*;", Some(CrateRequest::Whole)),
            (
                "use fixture_shelf::{// a note\n pencil};",
                Some(CrateRequest::Whole),
            ),
            ("fixture_shelf::", Some(CrateRequest::Whole)),
        ] {
            assert_eq!(
                crate_reference(source, "fixture_shelf"),
                expected,
                "{source}"
            );
        }
    }

    /// A module declared under a `cfg` that holds only for tests is compiled
    /// into test executables alone, and so is everything it declares. Every
    /// other condition, and a declaration after it, stays in the closure.
    #[test]
    fn a_module_declared_for_tests_alone_is_outside_the_closure() {
        // Keep fixture lines quoted inside `concat!`; bare `#[...]` lines would be parsed as
        // attributes on this file.
        let mut files = Tree::with(
            "src/hardware.rs",
            concat!(
                "#[cfg(test)]\n",
                "#[path = \"hardware/pencil_checks.rs\"]\n",
                "mod checks;\n",
                "#[cfg(all(test, feature = \"fixture\"))]\n",
                "// A comment between an attribute and its module.\n",
                "mod drills;\n",
                "#[cfg(test)] mod sketches;\n",
                "#[cfg(any(test, feature = \"fixture\"))]\n",
                "mod rulers;\n",
                "#[cfg(not(test))]\n",
                "mod erasers;\n",
                "#[cfg(test)]\n",
                "mod inline {}\n",
                "mod pencil;\n",
                "pub fn run() {}",
            ),
        );
        files.extend([
            ("src/hardware/pencil_checks.rs", "mod nested;"),
            ("src/hardware/nested.rs", ""),
            ("src/hardware/drills.rs", ""),
            ("src/hardware/sketches.rs", ""),
            ("src/hardware/rulers.rs", ""),
            ("src/hardware/erasers.rs", ""),
            ("src/hardware/pencil.rs", ""),
        ]);
        let base = Tree::new(&files);
        let closure = standing_closure(&base).unwrap();
        for compiled in [
            "src/hardware/rulers.rs",
            "src/hardware/erasers.rs",
            "src/hardware/pencil.rs",
        ] {
            assert!(closure.contains(compiled), "{compiled} left the closure");
        }
        let tests_alone = test_module_tree(&base, &closure);
        for test_only in [
            "src/hardware/pencil_checks.rs",
            "src/hardware/nested.rs",
            "src/hardware/drills.rs",
            "src/hardware/sketches.rs",
        ] {
            assert!(
                !closure.contains(test_only),
                "{test_only} joined the closure"
            );
            assert!(
                tests_alone.contains(test_only),
                "{test_only} is no test module"
            );
        }

        for entry in &mut files {
            if entry.0 == "src/hardware/sketches.rs" {
                entry.1 = "#[test]\nfn draws() {}";
            }
        }
        assert!(standing_closure_changes(&base, &Tree::new(&files))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn only_a_predicate_every_build_of_which_is_a_test_requires_test() {
        for predicate in [
            "test",
            " test ",
            "all(test)",
            "all(test, feature = \"fixture\")",
            "all(unix, all(test, debug_assertions))",
            "all(feature = \"a,b\", test,)",
            "any(test, all(test, unix))",
        ] {
            assert!(
                requires_test(predicate),
                "{predicate} holds for tests alone"
            );
        }
        for predicate in [
            "tests",
            "not(test)",
            "feature = \"test\"",
            "any(test, feature = \"fixture\")",
            "all()",
            "any()",
            "all(test",
            "all_of(test)",
            "all(unix, any(test, windows))",
        ] {
            assert!(
                !requires_test(predicate),
                "{predicate} can hold for a binary"
            );
        }
        assert!(cfg_requires_test("#[cfg(test)]"));
        assert!(cfg_requires_test("#[ cfg (all(test, unix)) ]"));
        assert!(!cfg_requires_test("#[cfg_attr(test, allow(dead_code))]"));
        assert!(!cfg_requires_test("#[cfg(test"));
    }

    /// An attribute sharing its module's line applies to it exactly as one on
    /// a line of its own does, string literals with brackets included.
    #[test]
    fn attributes_on_the_declaring_line_apply_to_it() {
        let mut files = Tree::with(
            "src/hardware.rs",
            concat!(
                "#[path = \"hardware/pencil_checks.rs\"] mod checks;\n",
                "#[doc = \"a ] bracket\"] #[cfg(unix)] mod rulers;\n",
                "#[cfg(test)] #[path = \"hardware/sketches.rs\"] mod drawings;\n",
                "pub fn run() {}",
            ),
        );
        files.extend([
            ("src/hardware/pencil_checks.rs", ""),
            ("src/hardware/rulers.rs", ""),
            ("src/hardware/sketches.rs", ""),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("src/hardware/pencil_checks.rs"));
        assert!(closure.contains("src/hardware/rulers.rs"));
        assert!(!closure.contains("src/hardware/sketches.rs"));
        assert_eq!(attribute_end("#[doc = \"]\"] mod x;"), Some(12));
        assert_eq!(attribute_end("#[cfg(all(test,"), None);
    }

    /// A crate listed solely under `[dev-dependencies]` stays out of the closure even when broker
    /// test code names it, whereas appearing under any non-dev dependency table in any manifest
    /// pulls it in.
    #[test]
    fn a_crate_only_tests_depend_on_stays_outside_the_closure() {
        let tree = |seal: &'static str, root: &'static str, other: &'static str| {
            let mut files = Tree::with(
                "src/hardware.rs",
                "pub fn run() {}\n#[cfg(test)]\nmod tests { fn seal() { fixture_seal::seal!() } }",
            );
            for entry in &mut files {
                if entry.0 == "Cargo.toml" {
                    entry.1 = root;
                }
            }
            files.extend([
                ("crates/fixture-seal/Cargo.toml", seal),
                ("crates/fixture-seal/src/lib.rs", "pub fn seal() {}"),
                ("crates/fixture-other/Cargo.toml", other),
                ("crates/fixture-other/src/lib.rs", "pub fn other() {}"),
            ]);
            standing_closure(&Tree::new(&files)).unwrap()
        };
        let seal = "[package]\nname = \"fixture-seal\"";
        // The same crate, whose package is not named after its directory.
        let renamed = "[package]\nname = \"fixture-sealed\"";
        let other = "[package]\nname = \"fixture-other\"";
        for (seal, root) in [
            (
                seal,
                "[package]\n[dev-dependencies]\nfixture-seal = { path = \"crates/fixture-seal\" }",
            ),
            (
                seal,
                "[package]\n[dev-dependencies.fixture-seal]\npath = \"crates/fixture-seal\"",
            ),
            (
                seal,
                "[package]\n[target.'cfg(unix)'.dev-dependencies]\nseal = { package = \"fixture-seal\", path = \"x\" }",
            ),
            (
                renamed,
                "[package]\n[dev-dependencies]\nfixture-sealed = { path = \"crates/fixture-seal\" }",
            ),
            (
                renamed,
                "[package]\n[dev-dependencies]\nseal = { path = \"./crates/fixture-seal/\" }",
            ),
        ] {
            let closure = tree(seal, root, other);
            assert!(
                !closure.contains("crates/fixture-seal/src/lib.rs"),
                "a test-only crate joined the closure under {root:?}"
            );
            assert!(closure.contains("src/hardware.rs"));
        }
        for (seal, root, other) in [
            (
                seal,
                "[package]\n[dependencies]\nfixture-seal = { path = \"crates/fixture-seal\" }",
                other,
            ),
            (
                seal,
                "[package]\n[build-dependencies]\n\"fixture-seal\" = { path = \"crates/fixture-seal\" }",
                other,
            ),
            (
                seal,
                "[package]\n[dev-dependencies]\nfixture-seal.path = \"crates/fixture-seal\"",
                "[package]\nname = \"fixture-other\"\n[dependencies]\nfixture-seal = { path = \"../fixture-seal\" }",
            ),
            (
                seal,
                "[package]\n[dev-dependencies]\nfixture-seal = { path = \"crates/fixture-seal\" }\n[workspace.dependencies]\nfixture-seal = { path = \"crates/fixture-seal\" }",
                other,
            ),
            (seal, "[package]", other),
            // A package not named after its directory is still the crate
            // whether a manifest names it by package name or by path alone.
            (
                renamed,
                "[package]\n[dev-dependencies]\nfixture-seal = { package = \"fixture-sealed\", path = \"crates/fixture-seal\" }",
                "[package]\nname = \"fixture-other\"\n[dependencies]\nfixture-sealed = { path = \"../fixture-seal\" }",
            ),
            (
                renamed,
                "[package]\n[dev-dependencies]\nfixture-seal = { package = \"fixture-sealed\", path = \"crates/fixture-seal\" }",
                "[package]\nname = \"fixture-other\"\n[dependencies]\nsealing = { path = \"../fixture-seal\" }",
            ),
            (
                renamed,
                "[package]\n[dev-dependencies]\nfixture-sealed = { path = \"crates/fixture-seal\" }\n[dependencies.sealing]\npath = \"./crates/fixture-seal/\"",
                other,
            ),
        ] {
            let closure = tree(seal, root, other);
            assert!(
                closure.contains("crates/fixture-seal/src/lib.rs"),
                "a crate a build can reach left the closure under {root:?} and {other:?}"
            );
        }
    }

    #[test]
    fn embedded_inputs_are_kept_or_refuse_the_prefilter() {
        let mut files = Tree::with(
            "src/hardware.rs",
            "const TEXT: &str = include_str!(\"../LICENSE\");\nconst BYTES: &[u8] = include_bytes!(\"../third-party/fixture.txt\");\ninclude!(\"fixture_embedded.rs\");",
        );
        files.extend([
            ("LICENSE", "fixture license"),
            ("third-party/fixture.txt", "fixture notice"),
            (
                "src/fixture_embedded.rs",
                "const DOC: &str = include_str!(\"../FIXTURE.md\");",
            ),
            ("FIXTURE.md", "fixture document"),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        for path in [
            "LICENSE",
            "third-party/fixture.txt",
            "src/fixture_embedded.rs",
            "FIXTURE.md",
        ] {
            assert!(closure.contains(path), "{path} is embedded");
            assert!(could_be_a_standing_input(path));
        }
        let mut refused = Tree::with(
            "src/hardware.rs",
            "const TEXT: &str = include_str!(\"../fixture.txt\");",
        );
        refused.push(("fixture.txt", "embedded outside the prefilter"));
        let error = standing_closure(&Tree::new(&refused)).unwrap_err();
        assert!(error.downcast_ref::<SourceWalkRefusal>().is_some());
        assert!(error.to_string().contains("fixture.txt"));
    }

    #[test]
    fn manifest_paths_and_patches_reach_whole_crates() {
        for root in [
            "[package]\n[patch.crates-io]\nfixture = { path = \"third-party/fixture-vendor\" }",
            "[package]\n[patch.'https://fixture.invalid']\nfixture = { path = 'third-party/fixture-vendor' }",
            "[package]\n[dependencies]\nrenamed = { path = \"third-party/fixture-vendor\" }",
            "[package]\n[target.'cfg(unix)'.build-dependencies.renamed]\npath = \"third-party/fixture-vendor\"",
            "[package]\n[dependencies]\nrenamed = {\n path = \"third-party/fixture-vendor\",\n package = \"fixture-package\"\n}",
        ] {
            let mut files = Tree::with("Cargo.toml", root);
            files.extend([
                ("third-party/fixture-vendor/Cargo.toml", "[package]\nname = \"fixture-package\"\n[dependencies]\nrenamed = { path = \"../fixture-transitive\" }"),
                ("third-party/fixture-vendor/src/lib.rs", "pub fn fixture() {}"),
                ("third-party/fixture-vendor/data.bin", "fixture data"),
                ("third-party/fixture-vendor/tjm.json", "{}"),
                ("third-party/fixture-transitive/Cargo.toml", "[package]\nname = \"fixture-transitive\""),
                ("third-party/fixture-transitive/src/lib.rs", "pub fn fixture() {}"),
                ("third-party/fixture-unused/Cargo.toml", "[package]\nname = \"fixture-unused\""),
                ("third-party/fixture-unused/src/lib.rs", "pub fn fixture() {}"),
            ]);
            let tree = Tree::new(&files);
            for closure in [standing_closure(&tree).unwrap(), root_closure(&tree).unwrap()] {
                for (path, _) in &files {
                    if path.starts_with("third-party/fixture-unused/") || is_test_job_mapping(path) {
                        assert!(!closure.contains(*path), "{path} is not a build input");
                    } else if path.starts_with("third-party/") {
                        assert!(closure.contains(*path), "{path} under {root:?}");
                        assert!(could_be_a_standing_input(path));
                    }
                }
            }
            // Every crate member is compared even when Rust never names it.
            let changed = files.iter().map(|(path, body)| {
                (*path, if *path == "third-party/fixture-vendor/data.bin" { "different data" } else { *body })
            }).collect::<Vec<_>>();
            assert_eq!(standing_closure_changes(&tree, &Tree::new(&changed)).unwrap(),
                vec!["third-party/fixture-vendor/data.bin".to_owned()]);
        }
    }

    #[test]
    fn outside_path_crates_keep_test_only_dependencies_separate() {
        let mut files = Tree::with(
            "Cargo.toml",
            "[package]\n[dev-dependencies]\nfixture = { path = \"third-party/fixture-checks\" }",
        );
        files.extend([
            (
                "third-party/fixture-checks/Cargo.toml",
                "[package]\nname = \"fixture-checks\"",
            ),
            (
                "third-party/fixture-checks/src/lib.rs",
                "pub fn fixture() {}",
            ),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(!closure.contains("third-party/fixture-checks/src/lib.rs"));

        let mut unsupported = Tree::with(
            "Cargo.toml",
            "[package]\n[dependencies]\nfixture = { path = \"libraries/fixture-outside\" }",
        );
        unsupported.extend([
            (
                "libraries/fixture-outside/Cargo.toml",
                "[package]\nname = \"fixture-outside\"",
            ),
            (
                "libraries/fixture-outside/src/lib.rs",
                "pub fn fixture() {}",
            ),
        ]);
        let error = standing_closure(&Tree::new(&unsupported)).unwrap_err();
        assert!(error.downcast_ref::<SourceWalkRefusal>().is_some());
        assert!(error.to_string().contains("prefilter"));

        let files = Tree::with(
            "Cargo.toml",
            "[package]\n[dependencies]\nfixture = { path = \"../outside-fixture\" }",
        );
        assert!(standing_closure(&Tree::new(&files))
            .unwrap_err()
            .downcast_ref::<SourceWalkRefusal>()
            .is_some());
    }

    /// A protocol description is broker source spelled in another language.
    #[test]
    fn a_protocol_a_reached_module_generates_from_is_in_the_closure() {
        let mut files = Tree::with(
            "src/hardware.rs",
            "pub fn run() { wayland_scanner::generate_server_code!(\"protocols/fixture-v1.xml\"); }",
        );
        files.push(("protocols/fixture-v1.xml", "<protocol/>"));
        files.push(("protocols/unused-v1.xml", "<protocol/>"));
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("protocols/fixture-v1.xml"));
        assert!(!closure.contains("protocols/unused-v1.xml"));
    }

    /// Files declared by a build script join the closure directly, whereas a declared directory
    /// adds nothing on its own; protocols beneath it join only when generated from by a reached
    /// module.
    #[test]
    fn what_the_build_script_declares_it_reads_is_in_the_closure() {
        let mut files = Tree::with(
            "build.rs",
            "fn main() {\n    println!(\"cargo:rerun-if-changed=src/fixture_catalog.json\");\n    println!(\"cargo:rerun-if-changed=protocols\");\n}",
        );
        files.push(("src/fixture_catalog.json", "{}"));
        files.push(("src/unread_catalog.json", "{}"));
        files.push(("protocols/unused-v1.xml", "<protocol/>"));
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains("src/fixture_catalog.json"));
        assert!(!closure.contains("protocols/unused-v1.xml"));
        assert!(!closure.contains("src/unread_catalog.json"));

        // A declared input the prefilter would skip could change without the
        // walk ever running, so the revision is refused instead.
        let mut outside = Tree::with(
            "build.rs",
            "fn main() { println!(\"cargo:rerun-if-changed=fixture_catalog.json\"); }",
        );
        outside.push(("fixture_catalog.json", "{}"));
        assert!(standing_closure(&Tree::new(&outside)).is_err());
    }

    #[test]
    fn json_selected_build_inputs_follow_new_profiles_without_a_path_list() {
        let mut files = Tree::with(
            "build.rs",
            "// seeddesk-build-inputs-json: config/fixture-catalog.json source_file\nfn main() {}",
        );
        files.extend([
            ("config/fixture-catalog.json", r#"{"profiles":[{"source_file":"config/fixture-a.txt"},{"source_file":"config/fixture-b.txt"}]}"#),
            ("config/fixture-a.txt", "first policy"),
            ("config/fixture-b.txt", "new policy"),
            ("config/fixture-unused.txt", "not embedded"),
        ]);
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        for input in [
            "config/fixture-catalog.json",
            "config/fixture-a.txt",
            "config/fixture-b.txt",
        ] {
            assert!(closure.contains(input), "{input}");
        }
        assert!(!closure.contains("config/fixture-unused.txt"));
    }

    #[test]
    fn invalid_json_build_inputs_are_a_typed_source_refusal() {
        for document in [
            "broken json",
            "{}",
            r#"{"source_file":17}"#,
            r#"{"source_file":"../outside.txt"}"#,
            r#"{"source_file":"config/fixture-missing.txt"}"#,
        ] {
            let mut files = Tree::with("build.rs", "// seeddesk-build-inputs-json: config/fixture-catalog.json source_file\nfn main() {}");
            files.push(("config/fixture-catalog.json", document));
            let error = standing_closure(&Tree::new(&files)).unwrap_err();
            assert!(
                error.downcast_ref::<SourceWalkRefusal>().is_some(),
                "{error:#}"
            );
        }
    }

    /// The gate, VM harness, account recipes, and ignore policy are not compiled into standing
    /// binaries so previews cover them.
    /// Because Python can assemble installed components, the prefilter triggers a walk on Python
    /// files without treating unrelated harness scripts as standing.
    #[test]
    fn the_gate_and_its_harness_are_not_standing_inputs() {
        const OUTSIDE: [&str; 7] = [
            "scripts/build.sh",
            "scripts/test-all.sh",
            "scripts/cargo.sh",
            "tests/vm/vm_test.py",
            "scripts/account.mk",
            ".gitignore",
            "docs/HOT_RELOAD.md",
        ];
        let mut files = Tree::minimal();
        for path in OUTSIDE {
            files.push((path, "unchanged"));
        }
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        for path in OUTSIDE {
            assert!(!closure.contains(path), "{path} is carried by a preview");
            assert_eq!(
                could_be_a_standing_input(path),
                path.ends_with(".py") || path.ends_with(".sh"),
                "{path}"
            );
        }
    }

    #[test]
    fn only_a_changed_closure_file_is_reported() {
        let base = Tree::new(&Tree::minimal());

        let mut elsewhere = Tree::with("src/notepad.rs", "pub fn edit() { /* rewritten */ }");
        elsewhere.push(("scripts/build.sh", "rewritten"));
        assert!(standing_closure_changes(&base, &Tree::new(&elsewhere))
            .unwrap()
            .is_empty());

        let broker = Tree::with("src/hardware.rs", "pub fn run() { /* different */ }");
        assert_eq!(
            standing_closure_changes(&base, &Tree::new(&broker)).unwrap(),
            vec!["src/hardware.rs".to_owned()]
        );
    }

    /// A module dropped from the closure by the same commit that changes it is
    /// still a change to what is running, which is why the comparison runs
    /// over both revisions' closures rather than the candidate's alone.
    #[test]
    fn a_module_the_broker_stops_using_is_still_compared() {
        let before = Tree::with("src/hardware.rs", "pub fn run() { crate::notepad::edit() }");
        let after = Tree::with("src/notepad.rs", "pub fn edit() { /* rewritten */ }");
        assert!(
            standing_closure_changes(&Tree::new(&before), &Tree::new(&after))
                .unwrap()
                .contains(&"src/notepad.rs".to_owned())
        );
    }

    /// Skipping the walk is only sound while the prefilter admits everything
    /// the walk can return.
    #[test]
    fn the_prefilter_admits_every_closure_member() {
        let mut files = Tree::with(
            "src/hardware.rs",
            "pub fn run() { wayland_scanner::generate_server_code!(\"protocols/fixture-v1.xml\"); }",
        );
        files.push(("protocols/fixture-v1.xml", "<protocol/>"));
        files.push((".cargo/config.toml", "[build]"));
        files.push(("rust-toolchain.toml", "[toolchain]"));
        let closure = standing_closure(&Tree::new(&files)).unwrap();
        assert!(closure.contains(".cargo/config.toml"));
        assert!(closure.contains("rust-toolchain.toml"));
        for path in &closure {
            assert!(
                could_be_a_standing_input(path),
                "{path} is in the closure but the prefilter would skip the walk"
            );
        }
    }

    /// Source that does not compile is still source this has to classify, and
    /// it must answer rather than panic.
    #[test]
    fn malformed_source_is_classified_without_panicking() {
        for body in [
            "use;",
            "use ",
            "use crate::",
            "use crate::{notepad",
            "protocols/",
            "use crate::notepad",
            "#[cfg(",
            "#[cfg(test)]",
            "#[cfg(all(test,)] mod notes;",
            "#[cfg(any())] mod notes;",
            "#[doc = \"]\"] mod notes;",
            "#[] mod notes;",
        ] {
            let files = Tree::with("src/hardware.rs", body);
            standing_closure(&Tree::new(&files)).expect("a revision is classifiable");
        }
        let files = Tree::with("src/hardware.rs", "mod ;");
        assert!(standing_closure(&Tree::new(&files))
            .unwrap_err()
            .is::<SourceWalkRefusal>());
    }

    #[test]
    fn inline_macro_modules_have_no_external_path_and_external_names_must_be_known() {
        let module = ModuleFile::beside_file("src/fixture_shore.rs".to_owned());
        for source in [
            "macro_rules! fixture_ids {\n ($fixture_module:ident) => {\n mod $fixture_module {\n fn run() {}\n }\n };\n}",
            "pub(crate) mod $fixture_module { fn run() {} }",
            "mod r#fixture_inline { fn run() {} }",
        ] {
            assert!(declarations(source, &module).unwrap().is_empty());
        }
        let Err(error) = declarations("mod $fixture_module;", &module) else {
            panic!("an unknown external module name must be refused");
        };
        assert!(error.is::<SourceWalkRefusal>());
    }

    #[test]
    fn a_revision_without_the_standing_binaries_is_refused() {
        assert!(standing_closure(&Tree::new(&[("src/lib.rs", "pub mod hardware;")])).is_err());
    }

    #[test]
    fn root_inputs_are_separate_from_the_preview_boundary() {
        let mut files = Tree::minimal();
        files.extend([
            ("src/fixture_shared.rs", "pub fn shared() {}"),
            ("src/bin/fixture_broker.rs", "pub fn broker() {}"),
            ("src/bin/fixture_controller.rs", "pub fn controller() {}"),
            ("src/bin/fixture_manager.rs", "pub fn manager() {}"),
            ("src/bin/fixture_tests.rs", "fn only_a_test() {}"),
            ("rust-toolchain.toml", "[toolchain]"),
            (".cargo/config.toml", "[build]"),
        ]);
        for (path, body) in &mut files {
            *body = match *path {
                "src/lib.rs" => "pub mod hardware;\npub mod notepad;\npub mod fixture_shared;",
                "src/bin/seeddesk.rs" => "mod fixture_broker;\n#[cfg(test)]\nmod fixture_tests;\nfn main() { seeddesk::fixture_shared::shared() }",
                "src/bin/seeddeskctl.rs" => "mod fixture_controller;\nfn main() { seeddesk::fixture_shared::shared() }",
                "src/bin/seeddesk-merge-manager.rs" => "mod fixture_manager;\nfn main() { seeddesk::fixture_shared::shared() }",
                _ => *body,
            };
        }
        let base = Tree::new(&files);
        let standing = standing_closure(&base).unwrap();
        let root = root_closure(&base).unwrap();
        for (path, body) in &files {
            let changed = format!("{body}\n// different input");
            let after = files
                .iter()
                .map(|(p, b)| (*p, if p == path { changed.as_str() } else { *b }))
                .collect::<Vec<_>>();
            let changes = root_closure_changes(&base, &Tree::new(&after)).unwrap();
            if *path == "src/bin/fixture_manager.rs" || *path == "src/bin/seeddesk-merge-manager.rs"
            {
                assert!(standing.contains(*path), "{path} still prevents a preview");
                assert!(!standing_closure_changes(&base, &Tree::new(&after))
                    .unwrap()
                    .is_empty());
                assert!(changes.is_empty(), "{path} never runs as root");
            } else if *path == "src/bin/fixture_tests.rs" {
                assert!(!standing.contains(*path));
                assert!(!root.contains(*path));
                assert!(changes.is_empty());
            } else if root.contains(*path) {
                assert_eq!(changes, vec![path.to_string()], "{path}");
            }
        }
        assert!(!root.contains("src/bin/fixture_broker.rs"));
        assert!(!root.contains("src/bin/seeddesk.rs"));
        for path in [
            "src/bin/fixture_controller.rs",
            "src/fixture_shared.rs",
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "src/lib.rs",
            "rust-toolchain.toml",
            ".cargo/config.toml",
        ] {
            assert!(root.contains(path), "{path} is a root input");
        }
    }

    #[test]
    fn a_removed_root_edge_does_not_hide_changed_root_code() {
        let before = Tree::with("src/hardware.rs", "pub fn run() { crate::notepad::edit() }");
        let after = Tree::with("src/notepad.rs", "pub fn edit() { /* changed */ }");
        assert!(
            root_closure_changes(&Tree::new(&before), &Tree::new(&after))
                .unwrap()
                .contains(&"src/notepad.rs".to_owned())
        );
    }

    #[test]
    #[allow(clippy::assertions_on_constants)] // Deliberately pins the maintainer's decision.
    fn the_root_code_stop_is_on_unless_the_person_switches_it_off() {
        assert!(
            ROOT_CODE_STOPS_AUTOMATIC_MERGES_BY_DEFAULT,
            "SeedDesk's maintainer chose a root-code stop that is on until the person switches it off"
        );
        let shared = tempfile::tempdir().unwrap();
        let settings = shared
            .path()
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
        assert!(
            root_code_stops_automatic_merges(shared.path()),
            "no settings file yet"
        );
        for (document, stops) in [
            (r#"{"schema":1,"read_only_mounts":[]}"#.to_owned(), true),
            (
                format!(r#"{{"schema":1,"{ROOT_CODE_STOP_SETTING}":true}}"#),
                true,
            ),
            (
                format!(r#"{{"schema":1,"{ROOT_CODE_STOP_SETTING}":false}}"#),
                false,
            ),
            // What cannot be trusted keeps the stop on.
            (
                format!(r#"{{"schema":2,"{ROOT_CODE_STOP_SETTING}":false}}"#),
                true,
            ),
            (
                format!(r#"{{"schema":1,"{ROOT_CODE_STOP_SETTING}":"no"}}"#),
                true,
            ),
            ("not json".to_owned(), true),
        ] {
            seeddesk_atomic_file::write(&settings, &document).unwrap();
            assert_eq!(
                root_code_stops_automatic_merges(shared.path()),
                stops,
                "{document}"
            );
        }
        let elsewhere = shared.path().join("elsewhere.json");
        seeddesk_atomic_file::write(
            &elsewhere,
            format!(r#"{{"schema":1,"{ROOT_CODE_STOP_SETTING}":false}}"#),
        )
        .unwrap();
        std::fs::remove_file(&settings).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &settings).unwrap();
        assert!(
            root_code_stops_automatic_merges(shared.path()),
            "a link is never followed to a choice"
        );
    }

    #[test]
    fn root_classifications_stop_automatic_merging_only_while_switched_on() {
        let repository = tempfile::tempdir().unwrap();
        let classification = root_code_changes_for_range(
            repository.path(),
            &"a".repeat(40),
            &"b".repeat(40),
            &["src/fixture_root.rs".to_owned()],
        );
        assert!(matches!(classification, RootCodeChanges::Unknown { .. }));
        let changed = RootCodeChanges::Known {
            paths: vec!["src/fixture_root.rs".to_owned()],
        };
        let unchanged = RootCodeChanges::Known { paths: Vec::new() };
        for switched_on in [false, true] {
            for stopping in [&classification, &changed] {
                assert_eq!(
                    stopping.automatic_merge_refusal(switched_on).is_some(),
                    switched_on,
                    "{stopping:?}"
                );
            }
            assert_eq!(unchanged.automatic_merge_refusal(switched_on), None);
        }
    }

    /// `HEAD`'s tree with the content identifier of each of `touched`
    /// replaced, as a commit changing exactly those files would have it.
    struct Touched<'a> {
        tree: &'a GitRevisionTree,
        entries: BTreeMap<String, String>,
    }

    impl<'a> Touched<'a> {
        fn new(tree: &'a GitRevisionTree, touched: &[&str]) -> Self {
            let mut entries = tree.entries().clone();
            for path in touched {
                let entry = entries
                    .get_mut(*path)
                    .unwrap_or_else(|| panic!("{path} is not in HEAD's tree"));
                entry.push_str("-changed");
            }
            Self { tree, entries }
        }
    }

    impl RevisionTree for Touched<'_> {
        fn entries(&self) -> &BTreeMap<String, String> {
            &self.entries
        }

        fn read(&self, path: &str) -> Result<Vec<u8>> {
            self.tree.read(path)
        }
    }

    /// Ask plain Git about the source checkout, which may be a linked worktree
    /// during a chat gate.
    fn source_checkout_git(root: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .output()
            .expect("run Git in the source checkout");
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("Git output is UTF-8")
            .trim()
            .to_owned()
    }

    /// Telling one standing program apart from the rest against the real
    /// repository tree: files only the test scheduler builds from are its own,
    /// while shared files like the broker or lockfile belong to others.
    #[test]
    fn the_real_tree_tells_one_standing_program_apart_from_the_others() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the package lies two directories below the repository");
        let head = source_checkout_git(root, &["rev-parse", "--verify", "HEAD^{commit}"]);
        let common = PathBuf::from(source_checkout_git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ));
        let tree = GitRevisionTree::at(&common, &head).unwrap();
        let daemon = merge_manager()
            .located(tree.entries())
            .unwrap()
            .expect("the merge manager is required");
        let identity = program_source_identity(&tree, daemon).unwrap();
        let apart = |touched: &[&str]| {
            let changed = Touched::new(&tree, touched);
            (
                standing_changes_apart(&tree, &changed, daemon).unwrap(),
                program_source_identity(&changed, daemon).unwrap(),
            )
        };

        let (changes, changed_identity) = apart(&[daemon]);
        assert_eq!(
            changes,
            ProgramChanges {
                others: Vec::new(),
                other_programs: Vec::new(),
                own: vec![daemon.to_owned()],
            }
        );
        assert_ne!(changed_identity, identity);

        let (changes, changed_identity) = apart(&["src/compositor.rs"]);
        assert_eq!(changes.others, ["src/compositor.rs"]);
        assert_eq!(changes.other_programs, ["the broker"]);
        assert!(changes.own.is_empty());
        assert_eq!(
            changed_identity, identity,
            "the merge manager is not built from the broker's compositor"
        );

        // The lockfile and the toolchain build every program: a change to
        // either is never one program's alone, though its identity sees it.
        let (changes, changed_identity) = apart(&["Cargo.lock", "rust-toolchain.toml"]);
        assert_eq!(changes.others, ["Cargo.lock", "rust-toolchain.toml"]);
        assert!(changes.own.is_empty());
        assert!(changes.other_programs.contains(&"the broker"));
        assert_ne!(changed_identity, identity);

        let (changes, changed_identity) = apart(&["scripts/sdscheduler_client.py"]);
        assert_eq!(changes, ProgramChanges::default());
        assert_eq!(changed_identity, identity);
    }

    /// Verifies the standing closure (broker, controller, daemon) vs previewable code (desktop,
    /// Mutator, gate/harness) against the live repo so mismatches fail loudly instead of offering
    /// unsound previews.
    /// Reads committed `HEAD` rather than the working tree so ignored build outputs, caches,
    /// retained VM runs, or concurrent writes never inject stray manifests.
    #[test]
    fn the_real_tree_reaches_what_a_preview_leaves_standing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the package lies two directories below the repository");
        let head = source_checkout_git(root, &["rev-parse", "--verify", "HEAD^{commit}"]);
        let common = PathBuf::from(source_checkout_git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ));
        let tree = GitRevisionTree::at(&common, &head).expect("HEAD's tree is readable");
        let closure = standing_closure(&tree).expect("this repository is a SeedDesk revision");
        // The harness that seals the headless tests is a dev-dependency, so a
        // change to it reaches no standing binary, however much broker test
        // code names it.
        if closure
            .iter()
            .any(|path| path.starts_with("crates/seeddesk-test-seal/"))
        {
            let namings = crate_namings(&tree).expect("HEAD's manifests are readable");
            let namings = match namings.get("seeddesk_test_seal") {
                None => "no manifest names it".to_owned(),
                Some(namings) => namings
                    .iter()
                    .map(|(manifest, dev)| {
                        let table = if *dev {
                            "dev-dependencies"
                        } else {
                            "a table a binary is built from"
                        };
                        format!("{manifest} ({table})")
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            panic!("the test seal joined the standing closure; named by: {namings}");
        }
        // The daemon is a binary of the root package or of a package of its
        // own, and its module tree lies beside whichever crate root it has.
        let daemon = merge_manager()
            .located(tree.entries())
            .expect("HEAD holds the daemon in one place")
            .expect("the daemon is required");
        let daemon_modules = match daemon.strip_suffix("main.rs") {
            Some(directory) => directory.to_owned(),
            None => format!("{}/", daemon.strip_suffix(".rs").unwrap()),
        };
        // A module compiled into tests alone leaves the closure, and only
        // because the walk read its declaration as one: every module file
        // below the standing trees is either reached or such a test module.
        let tests_alone = test_module_tree(&tree, &closure);
        for path in [
            "src/compositor/headless/mod.rs".to_owned(),
            "src/bin/seeddeskctl/tests.rs".to_owned(),
            format!("{daemon_modules}tests.rs"),
        ] {
            assert!(
                tests_alone.contains(&path) && !closure.contains(&path),
                "{path} is compiled into tests alone, so a preview carries a change to it"
            );
        }
        if let Some(package) = daemon.strip_suffix("/src/main.rs") {
            let manifest = format!("{package}/Cargo.toml");
            assert!(
                closure.contains(&manifest),
                "{manifest} decides what the daemon is built from"
            );
        }
        for (prefix, owner) in [
            ("src/bin/seeddeskctl/", "the privileged controller"),
            (daemon_modules.as_str(), "the merge-manager daemon"),
            ("src/compositor/", "the standing broker"),
            (
                "crates/seeddesk-core/src/desktop_protocol/",
                "the standing protocol",
            ),
        ] {
            for path in tree
                .entries()
                .keys()
                .filter(|path| path.starts_with(prefix) && path.ends_with(".rs"))
            {
                assert!(
                    closure.contains(path) || tests_alone.contains(path),
                    "{path} is part of {owner}'s module tree"
                );
            }
        }
        // The gate's Test Job mappings beside a reached crate's sources are
        // compiled into nothing, which holds only while no reached source
        // embeds one and no reached build script reads one.
        let mappings = closure
            .iter()
            .filter(|path| path.starts_with("crates/"))
            .filter_map(|path| Some(format!("{}/tjm.json", path.rsplit_once('/')?.0)))
            .filter(|mapping| tree.entries().contains_key(mapping))
            .collect::<BTreeSet<_>>();
        assert!(
            !mappings.is_empty(),
            "the broker reaches a repository crate whose files name their jobs"
        );
        for mapping in &mappings {
            assert!(!closure.contains(mapping), "{mapping} joined the closure");
        }
        let mapping_name = ["tjm", "json"].join(".");
        for path in closure.iter().filter(|path| path.ends_with(".rs")) {
            let source = read_source(&tree, path).unwrap();
            if path == "build.rs" || path.ends_with("/build.rs") {
                assert!(
                    !source.contains(&mapping_name),
                    "{path} reads a Test Job mapping into a standing binary"
                );
            }
            for embedding in ["include_str!", "include_bytes!", "include!"] {
                for (start, _) in source.match_indices(embedding) {
                    let call = &source[start..];
                    let call = &call[..call.find(';').unwrap_or(call.len())];
                    assert!(
                        !call.contains(&mapping_name),
                        "{path} embeds a Test Job mapping into a standing binary"
                    );
                }
            }
        }
        for path in [
            "src/bin/seeddesk.rs",
            "src/bin/seeddeskctl.rs",
            daemon,
            "src/lib.rs",
            "src/compositor.rs",
            "src/protocol_servers.rs",
            // The frozen restart handoff the controller still answers.
            "src/restart_handoff.rs",
            // The code every program shares, module by module: the crate's
            // manifest, root and build script, and the modules the standing
            // binaries use.
            "crates/seeddesk-core/Cargo.toml",
            "crates/seeddesk-core/build.rs",
            "crates/seeddesk-core/src/lib.rs",
            "crates/seeddesk-core/src/launcher.rs",
            "crates/seeddesk-core/src/sandbox.rs",
            "crates/seeddesk-core/src/desktop_protocol.rs",
            // The daemon's own library, module by module, and the model
            // catalog its build script compiles in.
            "crates/seeddesk-workflow/Cargo.toml",
            "crates/seeddesk-workflow/build.rs",
            "crates/seeddesk-workflow/src/lib.rs",
            "crates/seeddesk-workflow/src/merge_manager_protocol.rs",
            "crates/seeddesk-workflow/src/preview_closure.rs",
            "crates/seeddesk-workflow/src/agent_models.rs",
            "src/agent_models.json",
            // The compiled document includes every host profile, and the
            // core's build script declares each unlock policy it compiles in.
            "config/host-requirements.json",
            "config/pam/seeddesk-unlock",
            "config/pam/seeddesk-unlock-arch",
            "config/pam/seeddesk-unlock-fedora",
            "src/locations.conf",
            "protocols/seeddesk-shell-v1.xml",
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            // A shared library the broker links brings its manifest and its
            // crate root, whose items the broker uses.
            "crates/seeddesk-ui/Cargo.toml",
            "crates/seeddesk-ui/src/lib.rs",
            // The built-in themes, which that library's build script lists.
            "crates/seeddesk-appearance/build.rs",
            "crates/seeddesk-appearance/themes/original.json",
            "root/controller/main.rs",
        ] {
            assert!(
                closure.contains(path),
                "{path} is built into a process a preview leaves standing"
            );
        }
        let root_closure = root_closure(&tree).expect("root inputs are classifiable");
        let expected = tree
            .entries()
            .keys()
            .filter(|path| path.starts_with("root/"))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut expected_root_code = expected.clone();
        expected_root_code.insert("Makefile".to_owned());
        assert_eq!(root_closure, expected_root_code);
        assert!(could_be_a_standing_input("Makefile"));
        for path in &expected {
            assert!(
                closure.contains(path),
                "{path} is a stable privileged input"
            );
            assert!(could_be_a_standing_input(path));
        }
        for path in [
            "scripts/host_dependency_packages.py",
            "scripts/lock_context.py",
            "scripts/atomic_file.py",
            "crates/seeddesk-ui/src/lib.rs",
        ] {
            assert!(!root_closure.contains(path), "{path} belongs to user space");
        }
        // Root artifact producers are classified without becoming standing code.
        // A changed blob in the real committed tree still belongs to the preview.
        struct ChangedSource<'a> {
            base: &'a GitRevisionTree,
            entries: BTreeMap<String, String>,
            path: &'a str,
            bytes: Vec<u8>,
        }
        impl RevisionTree for ChangedSource<'_> {
            fn entries(&self) -> &BTreeMap<String, String> {
                &self.entries
            }

            fn read(&self, path: &str) -> Result<Vec<u8>> {
                if path == self.path {
                    Ok(self.bytes.clone())
                } else {
                    self.base.read(path)
                }
            }
        }
        for path in ["scripts/atomic_file.py", "scripts/lock_context.py"] {
            let mut bytes = tree.read(path).unwrap();
            bytes.extend_from_slice(b"\n# fixture source change\n");
            let mut changed = ChangedSource {
                base: &tree,
                entries: tree.entries().clone(),
                path,
                bytes,
            };
            changed
                .entries
                .insert(path.to_owned(), "changed-source-identity".to_owned());
            // Import discovery may read assembly helpers without treating them
            // as bytes compiled into a process a preview leaves standing.
            assert!(!closure.contains(path), "{path} is carried by a preview");
            assert!(standing_closure_changes(&tree, &changed)
                .unwrap()
                .is_empty());
            assert!(!root_closure.contains(path), "{path} belongs to user space");
        }
        for path in [
            "LICENSE",
            "THIRD_PARTY.md",
            "Cargo.lock",
            // The desktop's notices are read from its own third-party
            // material while the controller builds.
            "crates/seeddesk-text/fonts/LICENSE",
            "crates/seeddesk-text/fonts/LICENSE-Cabin.txt",
        ] {
            assert!(
                closure.contains(path),
                "{path} is embedded by the controller"
            );
        }
        for path in [
            "crates/seeddesk-text/fonts/tjm.json",
            "crates/apps/seeddesk-app-ui/third-party/tjm.json",
            "third-party/tjm.json",
        ] {
            assert!(!desktop_notice_input(path), "{path} is no notice input");
        }
        for path in [
            "crates/seeddesk-text/fonts/LICENSE-Cabin.txt",
            "crates/core/data/MPL-2.0.txt",
            "crates/core/data/README.md",
            "crates/core/icons/CC-BY-4.0.txt",
            "third-party/license-evidence/sources.json",
            "third-party/license-evidence/crates/example-1.0.0/upstream-page.html",
            "third-party/vendored/COPYING",
        ] {
            assert!(desktop_notice_input(path), "{path} becomes a notice text");
        }
        for path in [
            "third-party/inventory.json",
            "third-party/notice-texts.json",
            "crates/apps/seeddesk-app-ui/fonts/LICENSE",
            "crates/seeddesk-ui/src/lib.rs",
            // Fonts and data contribute no text; vendored sources and
            // manifests are the walk's own to reach.
            "crates/seeddesk-text/fonts/DejaVuSans.ttf",
            "crates/core/data/rules.dat",
            "third-party/vendored/Cargo.toml",
            "third-party/vendored/src/lib.rs",
            "crates/core/target/data/LICENSE",
        ] {
            assert!(!desktop_notice_input(path), "{path} is no notice text");
        }
        for prefix in ["third-party/smithay/", "third-party/wayland-backend/"] {
            let members = tree
                .entries()
                .keys()
                .filter(|path| path.starts_with(prefix) && !is_test_job_mapping(path))
                .collect::<Vec<_>>();
            assert!(!members.is_empty(), "{prefix} is a vendored crate");
            for member in members {
                assert!(closure.contains(member), "{member} is a broker dependency");
            }
        }
        for path in &closure {
            assert!(
                could_be_a_standing_input(path),
                "{path} skips the prefilter"
            );
        }
        for path in [
            "crates/seeddesk-desktop/src/main.rs",
            "crates/seeddesk-mutator/Cargo.toml",
            "crates/seeddesk-mutator/src/main.rs",
            // Modules of the shared core only the desktop generation and the
            // Mutator use: the walk reads that crate module by module too.
            "crates/seeddesk-core/src/icon.rs",
            // A crate only the desktop generation and the Mutator link.
            "crates/seeddesk-accessibility-bus/src/lib.rs",
            // A module of that shared library only the desktop generation and
            // the Mutator use: the walk reads its crate module by module.
            "crates/seeddesk-ui/src/file_chooser.rs",
            // A test module of a library whose build script lists a directory.
            "crates/seeddesk-appearance/src/appearance/theme/tests.rs",
            "scripts/build.sh",
            "scripts/test-all.sh",
            "tests/vm/vm_test.py",
            "scripts/account.mk",
            ".gitignore",
            "AGENTS.md",
        ] {
            assert!(!closure.contains(path), "{path} is carried by a preview");
        }
    }
}
