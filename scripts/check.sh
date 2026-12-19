#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

# A gate never builds past a known security advisory: the person's
# ACCEPT_KNOWN_ADVISORIES=1 is for make run-fast and make run alone, and
# neither it nor the variable scripts/cargo.sh reads reaches anything this
# starts, however it was invoked (scripts/account.mk unexports both as well).
unset ACCEPT_KNOWN_ADVISORIES SEEDDESK_ACCEPT_KNOWN_ADVISORIES
# The same holds for ACCEPT_UNREADABLE_AUDITS=1 and its variable.
unset ACCEPT_UNREADABLE_AUDITS SEEDDESK_ACCEPT_UNREADABLE_AUDITS
# Nor does a dependency refusal here suggest it, whatever command started this
# (scripts/cargo.sh).
SEEDDESK_INVOKED_AS=gate
export SEEDDESK_INVOKED_AS

case "${GATE_FRESH:-0}" in
    0 | 1) ;;
    *) echo "GATE_FRESH must be 0 or 1." >&2; exit 2 ;;
esac
# GATE_PROFILE=1 is this same authoritative gate, observed: every job keeps its
# own timings below .artifacts/test-jobs/runs/ anyway, so it changes nothing
# the gate runs or grants.
case "${GATE_PROFILE:-0}" in
    0 | 1) ;;
    *) echo "GATE_PROFILE must be 0 or 1." >&2; exit 2 ;;
esac
case "${KEEP_GOING:-0}" in
    0 | 1) ;;
    *) echo "KEEP_GOING must be 0 or 1." >&2; exit 2 ;;
esac
GATE_ARGUMENTS=
if [ "${GATE_PROFILE:-0}" = 1 ]; then
    GATE_ARGUMENTS=--profile=light
fi
if [ "${KEEP_GOING:-0}" = 1 ]; then
    GATE_ARGUMENTS="${GATE_ARGUMENTS:+$GATE_ARGUMENTS }--keep-going"
fi

if [ "$(id -u)" -eq 0 ]; then
    echo "SeedDesk requires the exact workflow: make check, from the desktop account and without sudo. A desktop generation runs as the desktop user, so building one needs no privileges." >&2
    exit 1
fi

# Three gate modes: Mutator worktree (broker-run), primary canonical (exclusive lock + stages
# generation), and undeclared linked worktree (private target/, no canonical lock, runs Flake Gate
# first against merge-base).
# Validations declaring base or isolation without naming their worktree are refused rather than
# guessed.
PRIVATE_WORKTREE_GATE=
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
else
    GIT_DIRECTORY=$(git rev-parse --absolute-git-dir)
    GIT_COMMON_DIRECTORY=$(git rev-parse --path-format=absolute --git-common-dir)
    if [ "$GIT_DIRECTORY" != "$GIT_COMMON_DIRECTORY" ]; then
        if [ -n "${SEEDDESK_GATE_BASE_OID:-}" ] || [ "${SEEDDESK_ISOLATED_VALIDATION:-}" = 1 ]; then
            echo "A validation in a linked Git worktree names that worktree in SEEDDESK_MUTATOR_WORKTREE; refusing to guess what it may stage." >&2
            exit 1
        fi
        PRIVATE_WORKTREE_GATE=1
        # It gates an exact commit: nothing is asked or built for
        # uncommitted work, which no commit's gate could accept.
        /usr/bin/python3 -I -B "$ROOT/scripts/gate_readiness.py" \
            --root "$ROOT" \
            --require-clean-worktree-commit
    fi
fi

# Agent sandboxes can alter KVM device ACL visibility while the outer Mutator broker keeps exact
# host KVM access; delegate the fixed gate over the socket.
# The broker's re-entry carries SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE to prevent recursion.
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    case "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" in
        '')
            if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] || \
               [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] || \
               [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
                echo "A Mutator worktree build requires its complete authenticated build broker environment; refusing to run an unbrokered build." >&2
                exit 1
            fi
            # Each option is one typed property of the acceptance request;
            # the broker answers with the same validated GATE_FRESH and
            # GATE_PROFILE and KEEP_GOING for the make check it runs inside its sandbox.
            BUILD_CLIENT_OPTIONS=
            if [ "${GATE_FRESH:-0}" = 1 ]; then
                BUILD_CLIENT_OPTIONS=--fresh
            fi
            if [ "${GATE_PROFILE:-0}" = 1 ]; then
                BUILD_CLIENT_OPTIONS="${BUILD_CLIENT_OPTIONS:+$BUILD_CLIENT_OPTIONS }--profile"
            fi
            if [ "${KEEP_GOING:-0}" = 1 ]; then
                BUILD_CLIENT_OPTIONS="${BUILD_CLIENT_OPTIONS:+$BUILD_CLIENT_OPTIONS }--keep-going"
            fi
            # shellcheck disable=SC2086 # the fixed options above
            exec "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-build-client $BUILD_CLIENT_OPTIONS
            ;;
        1)
            if [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] || \
               [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
                echo "The internal Mutator build broker marker is inconsistent with an isolated trusted build." >&2
                exit 1
            fi
            ;;
        *)
            echo "The internal Mutator build broker marker has an invalid value." >&2
            exit 1
            ;;
    esac
fi

# Check proofs in the broker's execution environment, where device access and
# declared capability probes match the Flake Gate. The agent sandbox cannot
# determine that environment. Refuse before any build or acceptance work.
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" check
    export SEEDDESK_FLAKE_CHECK_DONE=1
fi

. "$ROOT/scripts/build-timing.sh"
. "$ROOT/scripts/source-fingerprint.sh"
LOCK_CONTEXT="$ROOT/scripts/lock_context.py"

if [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    # Linked-worktree private gates also load configured asset repositories (held for this shell) so
    # shared-crate changes are tested against downstream apps before landing.
    . "$ROOT/scripts/canonical-asset-repositories.sh"
    canonical_asset_repositories "$ROOT"
    # The shared stores its gate writes, named here as scripts/test-all.sh
    # would, so the Flake Gate check after the jobs reads the same proofs and
    # the tree check keeps its passes in the tree-check cache every gate uses.
    SEEDDESK_SHARED_STATE="$(git rev-parse --path-format=absolute --git-common-dir)/seeddesk"
    : "${SEEDDESK_PROOF_STORE:=$SEEDDESK_SHARED_STATE/proofs}"
    : "${SEEDDESK_TREE_CHECK_CACHE:=$SEEDDESK_SHARED_STATE/tree-check-cache}"
    : "${SEEDDESK_COMPONENT_STORE:=$SEEDDESK_SHARED_STATE/component-outputs}"
    export SEEDDESK_PROOF_STORE SEEDDESK_TREE_CHECK_CACHE SEEDDESK_COMPONENT_STORE
elif [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    # Outside Mutator, refresh the 6-day-stale crate standing table before taking the canonical lock
    # so downloads never block landings while jobs read it read-only.
    # Runs best-effort (|| true) so refresh failures do not abort the gate.
    /usr/bin/python3 -I -B "$ROOT/scripts/crate_standing.py" refresh-ahead || true
    GIT_COMMON_DIRECTORY=$(git rev-parse --git-common-dir)
    case "$GIT_COMMON_DIRECTORY" in
        /*) ;;
        *) GIT_COMMON_DIRECTORY="$ROOT/$GIT_COMMON_DIRECTORY" ;;
    esac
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
        CANONICAL_LOCK_CONTEXT=$(python3 "$LOCK_CONTEXT" describe --path "$CANONICAL_LOCK_PATH" || true)
        echo "Waiting for the exclusive canonical operation lock; another make build, make check or make test-all, a sudo make run launch, a merge-manager landing, or a build of the flake hunt holds it, and this gate continues automatically once it is released. Published acquisition context: ${CANONICAL_LOCK_CONTEXT:-unavailable}."
        python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose "$CANONICAL_LOCK_PURPOSE" --mode exclusive
    fi
    python3 "$LOCK_CONTEXT" clear-holders --path "$CANONICAL_LOCK_PATH"
    python3 "$LOCK_CONTEXT" publish-exclusive \
        --fd 9 \
        --purpose "$CANONICAL_LOCK_PURPOSE" \
        --provenance fork_inherited_process_tree_origin \
        --pid "$$"
    export SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1
    # The canonical gate tests every asset repository the person configured,
    # held for this script while it runs (scripts/canonical-asset-repositories.sh).
    # The runtime this gate stages is SeedDesk's either way.
    . "$ROOT/scripts/canonical-asset-repositories.sh"
    canonical_asset_repositories "$ROOT"
fi

require_exact_mutator_snapshot() {
    /usr/bin/python3 -I -B "$ROOT/scripts/gate_readiness.py" \
        --root "$ROOT" \
        --require-exact-mutator-snapshot
}
require_clean_worktree_commit() {
    /usr/bin/python3 -I -B "$ROOT/scripts/gate_readiness.py" \
        --root "$ROOT" \
        --require-clean-worktree-commit
}

BUILD_TIMING_STAGE=source_before
finish_build_timing() {
    BUILD_TIMING_STATUS=$?
    trap - 0
    if [ -n "$BUILD_TIMING_STAGE" ]; then
        build_timing "$BUILD_TIMING_STAGE" failed
    fi
    exit "$BUILD_TIMING_STATUS"
}
if [ -n "${SEEDDESK_BUILD_TIMING_ATTEMPT:-}" ]; then
    trap finish_build_timing 0
    trap 'build_timing "$BUILD_TIMING_STAGE" cancelled; exit 130' 2
    trap 'build_timing "$BUILD_TIMING_STAGE" cancelled; exit 143' 15
fi
build_timing source_before start

echo "Running the authoritative job gate for this exact revision."
WORKTREE_HEAD=''
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    require_exact_mutator_snapshot
    WORKTREE_HEAD=$(git rev-parse --verify HEAD)
    echo "Validating immutable Mutator workspace commit $WORKTREE_HEAD. This build cannot replace the canonical Super+W candidate."
elif [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    WORKTREE_HEAD=$(git rev-parse --verify HEAD)
    # A launcher that records this gate's verdict for one exact commit names
    # it, so the gate judges that commit or nothing: a checkout that moved
    # between the launcher's reading and this one is refused.
    if [ -n "${SEEDDESK_GATE_ACCEPTS_COMMIT:-}" ] && [ "$SEEDDESK_GATE_ACCEPTS_COMMIT" != "$WORKTREE_HEAD" ]; then
        echo "This gate was started for commit $SEEDDESK_GATE_ACCEPTS_COMMIT, but the worktree now stands on $WORKTREE_HEAD; refusing to judge a different commit." >&2
        exit 1
    fi
    echo "Gating commit $WORKTREE_HEAD in this linked worktree's private gate: it takes no canonical lock, so other worktrees' gates run beside it, and it stages nothing."
    # Export SEEDDESK_GATE_ACCEPTS_COMMIT so Flake Gate and job gate refuse if HEAD moves mid-run,
    # preventing skipped jobs or dirty diagnostics later hidden by reverting before closing checks.
    SEEDDESK_GATE_ACCEPTS_COMMIT=$WORKTREE_HEAD
    export SEEDDESK_GATE_ACCEPTS_COMMIT
fi
SOURCE_FINGERPRINT=$(seeddesk_source_fingerprint)

# Run the job gate asynchronously and `wait` so POSIX shell traps fire immediately (waiting on a
# foreground child defers traps and leaves the gate running after make check dies).
# Because `&` ignores SIGINT/SIGQUIT and binds stdin to /dev/null, the launcher restores ordinary
# signals and this shell's stdin.
JOB_GATE=
stop_job_gate() {
    trap '' 1 2 15
    kill -TERM "$JOB_GATE" 2>/dev/null || :
    wait "$JOB_GATE" 2>/dev/null || :
    build_timing "$BUILD_TIMING_STAGE" cancelled
    exit "$1"
}
run_job_gate() {
    if [ -e /dev/stdin ]; then exec 8<&0; else exec 8</dev/null; fi
    /usr/bin/python3 -I -B -c 'import os, signal, sys
for number in (signal.SIGINT, signal.SIGQUIT):
    signal.signal(number, signal.SIG_DFL)
os.execv(sys.argv[1], sys.argv[1:])' ./scripts/test-all.sh "$@" <&8 8<&- &
    JOB_GATE=$!
    exec 8<&-
    trap 'stop_job_gate 129' 1
    trap 'stop_job_gate 130' 2
    trap 'stop_job_gate 143' 15
    JOB_GATE_STATUS=0
    wait "$JOB_GATE" || JOB_GATE_STATUS=$?
    trap - 1 2 15
    if [ -n "${SEEDDESK_BUILD_TIMING_ATTEMPT:-}" ]; then
        trap 'build_timing "$BUILD_TIMING_STAGE" cancelled; exit 130' 2
        trap 'build_timing "$BUILD_TIMING_STAGE" cancelled; exit 143' 15
    fi
    return "$JOB_GATE_STATUS"
}

build_timing source_before succeeded
BUILD_TIMING_STAGE=gate
build_timing gate start
# shellcheck disable=SC2086 # GATE_ARGUMENTS is the one fixed option above
run_job_gate $GATE_ARGUMENTS
build_timing gate succeeded
BUILD_TIMING_STAGE=source_after
build_timing source_after start

# A chat gate's HEAD and source fingerprint may legitimately move mid-run only if the broker cleanly
# merged canonical/parent (SEEDDESK_GATE_CANONICAL_REFRESH in scripts/test_job_gate.py).
# Verified below via `test_job_gate.py merged` and clean-commit check; every other mid-gate change
# refuses.
ACCEPTED_HEAD=$WORKTREE_HEAD
if [ -n "$WORKTREE_HEAD" ]; then
    ACCEPTED_HEAD=$(git rev-parse --verify HEAD)
fi
if [ "$ACCEPTED_HEAD" = "$WORKTREE_HEAD" ]; then
    if [ "$(seeddesk_source_fingerprint)" != "$SOURCE_FINGERPRINT" ]; then
        echo "The checkout changed while its acceptance gate was running; refusing to publish artifacts from a mixed source state." >&2
        exit 1
    fi
elif [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    # No broker merges into a linked worktree's branch for its gate: a moved
    # HEAD is a commit this gate did not run for.
    echo "This linked worktree moved from $WORKTREE_HEAD to $ACCEPTED_HEAD while its gate was running; refusing to accept a commit the gate did not run for." >&2
    exit 1
elif ! /usr/bin/python3 -I -B "$ROOT/scripts/test_job_gate.py" merged --root "$ROOT" \
        --started "$WORKTREE_HEAD" --head "$ACCEPTED_HEAD"; then
    echo "The Mutator workspace changed while its acceptance gate was running; refusing to accept an incoherent candidate." >&2
    exit 1
fi

canonical_staging_deferred_on_fresh_host() {
    # On fresh hosts with the fixed spawner installed but no /var/lib/seeddesk/broker-launch-mode-v1
    # yet, defer Super+W staging so `make check` can retain the clean canonical build before first
    # `sudo make run-fast`.
    # Activated, damaged, or unverified hosts still run `seeddeskctl stage` to keep its checks and
    # refusals.
    /usr/bin/python3 -I -B -c '
import os, stat, subprocess, sys
spawner = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
try:
    info = os.lstat(spawner)
except OSError:
    sys.exit(1)
if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
    sys.exit(1)
try:
    reply = subprocess.run(
        [spawner, "--broker-launch-mode"],
        cwd="/",
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        timeout=5,
        check=False,
    )
except (OSError, subprocess.SubprocessError):
    sys.exit(1)
sys.exit(0 if reply.returncode == 0 and reply.stdout == b"missing\n" else 1)
'
}

CONTROLLER="$ROOT/target/release/seeddeskctl"
DESKTOP="$ROOT/target/release/seeddesk-desktop"
RENDERER="$ROOT/target/release/seeddesk-renderer"
CANONICAL_STAGED=yes
if [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    require_clean_worktree_commit
    # Its last word on flake proofs: a commit with a flake proof outstanding
    # is never accepted, however the Flake Gate step before the jobs ended
    # (a failed run of the same content elsewhere also clears its passes).
    /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" check --after-gate
elif [ -n "$WORKTREE_HEAD" ]; then
    require_exact_mutator_snapshot
else
    CANONICAL_HEAD=$(git rev-parse --verify 'HEAD^{commit}')
    # Acquire both release-build locks in `runtime_components.release_outputs_locked`'s exact order
    # through staging and retention.
    # Prevents concurrent VM runtime composition (e.g. flake hunts) from leaving temporary payload
    # links while retention copies outputs, which previously failed the gate after all jobs passed.
    RELEASE_LOCK_FD=6
    for RELEASE_LOCK in "$ROOT/.artifacts/fault-target/.seeddesk-release-build.lock" \
        "$ROOT/target/.seeddesk-release-build.lock"; do
        mkdir -p "${RELEASE_LOCK%/*}"
        touch "$RELEASE_LOCK"
        chmod 0600 "$RELEASE_LOCK"
        eval "exec $RELEASE_LOCK_FD<>\"\$RELEASE_LOCK\""
        if ! python3 "$LOCK_CONTEXT" acquire-flock --fd "$RELEASE_LOCK_FD" --purpose acceptance_build_lane --mode exclusive --nonblocking; then
            echo "Waiting for a release build or a VM job's runtime composition to finish with the release outputs; staging continues automatically once it is released."
            python3 "$LOCK_CONTEXT" acquire-flock --fd "$RELEASE_LOCK_FD" --purpose acceptance_build_lane --mode exclusive
        fi
        python3 "$LOCK_CONTEXT" publish-exclusive --fd "$RELEASE_LOCK_FD" --purpose acceptance_build_lane \
            --provenance fork_inherited_process_tree_origin --pid "$$"
        RELEASE_LOCK_FD=$((RELEASE_LOCK_FD + 1))
    done
    if canonical_staging_deferred_on_fresh_host; then
        CANONICAL_STAGED=no
        echo "SeedDesk account setup has not been completed on this host yet; skipping Super+W generation staging. Run sudo make run-fast to finish fixed host setup and start SeedDesk."
    else
        RUNTIME_APPLICATIONS=$(/usr/bin/python3 -B "$ROOT/scripts/runtime_snapshots.py" applications "$ROOT/target/release")
        set -- "$CONTROLLER" stage --desktop "$DESKTOP" --renderer "$RENDERER"
        for APPLICATION in "$ROOT"/target/release/seeddesk-*; do
            [ -f "$APPLICATION" ] && [ -x "$APPLICATION" ] || continue
            case " $RUNTIME_APPLICATIONS " in
                *" ${APPLICATION##*/} "*) ;;
                *) continue ;;
            esac
            ARTIFACT=${APPLICATION##*/seeddesk-}
            set -- "$@" --application "$ARTIFACT=$APPLICATION"
        done
        STAGE_OUTPUT=$("$@")
        printf '%s\n' "$STAGE_OUTPUT"
    fi
    # Only clean canonical HEAD builds are frozen into the commit-keyed proof store (under the
    # canonical lock) for new Mutator chats to inherit; dirty builds remain valid Super+W candidates
    # only.
    # Runtime components need no retention here because the gate stored each by job key on pass.
    CANONICAL_STATUS=$(git status --porcelain=v1 --untracked-files=all)
    if [ -z "$CANONICAL_STATUS" ]; then
        "$ROOT/target/release/seeddesk-merge-manager" \
            --repo "$ROOT" \
            retain-canonical-build \
            --expected-head "$CANONICAL_HEAD"
        if [ "$(seeddesk_source_fingerprint)" != "$SOURCE_FINGERPRINT" ]; then
            echo "The canonical checkout changed while its accepted build was retained; refusing to report a mixed canonical result." >&2
            exit 1
        fi
    else
        echo "Canonical source is not a clean commit; its staged generation cannot seed pristine Mutator chats."
    fi
fi

build_timing source_after succeeded
BUILD_TIMING_STAGE=

# Reaching here under `set -e` means the whole gate passed and the result was
# recorded/staged/proven; announce the pass without guessing which Mutator control the committed
# range is eligible for.
OFF='' FRAME='' TEXT='' LEAF=''
G1='' G2='' G3='' G4='' G5='' G6=''
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-dumb}" != dumb ]; then
    COLORS=8
    if command -v tput >/dev/null 2>&1; then
        COLORS=$(tput colors 2>/dev/null || echo 8)
    fi
    case "$COLORS" in
        '' | *[!0-9]*) COLORS=8 ;;
    esac

    OFF=$(printf '\033[0m')
    if [ "$COLORS" -ge 256 ]; then
        FRAME=$(printf '\033[38;5;28m')
        TEXT=$(printf '\033[1;38;5;231m')
        LEAF=$(printf '\033[38;5;114m')
        G1=$(printf '\033[1;38;5;157m')
        G2=$(printf '\033[1;38;5;120m')
        G3=$(printf '\033[1;38;5;84m')
        G4=$(printf '\033[1;38;5;46m')
        G5=$(printf '\033[1;38;5;40m')
        G6=$(printf '\033[1;38;5;34m')
    else
        FRAME=$(printf '\033[32m')
        TEXT=$(printf '\033[1m')
        LEAF=$(printf '\033[32m')
        G1=$(printf '\033[1;32m')
        G2=$G1 G3=$G1 G4=$G1 G5=$G1 G6=$G1
    fi
fi

cat <<EOF

${FRAME}╔══ SeedDesk ═════════════════════════════════════════════════════╗${OFF}
${FRAME}║${OFF}                                                                 ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G1}███████╗██╗   ██╗ ██████╗  ██████╗ ███████╗███████╗███████╗${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G2}██╔════╝██║   ██║██╔════╝ ██╔════╝ ██╔════╝██╔════╝██╔════╝${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G3}███████╗██║   ██║██║      ██║      █████╗  ███████╗███████╗${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G4}╚════██║██║   ██║██║      ██║      ██╔══╝  ╚════██║╚════██║${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G5}███████║╚██████╔╝╚██████╗ ╚██████╗ ███████╗███████║███████║${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}   ${G6}╚══════╝ ╚═════╝  ╚═════╝  ╚═════╝ ╚══════╝╚══════╝╚══════╝${OFF}   ${FRAME}║${OFF}
${FRAME}║${OFF}                                                                 ${FRAME}║${OFF}
${FRAME}║${OFF}              ${TEXT}every pending acceptance job passed${OFF}               ${FRAME}║${OFF}
${FRAME}║${OFF}               ${LEAF}an accepted revision has taken root${OFF}               ${FRAME}║${OFF}
${FRAME}║${OFF}                                                                 ${FRAME}║${OFF}
${FRAME}╚═════════════════════════════════════════════════════════════════╝${OFF}

EOF

if [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    echo "Revision $ACCEPTED_HEAD passed every pending acceptance job in this linked worktree's private gate."
    echo "Nothing was staged: canonical's Super+W candidate, its kept runtime and every running desktop are unchanged. Each passing job's proof is in the shared proof store, so no other gate runs it again for the same inputs."
elif [ -n "$WORKTREE_HEAD" ]; then
    echo "Mutator revision $ACCEPTED_HEAD passed every pending acceptance job."
    echo "Return to its chat for any available next action; the Mutator classifies the exact revision, and canonical Super+W staging was not changed."
elif [ "$CANONICAL_STAGED" = no ]; then
    echo "Revision accepted and kept in the canonical build store without staging a Super+W generation, because SeedDesk account setup has not been completed on this host yet."
    echo "Run sudo make run-fast to finish fixed host setup and start SeedDesk."
else
    echo "Revision accepted and staged as the canonical checkout candidate. The running desktop, if any, has not been changed."
    echo "Switch to SeedDesk and press Super+W to activate it."
fi
