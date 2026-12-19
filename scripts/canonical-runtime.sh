#!/bin/sh
set -eu

# One definition of "the complete runtime for this commit, with no gate".
#
# Root `make build` always uses this pipeline. `sudo make run-fast` and
# Mutator's **Restart SeedDesk** use it when the canonical commit has no kept
# runtime to install. Every caller builds it as the
# desktop user, because nothing compiles as root; the privileged half of a
# restart only ever copies bytes that already exist. Having one script is what
# keeps these commands from drifting into different runtimes for the same commit.
#
# `scripts/build-vm-runtime.sh` deliberately stays on its own coordinator. It
# needs the fault-injection variant of the same binaries built beside the
# production ones, in parallel, in a separate Cargo target; a launch never
# wants that variant and must not pay for it. The set of production artifacts
# is the same, and `scripts/release-builds.py` names it.
#
# In the primary checkout a clean result is kept without granting acceptance
# or replacing a build already accepted for this commit, so the next launch
# or restart installs the kept runtime instead of compiling it again. Only
# a clean commit is kept: a dirty checkout has no commit those bytes belong to.
# Keeping is best effort for launches — a launch
# that cannot record its build still has a runtime to start — but required by
# public make build for a clean canonical result. The reason is printed
# where the person can read it. Linked worktrees only write their local outputs;
# they never retain a canonical build or create a Mutator acceptance proof.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
LOCK_CONTEXT="$ROOT/scripts/lock_context.py"

BUILD_ID=
REQUIRE_RETENTION=0
# A person's own build continuing past a known security advisory
# (ACCEPT_KNOWN_ADVISORIES=1 on make run-fast, handed on by scripts/run.sh).
# It reaches SDScheduler as its own request, which records no proof and keeps
# nothing in the runtime component store, and the setup controller's build;
# nothing else, and never through the environment.
ACCEPT_KNOWN_ADVISORIES_ARGUMENT=
# ACCEPT_UNREADABLE_AUDITS=1 travels exactly the same way, for a crate only an
# audit set that could not be read might vouch for.
ACCEPT_UNREADABLE_AUDITS_ARGUMENT=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --build-id)
            [ "$#" -ge 2 ] || {
                echo "--build-id needs the identity every artifact must answer with." >&2
                exit 2
            }
            BUILD_ID=$2
            [ -n "$BUILD_ID" ] || { echo "The build identity must not be empty." >&2; exit 2; }
            shift 2
            ;;
        --require-retention)
            REQUIRE_RETENTION=1
            shift
            ;;
        --accept-known-advisories)
            ACCEPT_KNOWN_ADVISORIES_ARGUMENT=--accept-known-advisories
            shift
            ;;
        --accept-unreadable-audits)
            ACCEPT_UNREADABLE_AUDITS_ARGUMENT=--accept-unreadable-audits
            shift
            ;;
        *)
            echo "usage: scripts/canonical-runtime.sh [--build-id BUILD_ID] [--require-retention] [--accept-known-advisories] [--accept-unreadable-audits]" >&2
            exit 2
            ;;
    esac
done

if [ -n "$BUILD_ID" ]; then
    case "${BUILD_ID%-dirty}" in
        '' | *[!0123456789abcdef]*)
            echo "The canonical runtime build identity is invalid." >&2
            exit 2
            ;;
    esac
fi

if [ "$(id -u)" -eq 0 ]; then
    echo "The canonical runtime is built by the desktop user, never by root." >&2
    exit 1
fi
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
fi

GIT_DIRECTORY=$(git rev-parse --absolute-git-dir)
GIT_COMMON_DIRECTORY=$(git rev-parse --path-format=absolute --git-common-dir)
RUNTIME_CANONICAL=0
if [ "$GIT_DIRECTORY" = "$GIT_COMMON_DIRECTORY" ] && [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    RUNTIME_CANONICAL=1
fi

# Canonical builds share the checkout with landings/launches and take the canonical lock unless
# SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 (e.g. `sudo make run-fast`) to prevent self-deadlock.
# Worktrees own only local outputs and never acquire or modify canonical state.
CANONICAL_LOCK_HELD=${SEEDDESK_CANONICAL_OPERATION_LOCK_HELD:-}
if [ "$RUNTIME_CANONICAL" = 1 ] && [ "$CANONICAL_LOCK_HELD" != 1 ]; then
    CANONICAL_LOCK_DIRECTORY="$GIT_COMMON_DIRECTORY/seeddesk"
    mkdir -p "$CANONICAL_LOCK_DIRECTORY"
    CANONICAL_LOCK_PATH="$CANONICAL_LOCK_DIRECTORY/canonical-operation.lock"
    CANONICAL_LOCK_PURPOSE=canonical_build
    touch "$CANONICAL_LOCK_PATH"
    exec 9<>"$CANONICAL_LOCK_PATH"
    if python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose "$CANONICAL_LOCK_PURPOSE" --mode exclusive --nonblocking; then
        :
    else
        LOCK_STATUS=$?
        if [ "$LOCK_STATUS" -ne 75 ]; then
            exit "$LOCK_STATUS"
        fi
        CANONICAL_LOCK_DETAIL=$(python3 "$LOCK_CONTEXT" describe --path "$CANONICAL_LOCK_PATH" || true)
        echo "Waiting for the canonical checkout; a build, a merge or a launch is using it, and this build continues automatically once that finishes. Published acquisition context: ${CANONICAL_LOCK_DETAIL:-unavailable}."
        python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose "$CANONICAL_LOCK_PURPOSE" --mode exclusive
    fi
    python3 "$LOCK_CONTEXT" clear-holders --path "$CANONICAL_LOCK_PATH"
    python3 "$LOCK_CONTEXT" publish-exclusive \
        --fd 9 \
        --purpose "$CANONICAL_LOCK_PURPOSE" \
        --provenance fork_inherited_process_tree_origin \
        --pid "$$"
    export SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1
fi

# A requested launch/restart must build even while background acceptance owns
# every CPU lease. App Makefiles and the X server inherit this scheduling class.
export SEEDDESK_RESOURCE_CLASS=foreground

# What the checkout stands at now. Only a clean commit has a commit its build
# belongs to, and the same pair is checked again after the build so a source
# change during it keeps nothing.
RUNTIME_HEAD=$(git rev-parse --verify 'HEAD^{commit}')
RUNTIME_CLEAN=1
[ -z "$(git status --porcelain=v1 --untracked-files=all)" ] || RUNTIME_CLEAN=0
DEFAULT_BUILD_ID=$RUNTIME_HEAD
[ "$RUNTIME_CLEAN" = 1 ] || DEFAULT_BUILD_ID="$DEFAULT_BUILD_ID-dirty"
if [ -z "$BUILD_ID" ]; then
    BUILD_ID=$DEFAULT_BUILD_ID
elif [ "$BUILD_ID" != "$DEFAULT_BUILD_ID" ]; then
    echo "Requested build identity $BUILD_ID does not match this checkout's current state ($DEFAULT_BUILD_ID)." >&2
    exit 1
fi

if [ -n "${SEEDDESK_JOB_ID:-}" ]; then
    echo "scripts/canonical-runtime.sh must not run recursively inside a scheduler job ($SEEDDESK_JOB_ID)." >&2
    exit 1
fi

echo "Compiling the complete SeedDesk runtime without tests or acceptance."
echo "Building the complete SeedDesk runtime through SDScheduler for build identity $BUILD_ID."
python3 -B - "$ROOT" "$RUNTIME_CLEAN" $ACCEPT_KNOWN_ADVISORIES_ARGUMENT $ACCEPT_UNREADABLE_AUDITS_ARGUMENT <<'PY'
import os
import subprocess
import sys

root, clean_flag, accepting = sys.argv[1], sys.argv[2], sys.argv[3:]
ensure = subprocess.run(
    [os.path.join(root, "scripts", "sdscheduler-ensure.sh"), "--repo", root],
    capture_output=True,
    text=True,
    check=False,
)
if ensure.stderr:
    sys.stderr.write(ensure.stderr)
if ensure.returncode != 0:
    raise SystemExit(ensure.returncode)

# The client asks the running service, never through this checkout's
# SDScheduler executable, whose command line may be newer or older.
build = [sys.executable, "-B", os.path.join(root, "scripts", "sdscheduler_client.py"),
         "build-runtime", "--root", root]
if clean_flag != "1":
    build.append("--dirty")
build.extend(accepting)
sys.stdout.flush()
raise SystemExit(subprocess.run(build, check=False).returncode)
PY

if [ "$RUNTIME_CANONICAL" != 1 ]; then
    echo "Runtime compiled in this worktree. No canonical state or acceptance proof was changed."
    exit 0
fi
if [ "$RUNTIME_CLEAN" -ne 1 ]; then
    echo "The checkout has uncommitted changes, so this runtime belongs to no commit and nothing is kept for it."
    exit 0
fi
if [ "$BUILD_ID" != "$RUNTIME_HEAD" ]; then
    echo "These artifacts answer with $BUILD_ID rather than the commit $RUNTIME_HEAD, so nothing is kept for that commit."
    exit 0
fi
if [ "$(git rev-parse --verify 'HEAD^{commit}')" != "$RUNTIME_HEAD" ] ||
    [ -n "$(git status --porcelain=v1 --untracked-files=all)" ]; then
    echo "The checkout changed while this runtime was built, so nothing is kept for $RUNTIME_HEAD."
    exit 0
fi

# Explicit setup selects this separate no-default-features recipe. Prepare it
# under the same canonical-operation lock, before a later sudo setup needs it.
if python3 -B scripts/maintenance_controller.py --root "$ROOT" prepare $ACCEPT_KNOWN_ADVISORIES_ARGUMENT $ACCEPT_UNREADABLE_AUDITS_ARGUMENT >/dev/null; then
    :
else
    SETUP_STATUS=$?
    echo "The setup controller could not be prepared ahead of time; explicit sudo setup will build it if needed." >&2
    [ "$REQUIRE_RETENTION" != 1 ] || exit "$SETUP_STATUS"
fi

echo "Keeping a complete runtime for commit $RUNTIME_HEAD without changing its acceptance."
if ./target/release/seeddesk-merge-manager \
    --repo "$ROOT" \
    retain-canonical-build \
    --expected-head "$RUNTIME_HEAD" \
    --release-directory "$ROOT/target/release" \
    --ungated; then
    :
else
    RETENTION_STATUS=$?
    echo "This runtime was built but could not be kept for $RUNTIME_HEAD; the next launch or restart at this commit builds it again." >&2
    # Launch and restart still have usable bytes when retention fails. Public
    # make build, however, promises a reusable clean canonical result.
    [ "$REQUIRE_RETENTION" != 1 ] || exit "$RETENTION_STATUS"
fi
