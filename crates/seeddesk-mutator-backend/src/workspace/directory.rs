//! The workspace layout: a chat directory that is the agent's working
//! directory, with worktrees opened on demand below it.
//!
//! A chat created with a workspace records its directory exactly where a
//! chat before workspaces recorded its worktree: `chat-<n>-<identity>` in its
//! worktree storage. That directory starts out holding only what the Mutator
//! generates — an `AGENTS.md` naming the instructions the agent must read, and
//! a `Makefile` that runs the gate in the chat's worktree — and the chat opens
//! its SeedDesk worktree at `<directory>/SeedDesk` when its work needs one.
//!
//! The worktree's private Git directory, `worktrees/chat-<n>-<identity>` in
//! the common Git directory, is created with the chat directory rather than
//! with the worktree. Two things need it before any worktree exists: the
//! chat's build broker keeps its endpoints there, and the agent's sandbox,
//! whose mounts are fixed when the agent starts, binds it writable so that a
//! worktree opened later can commit. Until the worktree is attached the
//! directory holds a `locked` file, which keeps `git worktree prune` from
//! removing it and which Git otherwise never reads; `git worktree list` does
//! not show a directory that names no worktree.
//!
//! Opening the worktree attaches it to that directory by hand, writing the
//! same four files `git worktree add` writes — the worktree's `.git` pointer,
//! and the private directory's `gitdir`, `commondir` and `HEAD` — and then
//! checking the branch out with `git reset --hard`. Git cannot be asked to
//! use an existing private directory, and the name it would choose for a
//! fresh one comes from the worktree's base name, which is the same
//! `SeedDesk` in every chat.

use crate::bounded_one_line;
use crate::diagnostic_line;
use crate::is_chat_identity;
use crate::short_oid;
use crate::ChatStartupRefusalReason;
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use super::git::{
    checkout_git_status, existing_commit, read_git_topology_file, retain_chat_branch_reflogs,
    ChatGitPlaces,
};
use super::model::{ChatWorkspace, WorkspaceLayout, SEEDDESK_REPOSITORY_NAME};
use super::paths::{
    create_or_verify_real_subdirectory, open_owned_real_directory, require_owned_real_directory,
};
use super::storage::{
    reserve_worktree_storage_directory, resolve_canonical_repository,
    validated_worktree_storage_directory,
};

/// The file a private Git directory holds while no worktree is attached to
/// it. Git keeps a locked entry from `git worktree prune`.
pub(super) const RESERVED_LOCK_FILE: &str = "locked";
const RESERVED_LOCK_REASON: &str =
    "kept for a SeedDesk Mutator chat whose worktree is opened on demand\n";
/// The generated instructions file in a chat's workspace. Every provider
/// reads `AGENTS.md` from its working directory as project instructions.
pub const WORKSPACE_INSTRUCTIONS_FILE: &str = "AGENTS.md";
pub const WORKSPACE_MAKEFILE: &str = "Makefile";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAssetRepository {
    pub name: String,
    /// The clone the guardian keeps, which the agent reads but never changes.
    pub clone: PathBuf,
    /// The repository's own `AGENTS.md` in that clone, when it has one.
    pub instructions: Option<PathBuf>,
    pub cloned: bool,
    pub opened: bool,
}

impl WorkspaceAssetRepository {
    fn of(repository: &super::app_worktrees::AssetRepository, opened: bool) -> Self {
        Self {
            name: repository.name.to_string(),
            clone: repository.clone.clone(),
            instructions: repository.instructions(),
            cloned: repository.cloned(),
            opened,
        }
    }
}

/// Generates the workspace `AGENTS.md` pointing to the governing `AGENTS.md` (the worktree's once
/// opened, canonical's read-only copy until then) and listing configured asset repositories,
/// clones, and instructions.
/// Nothing written here lives in any tracked file.
pub fn workspace_instructions(
    canonical_copy: &Path,
    branch: &str,
    worktree_name: &str,
    repositories: &[WorkspaceAssetRepository],
) -> String {
    let copy = canonical_copy.display();
    let mut text = format!(
        "# This chat's workspace\n\
         \n\
         The SeedDesk Mutator generated this file. This directory is a Mutator chat's\n\
         workspace: your working directory, and yours to write in.\n\
         \n\
         Before acting on anything in SeedDesk, read SeedDesk's own `AGENTS.md`\n\
         completely, from its first line to its last, and follow it:\n\
         \n\
         - `{worktree_name}/AGENTS.md`, once this chat has opened its SeedDesk worktree;\n\
         - until then, `{copy}/AGENTS.md`.\n\
         \n\
         That file governs every change. This one only says where things are:\n\
         \n\
         - `{worktree_name}/` is this chat's SeedDesk worktree, on the chat's own branch\n\
           `{branch}`. It does not exist until the chat opens it with the\n\
           `open_worktree` tool, which takes the repository name `{worktree_name}`, starts\n\
           the worktree at canonical's newest commit, or a child chat's at the commit\n\
           its parent chat had when it was made, and answers with the existing\n\
           worktree when the chat already has one.\n\
         - `{copy}/` is a read-only copy of canonical's newest commit, advanced\n\
           whenever canonical moves. Read SeedDesk there when you need no worktree.\n\
         - `make check`, `make flake-gate`, `make focused`, `make test-vm` and\n\
           `make gate-info` run in `{worktree_name}/` from here as well as from inside it.\n\
         - `make scene SCRIPT=<path> NAME=<scene>` records a demo script from here; SeedDesk's\n\
           `docs/agents/reference/FOOTAGE.md` says how.\n\
         - Without any worktree, {DIAGNOSTIC_GOALS}\n\
           run from here in the checkout this chat's build broker keeps at canonical's\n\
           committed state. They need no worktree of a repository this chat does not change.\n"
    );
    if repositories.is_empty() {
        return text;
    }
    text.push_str(
        "\n\
         ## Asset repositories\n\
         \n\
         The person running SeedDesk configured these asset repositories on the Asset Repositories\n\
         page of Settings. SeedDesk builds their apps and offers them like its own. Each\n\
         clone is read-only here: read it, and never try to change it.\n\
         \n",
    );
    for repository in repositories {
        let name = &repository.name;
        let clone = repository.clone.display();
        text.push_str(&format!("- `{name}`: its clone is `{clone}`"));
        if !repository.cloned {
            text.push_str(
                ", which does not exist yet; the Asset Repositories page in Settings says how its clone \
                 is going",
            );
        }
        if let Some(instructions) = &repository.instructions {
            text.push_str(&format!(
                ". Its own instructions are `{}`",
                instructions.display()
            ));
        }
        if repository.opened {
            text.push_str(&format!(
                ". This chat's worktree in it is `{name}/`, on the branch `{branch}`"
            ));
        }
        text.push_str(".\n");
    }
    text.push_str(&format!(
        "\n\
         To change one, open this chat's worktree in it with the `open_worktree` tool and\n\
         the repository's name. It creates `<name>/` here, on this chat's branch `{branch}`\n\
         in that repository. A child starts on its parent's branch tip there when that\n\
         branch exists, measured against that branch; otherwise it starts at the clone's\n\
         branch tip, or with no commit yet when the repository is still empty. It answers with the\n\
         existing worktree when the chat already has one. Before changing anything in a\n\
         repository, read its own `AGENTS.md` completely when it has one,\n\
         `<name>/AGENTS.md` once the worktree is open: it governs that repository as\n\
         SeedDesk's governs SeedDesk. Work and commit only in this chat's worktree there.\n\
         \n\
         SeedDesk's `docs/agents/reference/ASSET_REPOSITORIES.md` says what a repository holds and how a chat\n\
         works and gates in one. Its section \"Moving an app out of SeedDesk\" is the whole\n\
         procedure for moving one of SeedDesk's own apps into a repository, with\n\
         `scripts/asset_repository.py move-out`.\n\
         \n\
         `make check` gates the chat's commits in every worktree it opened together: each\n\
         repository's part is compared with its own base, its apps are built and tested\n\
         against this chat's SeedDesk, or against canonical's committed state while the\n\
         chat has no SeedDesk worktree, and the gate refuses while any worktree holds\n\
         uncommitted changes. Without a SeedDesk worktree, {GATE_CHECKOUT_GOALS}\n\
         run from here in the checkout this chat's build broker keeps at that canonical\n\
         commit. A gate moves it to canonical's newest commit: every diagnostic runs in it as\n\
         the last gate left it, and make gate-info reads it there, answering while a gate runs.\n\
         make footage-base [COMMIT=<canonical commit>] moves it for a chat that runs only\n\
         diagnostics.\n\
         Formatting and lockfile commands write into this chat's app worktrees; they need\n\
         no SeedDesk worktree. Use make lockfiles CHECK=1 to check without writing.\n\
         Notice evidence is read on demand: make third-party-notices assembles it, with\n\
         no committed inventory or regeneration step. These maintenance commands use the\n\
         broker locally and require any running gate or diagnostic to finish first.\n\
         A child's asset repository work goes to its parent, which merges this chat's branch\n\
         in each repository into its own, then gates and hands the combined work to its own\n\
         parent or, at the root, to the Merge Manager. For other chats, Try this version\n\
         previews changed apps of a repository, and once the chat's work is merged,\n\
         the Merge Manager integrates, lands and pushes its commits in each repository\n\
         with its SeedDesk work.\n"
    ));
    text
}

/// The goals a chat without any worktree still runs from its workspace, as
/// the generated makefile and instructions name them.
const DIAGNOSTIC_GOALS: &str =
    "make focused, make job ID=<build job>, make scene and make footage-base";

/// The goals a chat without a SeedDesk worktree still runs from its
/// workspace while it has worktrees in asset repositories, as the generated
/// makefile and instructions name them.
const GATE_CHECKOUT_GOALS: &str = "make check, make flake-gate, make focused, \
     make job ID=<build job>, make scene, make footage-base, make test-vm, make vm-build, make test-all-profile, make gate-info, make fmt, make flake-gate-info, \
     make lockfiles, make tree-check and make third-party-notices";

/// `text` as one word of a shell command inside a makefile recipe: quoted
/// for the shell, with every `$` doubled for make.
fn recipe_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''").replace('$', "$$"))
}

/// Generates the workspace Makefile: without a SeedDesk worktree,
/// `check`/`flake-gate`/`focused`/`test-vm`/`vm-build`/`test-all-profile` query the broker in
/// `gate_checkout`, `job` submits one build job with its own peak (`scripts/footage.py`),
/// `footage-base` moves `gate_checkout` (`gate::broker::footage_base`), and maintenance goals write
/// through to app worktrees.
/// `gate-info` runs read-only in the sandbox (or asks the broker before `gate_checkout` exists),
/// `scene` runs canonical's `scripts/scene.py` outside any checkout, and every other goal requires
/// a SeedDesk worktree.
pub fn workspace_makefile(
    worktree_name: &str,
    app_worktrees: &[String],
    gate_checkout: Option<&Path>,
    canonical_copy: &Path,
) -> String {
    let missing = if app_worktrees.is_empty() {
        format!(
            "This chat has no SeedDesk worktree yet. {DIAGNOSTIC_GOALS} run in the checkout its \
             build broker keeps at canonical; every other goal needs a SeedDesk worktree, which \
             the open_worktree tool opens."
        )
    } else {
        format!(
            "This chat has no SeedDesk worktree yet. {GATE_CHECKOUT_GOALS} run for its worktrees \
             in {} against canonical; every other goal needs a SeedDesk worktree, which the \
             open_worktree tool opens.",
            app_worktrees.join(", ")
        )
    };
    // Kept on one recipe line so broker-answered goals never fall through to the refusal; focused
    // command lines pass verbatim via the environment.
    // `make gate-info` inspects `gate_checkout` and the gated app repositories with all caller
    // variables forwarded.
    let gate_info_here = gate_checkout
        .and_then(Path::to_str)
        .map(|checkout| {
            let checkout = recipe_word(checkout);
            format!(
                "\t\tif [ -e {checkout}/.git ]; then \\\n\
                 \t\t\tSEEDDESK_MUTATOR_WORKTREE={checkout} \\\n\
                 \t\t\t\texec $(MAKE) --no-print-directory -C {checkout} gate-info; \\\n\
                 \t\tfi; \\\n"
            )
        })
        .unwrap_or_default();
    // Rejects doomed focused commands before queueing via `scripts/focused_admission.py` in
    // `gate_checkout` (matching `make focused` in a SeedDesk worktree); older checkouts without the
    // script skip it.
    let admission_here = gate_checkout
        .and_then(Path::to_str)
        .map(|checkout| {
            let admission = recipe_word(&format!("{checkout}/scripts/focused_admission.py"));
            let checkout = recipe_word(checkout);
            format!(
                "\t\tif [ -f {admission} ]; then \\\n\
                 \t\t\t/usr/bin/python3 -I -B {admission} --root {checkout} \
                 $${{SEEDDESK_FOCUSED_EXPORT:+\"--export=$$SEEDDESK_FOCUSED_EXPORT\"}} -- \
                 \"$$SEEDDESK_FOCUSED_COMMAND\" || exit 1; \\\n\
                 \t\tfi; \\\n"
            )
        })
        .unwrap_or_default();
    // `make job` checks `gate_checkout` to confirm the ID is a build job before calling the broker.
    // If `gate_checkout` does not exist yet, `make gate-info` creates it—or `make footage-base`
    // when no worktrees are open because `gate-info` has nothing to report.
    let makes_it = if app_worktrees.is_empty() {
        "make footage-base"
    } else {
        "make gate-info"
    };
    let build_job_here = match gate_checkout.and_then(Path::to_str) {
        Some(checkout) => {
            let jobs = recipe_word(&format!("{checkout}/scripts/test_jobs.py"));
            let checkout = recipe_word(checkout);
            format!(
                "\t\tif [ ! -e {checkout}/.git ]; then \\\n\
                 \t\t\techo 'make job reads which jobs are builds in the checkout the build broker keeps \
                 at canonical; {makes_it} makes it first.' >&2; exit 2; \\\n\
                 \t\tfi; \\\n\
                 \t\t/usr/bin/python3 -I -B {jobs} --root {checkout} build-job \"$$ID\" || exit 2; \\\n"
            )
        }
        None => "\t\techo 'make job needs the checkout the build broker keeps at canonical.' >&2; \
                 exit 2; \\\n"
            .to_owned(),
    };
    let scene = recipe_word(&canonical_copy.join("scripts/scene.py").to_string_lossy());
    let scene_in = |checkout: &str| {
        format!(
            "exec /usr/bin/python3 -I -B {scene} --workspace . --checkout {checkout} \
             --script=\"$$SEEDDESK_SCENE_SCRIPT\" --name=\"$$SEEDDESK_SCENE_NAME\" \
             --take=\"$$SEEDDESK_SCENE_TAKE\" --verify=\"$$SEEDDESK_SCENE_VERIFY\""
        )
    };
    let scene_in_worktree = scene_in(&recipe_word(worktree_name));
    let scene_in_gate_checkout = gate_checkout
        .and_then(Path::to_str)
        .map(|checkout| {
            format!(
                "\tif [ \"$@\" = scene ]; then \\\n\
                 \t\t{}; \\\n\
                 \tfi; \\\n",
                scene_in(&recipe_word(checkout))
            )
        })
        .unwrap_or_default();
    // These need no worktree at all: a chat that changes nothing still runs
    // its diagnostics and records scenes in its gate checkout.
    let diagnostics = format!(
        "\tif [ \"$@\" = focused ]; then \\\n\
         {admission_here}\
         \t\tif [ -n \"$${{SEEDDESK_FOCUSED_EXPORT:-}}\" ]; then \\\n\
         \t\t\tSEEDDESK_FOCUSED_COMMAND=\"SEEDDESK_FOCUSED_EXPORT=$$SEEDDESK_FOCUSED_EXPORT $$SEEDDESK_FOCUSED_COMMAND\"; \\\n\
         \t\tfi; \\\n\
         \t\tif [ -n \"$$SEEDDESK_FOCUSED_INPUT_MANIFEST\" ]; then \\\n\
         \t\t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \\\n\
         \t\t\t\t\"$$SEEDDESK_FOCUSED_COMMAND\" --inputs \"$$SEEDDESK_FOCUSED_INPUT_MANIFEST\"; \\\n\
         \t\tfi; \\\n\
         \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \\\n\
         \t\t\t\"$$SEEDDESK_FOCUSED_COMMAND\"; \\\n\
         \tfi; \\\n\
         \tif [ \"$@\" = job ]; then \\\n\
         \t\tcase \"$${{ID:-}}\" in ''|*[!A-Za-z0-9._-]*) echo 'usage: make job ID=<build job>' >&2; exit 2 ;; esac; \\\n\
         \t\tif [ -n \"$${{ONLY:-}}$${{REPEAT:-}}\" ]; then echo 'Without a SeedDesk worktree, make job runs one build job once, without ONLY or REPEAT.' >&2; exit 2; fi; \\\n\
         {build_job_here}\
         \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \"make job ID=$$ID\"; \\\n\
         \tfi; \\\n\
         {scene_in_gate_checkout}\
         \tif [ \"$@\" = footage-base ]; then \\\n\
         \t\tcase \"$${{COMMIT:-}}\" in *[!0-9a-f]*) echo 'usage: make footage-base [COMMIT=<canonical commit>]' >&2; exit 2 ;; esac; \\\n\
         \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \\\n\
         \t\t\t\"make footage-base$${{COMMIT:+ COMMIT=$$COMMIT}}\"; \\\n\
         \tfi; \\\n"
    );
    let brokered = if app_worktrees.is_empty() {
        String::new()
    } else {
        format!(
            "\tif [ \"$@\" = check ]; then \\\n\
             \t\tcase \"$${{KEEP_GOING:-0}}\" in 0|1) ;; *) echo 'KEEP_GOING must be 0 or 1.' >&2; exit 2 ;; esac; \\\n\
             \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-build-client \\\n\
             \t\t\t$(if $(filter 1,$(GATE_FRESH)),--fresh) $(if $(filter 1,$(GATE_PROFILE)),--profile) $(if $(filter 1,$(KEEP_GOING)),--keep-going); \\\n\
             \tfi; \\\n\
             \tcase \"$@\" in \\\n\
             \t\tfmt|flake-gate-info|tree-check|third-party-notices) \\\n\
             \t\t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \"make $@\" ;; \\\n\
             \t\tlockfiles) \\\n\
             \t\t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \\\n\
             \t\t\t\t'make lockfiles$(if $(filter 1,$(CHECK)), CHECK=1)' ;; \\\n\
             \tesac; \\\n\
             \tif [ \"$@\" = flake-gate ]; then \\\n\
             \t\tcase \"$${{KEEP_GOING:-0}}\" in 0|1) ;; *) echo 'KEEP_GOING must be 0 or 1.' >&2; exit 2 ;; esac; \\\n\
             \t\texec \"$$SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT\" --seeddesk-mutator-flake-gate-client \\\n\
             \t\t\t$(if $(filter 1,$(KEEP_GOING)),--keep-going); \\\n\
             \tfi; \\\n\
             \tif [ \"$@\" = gate-info ]; then \\\n\
             {gate_info_here}\
             \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-focused-command-client \\\n\
             \t\t\t'make gate-info$(if $(filter json,$(GATE_INFO_FORMAT)), GATE_INFO_FORMAT=json)'; \\\n\
             \tfi; \\\n\
             \tif [ \"$@\" = test-vm ]; then \\\n\
             \t\tif [ \"$${{VM_KEEP_GOING:-0}}\" != 0 ]; then echo 'VM_KEEP_GOING requires an open SeedDesk worktree.' >&2; exit 2; fi; \\\n\
             \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-test-vm-client \\\n\
             \t\t\t\"$${{VM_MODE:-}}\" $${{VM_CASE:+\"$$VM_CASE\"}} \\\n\
             \t\t\t$${{VM_REPEAT:+\"VM_REPEAT=$$VM_REPEAT\"}} \\\n\
             \t\t\t$${{VM_REPEAT_FIRST:+\"VM_REPEAT_FIRST=$$VM_REPEAT_FIRST\"}} \\\n\
             \t\t\t$${{VM_PROFILE:+\"VM_PROFILE=$$VM_PROFILE\"}} \\\n\
             \t\t\t$${{VM_SEED:+\"VM_SEED=$$VM_SEED\"}} \\\n\
             \t\t\t$${{VM_REVISION:+\"VM_REVISION=$$VM_REVISION\"}}; \\\n\
             \tfi; \\\n\
             \tif [ \"$@\" = vm-build ]; then \\\n\
             \t\tcase \"$${{FAULT_TWINS:-}}\" in \\\n\
             \t\t\t'' | 0) ;; \\\n\
             \t\t\t1) SEEDDESK_VM_BUILD_FAULT_TWINS=1; export SEEDDESK_VM_BUILD_FAULT_TWINS ;; \\\n\
             \t\t\t*) echo 'FAULT_TWINS is 1 or unset.' >&2; exit 2 ;; \\\n\
             \t\tesac; \\\n\
             \t\texec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-vm-build-client; \\\n\
             \tfi; \\\n\
             \tif [ \"$@\" = test-all-profile ]; then \\\n\
             \t\tif [ \"$${{KEEP_GOING:-0}}\" != 0 ] || [ -n \"$$SEEDDESK_FULL_REPOSITORY_RECORDS_DIRECTORY\" ] || [ \"$${{VM_KEEP_GOING:-0}}\" != 0 ]; then echo 'Mutator Full Repository diagnostics do not take KEEP_GOING or retained records yet. Run from a host terminal.' >&2; exit 2; fi; \\\n\
             \t\tcase \"$${{PROFILE_MODE:-light}}\" in \\\n\
             \t\t\tlight) exec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-test-all-profile-client ;; \\\n\
             \t\t\theavy) exec \"$$SEEDDESK_MUTATOR_BUILD_CLIENT\" --seeddesk-mutator-test-all-profile-client heavy ;; \\\n\
             \t\t\t*) echo 'usage: make test-all-profile [PROFILE_MODE=light|heavy]' >&2; exit 2 ;; \\\n\
             \t\tesac; \\\n\
             \tfi; \\\n"
        )
    };
    format!(
        "# The SeedDesk Mutator generated this file. Every goal runs in this chat's\n\
         # SeedDesk worktree, ./{worktree_name}, once the chat has opened it.\n\
         .DEFAULT_GOAL := default\n\
         # A focused command line is handed on as written: make expands a variable\n\
         # it exports, so CMD is never exported, and its text travels unexpanded.\n\
         unexport CMD\n\
         %: export SEEDDESK_FOCUSED_COMMAND = $(value CMD)\n\
         unexport INPUTS\n\
         %: export SEEDDESK_FOCUSED_INPUT_MANIFEST = $(value INPUTS)\n\
         # Only a focused command has a result folder, only make scene a script.\n\
         focused: export SEEDDESK_FOCUSED_EXPORT = $(value EXPORT)\n\
         scene: export SEEDDESK_SCENE_SCRIPT = $(value SCRIPT)\n\
         scene: export SEEDDESK_SCENE_NAME = $(value NAME)\n\
         scene: export SEEDDESK_SCENE_TAKE = $(value TAKE)\n\
         scene: export SEEDDESK_SCENE_VERIFY = $(value VERIFY)\n\
         ifeq ($(origin KEEP_GOING),environment)\n\
         KEEP_GOING := 0\n\
         endif\n\
         %: export KEEP_GOING := $(KEEP_GOING)\n\
         unexport RECORDS_DIRECTORY\n\
         %: export SEEDDESK_FULL_REPOSITORY_RECORDS_DIRECTORY = $(value RECORDS_DIRECTORY)\n\
         Makefile: ;\n\
         %:\n\
         \t@if [ -e {worktree_name}/.git ]; then \\\n\
         \t\tcase \"$@\" in \\\n\
         \t\t\tscene) {scene_in_worktree} ;; \\\n\
         \t\t\tfootage-base) echo 'This chat records from its own SeedDesk worktree; merge canonical there with git merge main-worktree/HEAD.' >&2; exit 2 ;; \\\n\
         \t\tesac; \\\n\
         \t\texec $(MAKE) --no-print-directory -C {worktree_name} $(filter-out default,$@); \\\n\
         \tfi; \\\n\
         {diagnostics}\
         {brokered}\
         \techo '{missing}' >&2; \\\n\
         \texit 2\n"
    )
}

fn write_generated_file(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("generated workspace file has no parent")?;
    let directory = open_owned_real_directory(parent, "generated workspace directory")?;
    let target = crate::pinned_directory_path(&directory).join(
        path.file_name()
            .context("generated workspace file has no name")?,
    );
    // Only inspect an ordinary file, and only as much as the generated content
    // could match. Links and special files are entries to replace, not inputs.
    if let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&target)
    {
        if file.metadata()?.is_file() {
            let mut existing = Vec::new();
            Read::by_ref(&mut file)
                .take(contents.len() as u64 + 1)
                .read_to_end(&mut existing)?;
            if existing == contents.as_bytes() {
                return Ok(());
            }
        }
    }
    let mut replacement = seeddesk_atomic_file::Replacing::create_exact(&target)
        .with_context(|| format!("stage the generated workspace file {}", path.display()))?;
    replacement.write_all(contents.as_bytes())?;
    replacement
        .commit()
        .with_context(|| format!("write the generated workspace file {}", path.display()))
}

impl ChatWorkspace {
    /// Creates the workspace directory under `identity` and opens its SeedDesk worktree if
    /// requested (at repair base for merge-manager repairs, or forked commit for duplicates/further
    /// chats).
    /// Selects lifetime storage identically to a deferred chat.
    pub fn create_workspace_with_identity(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
        base_branch: &str,
        base_oid: &str,
        worktree: Option<&crate::ChatWorktreeRecord>,
    ) -> Result<Self> {
        crate::validate_chat_identity(identity)?;
        let (canonical_root, common) = resolve_canonical_repository(canonical_root)?;
        let store = crate::ChatStore::open(&canonical_root)?;
        let (selected, placement_lock) =
            reserve_worktree_storage_directory(&canonical_root, &store)?;
        let storage = validated_worktree_storage_directory(&canonical_root, &common, &selected)?;
        let leaf = format!("chat-{chat_id}-{identity}");
        let directory = storage.join(&leaf);
        ensure!(
            fs::symlink_metadata(&directory).is_err(),
            "the new chat's directory {} already exists",
            directory.display()
        );
        // The real directory is now the reservation every later allocator
        // observes.
        create_or_verify_real_subdirectory(&storage, Path::new(&leaf), "Mutator chat workspace")?;
        seeddesk_workflow::worktree_storage::placement::reserve(
            &common, identity, &directory, None,
        )?;
        drop(placement_lock);
        seeddesk_workflow::worktree_storage::artifacts::activate_chat_storage(
            &common, &directory, identity,
        )?;
        Self::attach_or_materialize_directory(
            &canonical_root,
            chat_id,
            identity,
            &directory,
            &format!("mutator/{identity}/chat-{chat_id}"),
            base_branch,
            base_oid,
            worktree,
        )
    }

    /// Opens a stored workspace chat's directory and materializes any requested (not yet opened)
    /// prepared worktree before any provider can start.
    /// The first host to take up the chat opens the worktree and marks it opened; chats without one
    /// open as-is.
    pub fn open_stored_directory(
        store: &crate::ChatStore,
        project_root: &Path,
        header: &crate::ChatLogHeader,
    ) -> Result<Self> {
        let recorded = store
            .read_chat_worktrees(&header.uuid)
            .context("read which worktree this chat opened")?;
        let seeddesk = recorded.repository(SEEDDESK_REPOSITORY_NAME).cloned();
        let mut workspace = Self::attach_or_materialize_directory(
            project_root,
            header.chat,
            &header.uuid,
            &header.worktree,
            &header.branch,
            &header.base_branch,
            &header.base_oid,
            seeddesk.as_ref(),
        )?;
        if let Some(requested) = seeddesk.filter(|record| !record.opened) {
            store
                .write_chat_worktree(
                    &header.uuid,
                    &crate::ChatWorktreeRecord {
                        opened: true,
                        ..requested
                    },
                )
                .context("record the worktree this chat was prepared with as opened")?;
        }
        for opened in workspace.take_up_app_worktrees(&recorded) {
            store
                .write_chat_worktree(&header.uuid, &opened)
                .context("record the asset repository worktree this chat was prepared with")?;
        }
        Ok(workspace)
    }

    /// Take up any stored chat's workspace by its identity line, whichever
    /// layout the chat has: what a duplicate needs of its source.
    pub fn attach_stored(
        store: &crate::ChatStore,
        project_root: &Path,
        header: &crate::ChatLogHeader,
    ) -> Result<Self> {
        if header.worktrees_on_demand {
            Self::open_stored_directory(store, project_root, header)
        } else {
            Self::attach_or_recreate(
                project_root,
                &header.uuid,
                &header.worktree,
                &header.branch,
                &header.base_branch,
                &header.base_oid,
            )
        }
    }

    /// Builds initial worktree records (SeedDesk plus each app repository) before the chat is
    /// published, pinned to the unmoved commit each new worktree starts on.
    pub fn created_worktree_records(&self) -> Result<Vec<crate::ChatWorktreeRecord>> {
        let mut records = self
            .created_worktree_record()?
            .into_iter()
            .collect::<Vec<_>>();
        records.extend(self.created_app_worktree_records()?);
        Ok(records)
    }

    pub fn created_worktree_record(&self) -> Result<Option<crate::ChatWorktreeRecord>> {
        if self.layout != WorkspaceLayout::Workspace || !self.has_worktree() {
            return Ok(None);
        }
        let start = self.chat_git()?.head()?;
        Ok(Some(crate::ChatWorktreeRecord {
            repository: SEEDDESK_REPOSITORY_NAME.to_owned(),
            start_oid: start,
            base_branch: self.base_branch.clone(),
            base_oid: self.base_oid.clone(),
            opened: true,
        }))
    }

    /// Returns the chat's private Git directory path using the same per-chat naming as
    /// worktree-layout chats; asset-repository worktrees use the same name inside their clone's Git
    /// directory.
    pub(super) fn reserved_private_git_directory(
        common: &Path,
        directory: &Path,
    ) -> Result<PathBuf> {
        let leaf = directory
            .file_name()
            .context("a chat's workspace has no name")?;
        Ok(common.join("worktrees").join(leaf))
    }

    pub(super) fn reserve_private_git_directory(
        common: &Path,
        directory: &Path,
    ) -> Result<PathBuf> {
        let _administration =
            seeddesk_core::lock_diagnostics::git_worktree_administration_lock(common)?;
        let private = Self::reserved_private_git_directory(common, directory)?;
        let worktrees = create_or_verify_real_subdirectory(
            common,
            Path::new("worktrees"),
            "common linked-worktree directory",
        )?;
        ensure!(
            private.parent() == Some(worktrees.as_path()),
            "a chat's private Git directory must lie directly in the linked-worktree directory"
        );
        match fs::create_dir(&private) {
            Ok(()) => {
                let mut lock = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o644)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(private.join(RESERVED_LOCK_FILE))
                    .with_context(|| {
                        format!(
                            "keep the chat's private Git directory {}",
                            private.display()
                        )
                    })?;
                lock.write_all(RESERVED_LOCK_REASON.as_bytes())?;
                lock.sync_all()?;
                crate::sync_directory(&worktrees, "common linked-worktree directory")?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "create the chat's private Git directory {}",
                        private.display()
                    )
                })
            }
        }
        require_owned_real_directory(&private, "private Mutator Git directory")?;
        Ok(private)
    }

    /// The exact bytes of the three pointer files a workspace chat's worktree
    /// is attached by: the worktree's `.git`, and the private directory's
    /// `commondir` and `gitdir`.
    pub(super) fn workspace_pointers(
        private: &Path,
        worktree: &Path,
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            format!("gitdir: {}\n", private.display()).into_bytes(),
            b"../..\n".to_vec(),
            format!("{}\n", worktree.join(".git").display()).into_bytes(),
        )
    }

    /// Take up a workspace chat's directory, creating it when it is missing:
    /// on the chat's first start, or after archive cleanup removed it.
    ///
    /// `opened` is what the chat's worktree record says about its SeedDesk
    /// worktree: `None` when the chat never asked for one, otherwise the
    /// start, base branch and base, and whether that worktree was created. A
    /// worktree that was created and is gone is recreated from the chat's
    /// branch, as an archived chat's checkout is; a branch that is gone too is
    /// lost work, reported and never replaced from the base. A worktree the
    /// chat was prepared to open but never did is opened here, before any
    /// provider starts.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_or_materialize_directory(
        canonical_root: &Path,
        chat_id: u64,
        identity: &str,
        directory: &Path,
        branch: &str,
        base_branch: &str,
        base_oid: &str,
        opened: Option<&crate::ChatWorktreeRecord>,
    ) -> Result<Self> {
        let (canonical_root, common, storage) =
            Self::recorded_location(canonical_root, identity, directory, branch)?;
        let expected_leaf = format!("chat-{chat_id}-{identity}");
        if directory.file_name().and_then(|name| name.to_str()) != Some(expected_leaf.as_str())
            || branch != format!("mutator/{identity}/chat-{chat_id}")
        {
            return Err(
                anyhow::Error::new(ChatStartupRefusalReason::RecordDamaged).context(format!(
                "workspace chat {identity} does not name the directory assigned to its chat number"
            )),
            );
        }
        let directory = create_or_verify_real_subdirectory(
            &storage,
            Path::new(&expected_leaf),
            "Mutator chat workspace",
        )?;
        require_owned_real_directory(&directory, "Mutator chat workspace")?;
        Self::reserve_private_git_directory(&common, &directory)?;
        let unopened = Self::from_directory(
            canonical_root.clone(),
            common.clone(),
            identity.to_owned(),
            directory.clone(),
            branch.to_owned(),
            base_branch.to_owned(),
            base_oid.to_owned(),
            false,
        )?;
        unopened.write_workspace_files()?;
        let Some(record) = opened else {
            return Ok(unopened);
        };
        ensure!(
            record.repository == SEEDDESK_REPOSITORY_NAME,
            "this chat records a worktree in {}, which this Mutator cannot open",
            record.repository
        );
        let worktree = directory.join(SEEDDESK_REPOSITORY_NAME);
        if record.opened && !worktree.join(".git").exists() {
            // Archive cleanup removed the checkout while preserving user files and the branch, so
            // rebuild the worktree beside them.
            // Clear any interrupted cleanup folder beside (never inside) the directory; nothing
            // reclaims it while the chat is active.
            seeddesk_workflow::worktree_storage::removal::clear_retiring_folder(&directory)?;
            let branch_reference = format!("refs/heads/{branch}");
            if !checkout_git_status(
                &canonical_root,
                &["show-ref", "--verify", "--quiet", &branch_reference],
                "verify the workspace chat's branch",
            )? {
                return Err(
                    anyhow::Error::new(ChatStartupRefusalReason::BranchGone).context(format!(
                    "chat {identity} cannot restore its worktree because branch {branch} is gone"
                )),
                );
            }
            unopened.attach_worktree(None)?;
        } else if !record.opened {
            return unopened.open_worktree_at(
                &record.start_oid,
                &record.base_branch,
                &record.base_oid,
            );
        }
        let workspace = Self::from_directory(
            canonical_root,
            common,
            identity.to_owned(),
            directory,
            branch.to_owned(),
            record.base_branch.clone(),
            record.base_oid.clone(),
            true,
        )?;
        super::chat_branch::require_own_chat_head(
            &workspace.chat_git()?,
            SEEDDESK_REPOSITORY_NAME,
            identity,
            branch,
        )?;
        Ok(workspace)
    }

    /// Everything a workspace chat's directory derives, with or without its
    /// worktree. `worktree_open` is true only for a worktree attached to the
    /// chat's private Git directory, whose topology is then validated.
    #[allow(clippy::too_many_arguments)]
    pub fn from_directory(
        canonical_root: PathBuf,
        common_git_directory: PathBuf,
        identity: String,
        directory: PathBuf,
        branch: String,
        base_branch: String,
        base_oid: String,
        worktree_open: bool,
    ) -> Result<Self> {
        if !is_chat_identity(&identity) {
            bail!("{identity:?} does not name a Mutator chat");
        }
        create_or_verify_real_subdirectory(
            &canonical_root,
            Path::new("tests/vm/cache"),
            "shared immutable VM cache",
        )?;
        let path = directory.join(SEEDDESK_REPOSITORY_NAME);
        let private_git_directory =
            Self::reserved_private_git_directory(&common_git_directory, &directory)?;
        let private_git_directory =
            fs::canonicalize(&private_git_directory).with_context(|| {
                format!(
                    "resolve the chat's private Git directory {}",
                    private_git_directory.display()
                )
            })?;
        require_owned_real_directory(&private_git_directory, "private Mutator Git directory")?;
        let (worktree_git_pointer, common_directory_pointer, worktree_directory_pointer) =
            Self::workspace_pointers(&private_git_directory, &path);
        use seeddesk_workflow::worktree_storage::artifacts::{
            chat_payload_root, chat_store, ChatStoreKind,
        };
        let private_state_directory = chat_payload_root(&common_git_directory, &identity)?;
        let build_proof_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Proof)?.join(&identity);
        let vm_lab_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Lab)?.join(&identity);
        let vm_baseline_path =
            chat_store(&common_git_directory, &identity, ChatStoreKind::Baseline)?.join(&identity);
        let workspace = Self {
            identity,
            canonical_root,
            path,
            directory,
            layout: WorkspaceLayout::Workspace,
            worktree_open,
            common_git_directory,
            private_git_directory,
            private_state_directory,
            worktree_git_pointer,
            common_directory_pointer,
            worktree_directory_pointer,
            build_proof_path,
            vm_lab_path,
            vm_baseline_path,
            branch,
            base_branch,
            base_oid,
            app_worktrees: Vec::new(),
        };
        workspace.validate_git_topology()?;
        Ok(workspace)
    }

    /// Write the files the Mutator generates in a workspace chat's directory.
    /// They are written again at every start, so a chat always carries the
    /// current wording.
    pub fn write_workspace_files(&self) -> Result<()> {
        if self.layout != WorkspaceLayout::Workspace {
            return Ok(());
        }
        let store = crate::ChatStore::open(&self.canonical_root)?;
        match store.quarantine_state(&self.identity) {
            crate::store::QuarantineState::Absent => {}
            crate::store::QuarantineState::Quarantine(_)
            | crate::store::QuarantineState::Unreadable => {
                // Quarantine chats run inside their isolated per-chat cell, never in the ordinary
                // workspace directory, and must never receive ordinary Makefiles or asset-repo inputs.
                if let Ok(directory) =
                    open_owned_real_directory(&self.directory, "quarantine workspace")
                {
                    let _ = fs::remove_file(
                        crate::pinned_directory_path(&directory).join(WORKSPACE_MAKEFILE),
                    );
                }
                return Ok(());
            }
        }
        let copy =
            crate::canonical_source::current_canonical_source_path(&self.common_git_directory)?;
        let repositories = super::app_worktrees::asset_repository_locations()
            .map(|locations| {
                self.asset_repositories(&locations)
                    .iter()
                    .map(|repository| {
                        WorkspaceAssetRepository::of(
                            repository,
                            self.app_worktree(repository.name.as_str()).is_some(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        write_generated_file(
            &self.directory.join(WORKSPACE_INSTRUCTIONS_FILE),
            &workspace_instructions(&copy, &self.branch, SEEDDESK_REPOSITORY_NAME, &repositories),
        )?;
        let app_worktrees = self
            .app_worktrees
            .iter()
            .map(|worktree| worktree.repository.clone())
            .collect::<Vec<_>>();
        write_generated_file(
            &self.directory.join(WORKSPACE_MAKEFILE),
            &workspace_makefile(
                SEEDDESK_REPOSITORY_NAME,
                &app_worktrees,
                self.gate_checkout_path().as_deref(),
                &copy,
            ),
        )?;
        // What the agent's own tools are told about the asset repositories,
        // `make gate-info` among them, follows the worktrees it opened.
        self.write_asset_repository_host_input()?;
        Ok(())
    }

    /// Creates the chat branch at `start_oid`, checks it out at `<directory>/SeedDesk` with
    /// `(base_branch, base_oid)`, and returns immediately if already open (caller persists the
    /// worktree record).
    /// Retries finish an interrupted opening's own pristine checkout/branch, but refuse rather than
    /// overwrite an unrecognized `SeedDesk` directory or branch.
    pub fn open_worktree_at(
        &self,
        start_oid: &str,
        base_branch: &str,
        base_oid: &str,
    ) -> Result<Self> {
        ensure!(
            self.layout == WorkspaceLayout::Workspace,
            "this chat's directory is its worktree; it has nothing more to open"
        );
        let store = crate::ChatStore::open(&self.canonical_root)?;
        if let Some(reason) = crate::coordination::quarantine_refusal(&store, &self.identity) {
            bail!(reason);
        }
        if self.worktree_open {
            return Ok(self.clone());
        }
        let start = existing_commit(&self.canonical_root, start_oid)?
            .with_context(|| format!("the repository holds no commit {start_oid} to start on"))?;
        let branch_reference = format!("refs/heads/{}", self.branch);
        let existing_branch = existing_commit(&self.canonical_root, &branch_reference)?;
        if let Some(existing) = &existing_branch {
            ensure!(
                *existing == start,
                "the chat's branch {} already exists at {}, not at the commit this worktree \
                 starts on; it is left as it is",
                self.branch,
                short_oid(existing)
            );
        } else {
            let repository = self.agent_repository()?;
            if let Err(error) = retain_chat_branch_reflogs(&repository) {
                let _ = diagnostic_line(format!(
                    "mutator_chat_reflog_retention_failed chat={} error={error:#}\n",
                    self.identity
                ));
            }
            let message = format!("branch: Created from {start}");
            let output = super::git::branch_creation_output(
                &repository,
                &self.branch,
                repository.update_ref(&[
                    "--create-reflog",
                    "-m",
                    &message,
                    &branch_reference,
                    &start,
                    "",
                ]),
                "create the chat's branch",
            )?;
            ensure!(
                output.status.success(),
                "create the chat's branch {} failed with {}: {}",
                self.branch,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let pristine_retry = self.attach_worktree(Some(&start))?;
        let mut opened = Self::from_directory(
            self.canonical_root.clone(),
            self.common_git_directory.clone(),
            self.identity.clone(),
            self.directory.clone(),
            self.branch.clone(),
            base_branch.to_owned(),
            base_oid.to_owned(),
            true,
        )?;
        opened.app_worktrees = self.app_worktrees.clone();
        let head = opened.chat_git()?.head()?;
        ensure!(
            head == start,
            "the opened worktree stands on {head}, not on the commit it was opened at",
        );
        let _ = diagnostic_line(format!(
            "mutator_worktree_opened chat={} start={} base={} retry={pristine_retry}\n",
            self.identity, start, base_oid
        ));
        opened.inherit_canonical_build_if_eligible();
        opened.seed_managed_x_server_cache_if_available();
        Ok(opened)
    }

    /// Attaches `<directory>/SeedDesk` to the private Git dir on the chat's branch and checks it
    /// out.
    /// With `pristine_start`, accepts an interrupted earlier checkout only if still untouched on
    /// that commit, returning whether one was found.
    fn attach_worktree(&self, pristine_start: Option<&str>) -> Result<bool> {
        let private =
            Self::reserve_private_git_directory(&self.common_git_directory, &self.directory)?;
        ensure!(
            private == self.private_git_directory,
            "the chat's private Git directory moved"
        );
        attach_linked_worktree(
            &LinkedWorktree {
                private: &private,
                path: &self.path,
                branch: &self.branch,
                app: false,
            },
            pristine_start,
            true,
        )
    }
}

/// Parameters for manually attaching a linked worktree (private Git dir in `common`, checkout path,
/// and chat branch); shared identically by SeedDesk and asset-repository worktrees.
pub(super) struct LinkedWorktree<'a> {
    pub(super) private: &'a Path,
    pub(super) path: &'a Path,
    pub(super) branch: &'a str,
    /// An app repository's worktree, whose Git names SeedDesk's Git LFS
    /// filter while git-lfs is installed.
    pub(super) app: bool,
}

pub(super) const OPENING_SUFFIX: &str = ".opening";

/// Where worktrees of the chat whose directory is `directory` are opened
/// before they are moved into it.
pub(super) fn opening_folder_path(directory: &Path) -> Option<PathBuf> {
    let leaf = directory.file_name()?.to_str()?;
    Some(directory.with_file_name(format!("{leaf}{OPENING_SUFFIX}")))
}

#[cfg(test)]
pub(super) type OpeningHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// Runs with the staged worktree's final path after its checkout and
    /// before it is moved into the chat's directory.
    pub(super) static BEFORE_WORKTREE_MOVE: std::cell::RefCell<Option<OpeningHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Staged in sandbox-unwritable .opening because Git resolves fds back to paths; gitdir points to
/// final path from the start since rename preserves index inodes/mtimes.
pub(super) fn attach_linked_worktree(
    target: &LinkedWorktree<'_>,
    pristine_start: Option<&str>,
    check_out: bool,
) -> Result<bool> {
    let common = target
        .private
        .parent()
        .and_then(Path::parent)
        .context("private Git directory has no common directory")?;
    let _administration =
        seeddesk_core::lock_diagnostics::git_worktree_administration_lock(common)?;
    let private = target.private;
    let (dot_git, commondir, gitdir) = ChatWorkspace::workspace_pointers(private, target.path);
    let worktree = target.path;
    let directory = worktree
        .parent()
        .context("a chat's worktree has no chat directory")?;
    let name = worktree
        .file_name()
        .context("a chat's worktree has no name")?;
    let staging_path = opening_folder_path(directory).context("a chat's directory has no name")?;
    let storage = directory
        .parent()
        .context("a chat's directory has no storage folder")?;
    create_or_verify_real_subdirectory(
        storage,
        Path::new(
            staging_path
                .file_name()
                .context("the staging folder has no name")?,
        ),
        "worktree staging folder",
    )?;
    let chat = super::HeldDirectory::open(directory, "chat directory")?;
    let staging = super::HeldDirectory::open(&staging_path, "worktree staging folder")?;
    let staged = staging_path.join(name);
    let mut moved_in = false;
    match (chat.entry(name)?, staging.entry(name)?) {
        (Some(_), Some(_)) => bail!(
            "both {} and {} hold this worktree. Nothing was removed; move one of them away and \
             open the worktree again",
            worktree.display(),
            staged.display()
        ),
        (Some(_), None) => {
            chat.move_to(name, &staging, name)?;
            moved_in = true;
        }
        (None, _) => {}
    }
    let inspected = inspect_staged_worktree(&staged, worktree, &dot_git);
    let resumed = match inspected {
        Ok(resumed) => resumed,
        Err(error) => {
            if moved_in {
                staging.move_to(name, &chat, name).with_context(|| {
                    format!(
                        "{error:#}; it could not be put back from {}",
                        staged.display()
                    )
                })?;
            }
            return Err(error);
        }
    };
    let held_worktree = staging.child(name, super::Create::IfMissing)?;
    held_worktree.set_mode(0o755)?;
    for (path, contents) in [
        (private.join("commondir"), commondir.as_slice()),
        (private.join("gitdir"), gitdir.as_slice()),
        (
            private.join("HEAD"),
            format!("ref: refs/heads/{}\n", target.branch).as_bytes(),
        ),
        (staged.join(".git"), dot_git.as_slice()),
    ] {
        // These are generated Git pointers, not document saves through links.
        write_generated_file(&path, std::str::from_utf8(contents)?)?;
    }
    // The staged worktree, opened below the staging folder with the pointer
    // just written; its `gitdir` already names the final place.
    let git = ChatGitPlaces {
        common: common.to_path_buf(),
        private: private.to_path_buf(),
        worktree: staged.clone(),
        branch: target.branch.to_owned(),
        pointer: dot_git.clone(),
        lfs: target.app,
    }
    .open()?;
    if resumed {
        if let Some(start) = pristine_start {
            let head = git.head()?;
            ensure!(
                head == start,
                "an earlier opening of this worktree left it on {head}, not on {}",
                short_oid(start)
            );
        }
        // An index means the checkout itself finished; then anything in the
        // worktree is somebody's, and is kept.
        if (pristine_start.is_some() || !check_out) && private.join("index").exists() {
            let status = git.stdout(
                git.tree()
                    .status(&["--porcelain=v1", "--untracked-files=all"]),
                "verify the interrupted worktree is untouched",
            )?;
            ensure!(
                status.trim().is_empty(),
                "an earlier opening of this worktree left changes in it: {}",
                bounded_one_line(status.trim(), 512, "")
            );
        }
    }
    if check_out {
        let output = git.output(
            git.tree().reset(&["--hard", "--quiet"]),
            "check the chat's branch out in its worktree",
        )?;
        ensure!(
            output.status.success(),
            "check the chat's branch out in {} failed with {}: {}",
            worktree.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    drop(git);
    drop(held_worktree);
    #[cfg(test)]
    if let Some(hook) = BEFORE_WORKTREE_MOVE.with(|hook| hook.borrow_mut().take()) {
        hook(worktree);
    }
    if let Err(error) = staging.move_to(name, &chat, name) {
        if chat.entry(name)?.is_some() {
            bail!(
                "{} is in the way: remove it, then open the worktree again",
                worktree.display()
            );
        }
        return Err(error);
    }
    match fs::remove_file(private.join(RESERVED_LOCK_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("unlock the attached worktree"),
    }
    Ok(resumed)
}

/// Inspects `staged` for nothing, an empty folder, or an interrupted opening's worktree belonging
/// to this chat (returns `true` only for the last); `worktree` is the final destination path used
/// in error messages.
fn inspect_staged_worktree(staged: &Path, worktree: &Path, dot_git: &[u8]) -> Result<bool> {
    match fs::symlink_metadata(staged) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", staged.display())),
        Ok(metadata) => {
            ensure!(
                metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && std::os::unix::fs::MetadataExt::uid(&metadata) == unsafe { libc::geteuid() },
                "{} in this chat's workspace is not a directory; move it away and open \
                 the worktree again",
                worktree.display()
            );
            let pointer = staged.join(".git");
            if fs::symlink_metadata(&pointer).is_ok() {
                ensure!(
                    read_git_topology_file(&pointer, "worktree Git pointer")? == dot_git,
                    "{} in this chat's workspace is not this chat's worktree; move it away \
                     and open the worktree again",
                    worktree.display()
                );
                Ok(true)
            } else {
                ensure!(
                    fs::read_dir(staged)?.next().is_none(),
                    "{} in this chat's workspace already holds files and is not this chat's \
                     worktree. Nothing was removed; move them away and open the worktree again",
                    worktree.display()
                );
                Ok(false)
            }
        }
    }
}

/// Remove the staging folder beside the archived chat directory `directory`,
/// with any worktree an interrupted opening left in it.
pub fn remove_opening_folder(directory: &Path) -> Result<()> {
    let Some(path) = opening_folder_path(directory) else {
        return Ok(());
    };
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            seeddesk_workflow::worktree_storage::removal::make_tree_removable(&path)?;
            fs::remove_dir_all(&path)
                .with_context(|| format!("remove the archived staging folder {}", path.display()))
        }
        Ok(_) => fs::remove_file(&path)
            .with_context(|| format!("remove the archived staging folder {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

/// Whether a chat's recorded directory holds a worktree-layout checkout
/// rather than a workspace: the one fact a reader without the chat's header,
/// such as archive cleanup, needs to tell the two apart.
pub fn directory_is_worktree(directory: &Path) -> bool {
    fs::symlink_metadata(directory.join(".git")).is_ok_and(|metadata| metadata.is_file())
}

#[cfg(test)]
pub fn private_git_directory_is_reserved(private: &Path) -> bool {
    private.join(RESERVED_LOCK_FILE).is_file()
}
