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

# Authoritative job gate (scripts/test_job_gate.py): runs only Test Jobs made pending by changed
# files' tjm.json via the Test Worker Pool, skipping jobs proven for identical inputs; make check
# adds publishing/recording.

# Acceptance always runs as background work, even when its caller was a
# foreground launch or build. The scheduling class changes no requirement.
export SEEDDESK_RESOURCE_CLASS=background

# Diagnostic stage markers, when this checkout has them. A checkout that
# carries the gate without its optional observer must still gate rather than
# refuse to start; an absent marker leaves its interval unreported.
build_timing() { :; }
if [ -f "$ROOT/scripts/build-timing.sh" ]; then
    . "$ROOT/scripts/build-timing.sh"
fi

usage() {
    echo "usage: scripts/test-all.sh [--keep-going] [--full-repository [--vm-keep-going] [--records-directory DIR]] [--profile[=light|heavy]]" >&2
    exit 2
}

# --full-repository (used by make test-all-profile) runs every job once without reading/writing
# proofs or granting acceptance; --profile only sets observer verbosity and never alters gate
# behavior.
PROFILE_MODE=
FULL_REPOSITORY=
KEEP_GOING=
VM_KEEP_GOING=
RECORDS_DIRECTORY=
EXPECT_RECORDS_DIRECTORY=
for GATE_ARGUMENT in "$@"; do
    if [ -n "$EXPECT_RECORDS_DIRECTORY" ]; then
        RECORDS_DIRECTORY=$GATE_ARGUMENT
        [ -n "$RECORDS_DIRECTORY" ] || usage
        EXPECT_RECORDS_DIRECTORY=
        continue
    fi
    case "$GATE_ARGUMENT" in
        --full-repository)
            [ -z "$FULL_REPOSITORY" ] || usage
            FULL_REPOSITORY=1
            ;;
        --vm-keep-going)
            VM_KEEP_GOING=1
            ;;
        --keep-going)
            [ -z "$KEEP_GOING" ] || usage
            KEEP_GOING=1
            ;;
        --records-directory)
            [ -z "$RECORDS_DIRECTORY" ] || usage
            EXPECT_RECORDS_DIRECTORY=1
            ;;
        --records-directory=*)
            [ -z "$RECORDS_DIRECTORY" ] || usage
            RECORDS_DIRECTORY=${GATE_ARGUMENT#--records-directory=}
            [ -n "$RECORDS_DIRECTORY" ] || usage
            ;;
        --profile | --profile=light)
            [ -z "$PROFILE_MODE" ] || usage
            PROFILE_MODE=light
            ;;
        --profile=heavy)
            [ -z "$PROFILE_MODE" ] || usage
            PROFILE_MODE=heavy
            ;;
        *) usage ;;
    esac
done
[ -z "$EXPECT_RECORDS_DIRECTORY" ] || usage
[ -z "$RECORDS_DIRECTORY" ] || { [ -n "$KEEP_GOING" ] && [ -n "$FULL_REPOSITORY" ]; } || usage
[ -z "$VM_KEEP_GOING" ] || { [ -n "$KEEP_GOING" ] && [ -n "$FULL_REPOSITORY" ]; } || usage

# The acceptance gate is unprivileged: it builds and tests the desktop
# generation, which itself runs as the desktop user. `sudo make run` drops to
# that account before invoking this script.
if [ "$(id -u)" -eq 0 ]; then
    echo "The acceptance gate must run as the desktop account, never as root. Repair: run make test-all without sudo. Verify: id -u prints a non-zero UID" >&2
    exit 1
fi

if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
fi

# An undeclared linked worktree runs a private gate (scripts/check.sh, base via
# scripts/gate_plan.py): it runs needed Flake Gate checks before jobs and skips the canonical lock
# because it builds into its own target/.
PRIVATE_WORKTREE_GATE=
if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] && [ -z "${SEEDDESK_GATE_BASE_OID:-}" ] &&
    [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] &&
    [ "$(git -C "$ROOT" rev-parse --absolute-git-dir)" != \
      "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)" ]; then
    PRIVATE_WORKTREE_GATE=1
fi
# Set only across this script's mid-gate merge restart so the merged checkout runs newly owed Flake
# Gate checks (flake_gate.py ensure --merged-from) instead of refusing; unset immediately so jobs
# never inherit it.
MERGED_FROM=${SEEDDESK_GATE_MERGED_FROM:-}
unset SEEDDESK_GATE_MERGED_FROM
case "$MERGED_FROM" in
    '') ;;
    *[!0-9a-f]*)
        echo "SEEDDESK_GATE_MERGED_FROM names a commit id, not \"$MERGED_FROM\"." >&2
        exit 2
        ;;
    *)
        if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] || [ -z "${SEEDDESK_GATE_CANONICAL_REFRESH:-}" ]; then
            echo "SEEDDESK_GATE_MERGED_FROM is a chat's restarted gate's word to itself; this gate is not one." >&2
            exit 2
        fi
        ;;
esac
# make check's word that this gate may gate one commit alone, the clean
# commit it started on (scripts/check.sh). Only a linked worktree's own
# make check says it; any other caller naming it is refused.
case "${SEEDDESK_GATE_ACCEPTS_COMMIT:-}" in
    '') ;;
    *[!0-9a-f]*)
        echo "SEEDDESK_GATE_ACCEPTS_COMMIT names a commit id, not \"$SEEDDESK_GATE_ACCEPTS_COMMIT\"." >&2
        exit 2
        ;;
    *)
        if [ -z "$PRIVATE_WORKTREE_GATE" ]; then
            echo "SEEDDESK_GATE_ACCEPTS_COMMIT is a linked worktree's make check's word to its own gate; this gate is not one." >&2
            exit 2
        fi
        ;;
esac

# Resolve SEEDDESK_GATE_HISTORY_FILE once for authoritative gate environments (Mutator chat or merge
# manager) to record failed jobs and prioritize them on the next gate; skipped when undeclared.
if [ -n "${SEEDDESK_GATE_ENVIRONMENT:-}" ]; then
    if [ -z "${SEEDDESK_GATE_HISTORY_FILE:-}" ]; then
        GATE_COMMON_DIRECTORY=$(git -C "$ROOT" rev-parse --path-format=absolute \
            --git-common-dir 2>/dev/null) || GATE_COMMON_DIRECTORY=
        if [ -n "$GATE_COMMON_DIRECTORY" ]; then
            SEEDDESK_GATE_HISTORY_FILE="$GATE_COMMON_DIRECTORY/seeddesk/gate-failures.jsonl"
            export SEEDDESK_GATE_HISTORY_FILE
        fi
    fi
fi

# Run canonical_asset_repositories before the observer replaces this process so held clones/leases
# stay tied to the gate's PID (make check exports its prior acquisition).
if [ -f "$ROOT/scripts/canonical-asset-repositories.sh" ]; then
    . "$ROOT/scripts/canonical-asset-repositories.sh"
    canonical_asset_repositories "$ROOT"
fi


# Canonical and private-worktree gates configure the shared proof, runtime-component, and tree-check
# stores before tree_check; sandboxed gates (chat/merge-manager) rely on the sandbox caller to pass
# them or proofs are neither trusted nor saved.
if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] && [ -z "${SEEDDESK_GATE_BASE_OID:-}" ] &&
    [ -z "${SEEDDESK_PROOF_STORE:-}" ] && [ -z "$FULL_REPOSITORY" ]; then
    SEEDDESK_SHARED_STATE="$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/seeddesk"
    SEEDDESK_PROOF_STORE="$SEEDDESK_SHARED_STATE/proofs"
    export SEEDDESK_PROOF_STORE
    if [ -z "${SEEDDESK_TREE_CHECK_CACHE:-}" ]; then
        SEEDDESK_TREE_CHECK_CACHE="$SEEDDESK_SHARED_STATE/tree-check-cache"
        export SEEDDESK_TREE_CHECK_CACHE
    fi
    if [ -z "${SEEDDESK_COMPONENT_STORE:-}" ]; then
        SEEDDESK_COMPONENT_STORE="$SEEDDESK_SHARED_STATE/component-outputs"
        export SEEDDESK_COMPONENT_STORE
    fi
fi

# Where the tree check takes and keeps its passes (`scripts/tree_check_memo.py`):
# the non-authoritative tree-check memo cache (`SEEDDESK_TREE_CHECK_CACHE`).
TREE_CHECK_STORE=${SEEDDESK_TREE_CHECK_CACHE:-}
if [ -z "$TREE_CHECK_STORE" ] && [ -n "$FULL_REPOSITORY" ] &&
    [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] && [ -z "${SEEDDESK_GATE_BASE_OID:-}" ]; then
    TREE_CHECK_STORE="$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)/seeddesk/tree-check-cache"
fi
# A merge-manager validation names a worktree as a chat's gate does, and its
# base besides: the base decides which it is.
TREE_CHECK_BY="canonical's gate"
[ -z "$PRIVATE_WORKTREE_GATE" ] || TREE_CHECK_BY="a linked worktree's own gate"
[ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] || TREE_CHECK_BY="a chat's gate"
[ -z "${SEEDDESK_GATE_BASE_OID:-}" ] || TREE_CHECK_BY="a merge-manager validation"
[ -z "$FULL_REPOSITORY" ] || TREE_CHECK_BY="the Full Repository diagnostic"

# Validate tjm.json, TestJobDefinitions.json, and pre-build Clippy lints before building
# (--full-repository delegates to test_job_gate.TreeCheck); exit 3 means failures lie solely in
# unopened asset-repo clones.
tree_check() {
    TJM_STATUS=0
    if [ -n "$TREE_CHECK_STORE" ]; then
        set -- --kept "$TREE_CHECK_STORE" --kept-by "$TREE_CHECK_BY"
    else
        set --
    fi
    /usr/bin/python3 -I -B "$ROOT/scripts/test_jobs.py" --root "$ROOT" check "$@" || TJM_STATUS=$?
    # Check for private host details via scripts/private_terms_check.py (enabled by
    # ~/.config/seeddesk/private-terms.json or sandbox/merge-manager input); never cached in
    # tree-check memos because terms come from outside the tree.
    PRIVATE_STATUS=0
    /usr/bin/python3 -I -B "$ROOT/scripts/private_terms_check.py" --root "$ROOT" || PRIVATE_STATUS=$?
    if [ "$TJM_STATUS" -eq 3 ] && [ "$PRIVATE_STATUS" -eq 0 ]; then
        echo "The tree check above failed in asset repositories this chat did not open, so this gate stops before building anything; what it says after the problems is the repair. make tree-check repeats the check." >&2
        exit 1
    elif [ "$TJM_STATUS" -ne 0 ] || [ "$PRIVATE_STATUS" -ne 0 ]; then
        echo "The tree check above failed, so this gate stops before building anything. Repair what it lists: a mapping as \"Keep every file's tjm.json entry current\" in docs/agents/validation.md describes, a Clippy finding or a private term as its rule says; make tree-check repeats the check." >&2
        exit 1
    fi
}
# Measure tree_check duration for test_job_gate.GateTimes reporting only; unset any inherited
# SEEDDESK_GATE_TREE_CHECK and pass it solely to the job gate, not pre-gate steps like Flake Gate.
unset SEEDDESK_GATE_TREE_CHECK
TREE_CHECK_TIMES=
if [ -z "$FULL_REPOSITORY" ]; then
    TREE_CHECK_BEGAN=$(date +%s.%N)
    tree_check
    TREE_CHECK_TIMES="$TREE_CHECK_BEGAN $(date +%s.%N)"
fi

# Refuse early if a flake proof is outstanding; private worktree gates and mid-gate merge restarts
# run owed flake checks themselves after host checks instead, and --full-repository skips flake
# gating.
FLAKE_CHECK_DONE=${SEEDDESK_FLAKE_CHECK_DONE:-}
unset SEEDDESK_FLAKE_CHECK_DONE
if [ -z "$FULL_REPOSITORY" ] && [ -z "$FLAKE_CHECK_DONE" ] && [ -z "$MERGED_FROM" ] && [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}${SEEDDESK_GATE_BASE_OID:-}" ]; then
    /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" check
fi

# Acquire the exclusive canonical operation lock when gating the canonical checkout directly (since
# it writes canonical target/); make check/launch/landing already hold it, and worktree gates build
# into their own target/.
if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ] && [ -z "$PRIVATE_WORKTREE_GATE" ] &&
    [ -z "${SEEDDESK_CANONICAL_OPERATION_LOCK_HELD:-}" ] &&
    [ -z "${SEEDDESK_TEST_ALL_CANONICAL_LOCK_HELD:-}" ]; then
    LOCK_CONTEXT="$ROOT/scripts/lock_context.py"
    GIT_COMMON_DIRECTORY=$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)
    CANONICAL_LOCK_DIRECTORY="$GIT_COMMON_DIRECTORY/seeddesk"
    mkdir -p "$CANONICAL_LOCK_DIRECTORY"
    CANONICAL_LOCK_PATH="$CANONICAL_LOCK_DIRECTORY/canonical-operation.lock"
    touch "$CANONICAL_LOCK_PATH"
    exec 9<>"$CANONICAL_LOCK_PATH"
    if python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose canonical_build --mode exclusive --nonblocking; then
        :
    else
        LOCK_STATUS=$?
        if [ "$LOCK_STATUS" -ne 75 ]; then
            exit "$LOCK_STATUS"
        fi
        CANONICAL_LOCK_CONTEXT=$(python3 "$LOCK_CONTEXT" describe --path "$CANONICAL_LOCK_PATH" || true)
        echo "Waiting for the exclusive canonical operation lock; another make build, make check or make test-all, a sudo make run launch, a merge-manager landing, or a build of the flake hunt holds it, and this gate continues automatically once it is released. Published acquisition context: ${CANONICAL_LOCK_CONTEXT:-unavailable}."
        python3 "$LOCK_CONTEXT" acquire-flock --fd 9 --purpose canonical_build --mode exclusive
    fi
    python3 "$LOCK_CONTEXT" clear-holders --path "$CANONICAL_LOCK_PATH"
    python3 "$LOCK_CONTEXT" publish-exclusive \
        --fd 9 \
        --purpose canonical_build \
        --provenance fork_inherited_process_tree_origin \
        --pid "$$"
    SEEDDESK_TEST_ALL_CANONICAL_LOCK_HELD=1
    export SEEDDESK_TEST_ALL_CANONICAL_LOCK_HELD
fi

if [ -n "$PROFILE_MODE" ]; then
    echo "Every job run keeps its own log, result and timings below .artifacts/test-jobs/runs/, so no separate profile is kept for this gate."
    if [ "$PROFILE_MODE" = heavy ]; then
        echo "Heavy Python call profiling does not apply to the job gate; run a Python job with make job ID=<job> to examine one."
    fi
fi

# A trusted caller may give this gate a one-shot capability for freezing the
# release output directory once the gate passed. Keep it in shell-only
# variables and remove it from the environment before any job can inherit it.
ARTIFACT_HANDOFF_SOCKET=${SEEDDESK_ARTIFACT_HANDOFF_SOCKET:-${SEEDDESK_APP_PREVIEW_HANDOFF_SOCKET:-}}
ARTIFACT_HANDOFF_CREDENTIAL=${SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL:-${SEEDDESK_APP_PREVIEW_HANDOFF_CREDENTIAL:-}}
ARTIFACT_QUARANTINE=${SEEDDESK_ARTIFACT_QUARANTINE:-${SEEDDESK_APP_PREVIEW_QUARANTINE:-}}
unset SEEDDESK_APP_PREVIEW_HANDOFF_SOCKET
unset SEEDDESK_APP_PREVIEW_HANDOFF_CREDENTIAL
unset SEEDDESK_APP_PREVIEW_QUARANTINE
unset SEEDDESK_ARTIFACT_HANDOFF_SOCKET
unset SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL
unset SEEDDESK_ARTIFACT_QUARANTINE
if [ -n "$ARTIFACT_HANDOFF_SOCKET$ARTIFACT_HANDOFF_CREDENTIAL$ARTIFACT_QUARANTINE" ] &&
    { [ -z "$ARTIFACT_HANDOFF_SOCKET" ] || [ -z "$ARTIFACT_HANDOFF_CREDENTIAL" ] || [ -z "$ARTIFACT_QUARANTINE" ]; }; then
    echo "The protected artifact handoff requires its socket, credential, and quarantine together." >&2
    exit 1
fi

# Default HAND_OVER=runtime for canonical-lock gates and isolated validations (chat/merge-manager),
# freezing complete release outputs for candidates, previews, landings, or launches.
HAND_OVER=
if [ -z "$FULL_REPOSITORY" ] &&
    { [ -n "${SEEDDESK_CANONICAL_OPERATION_LOCK_HELD:-}" ] ||
      [ "${SEEDDESK_ISOLATED_VALIDATION:-}" = 1 ] ||
      [ -n "$ARTIFACT_HANDOFF_SOCKET" ]; }; then
    HAND_OVER=runtime
fi
# Allow the build broker or merge manager to override HAND_OVER (none, apps [IDs], or runtime) based
# on range preview classification; unset SEEDDESK_GATE_HAND_OVER so jobs never inherit it.
DECLARED_HAND_OVER=${SEEDDESK_GATE_HAND_OVER:-}
unset SEEDDESK_GATE_HAND_OVER
# make check's commit (above) is for this gate's Flake Gate step and job gate
# alone, never for a job they run.
ACCEPTS_COMMIT=${SEEDDESK_GATE_ACCEPTS_COMMIT:-}
unset SEEDDESK_GATE_ACCEPTS_COMMIT
if [ -n "$DECLARED_HAND_OVER" ] && [ -z "$FULL_REPOSITORY" ]; then
    case "$DECLARED_HAND_OVER" in
        none) HAND_OVER= ;;
        runtime) HAND_OVER=runtime ;;
        apps | 'apps '?*) HAND_OVER=$DECLARED_HAND_OVER ;;
        *)
            echo "SEEDDESK_GATE_HAND_OVER names \"$DECLARED_HAND_OVER\", which is none, runtime or apps with optional application identifiers." >&2
            exit 2
            ;;
    esac
    if [ -n "$ARTIFACT_HANDOFF_SOCKET" ] && [ -z "$HAND_OVER" ]; then
        echo "The protected artifact handoff records a preview, but this gate's launcher asked it to hand over \"$DECLARED_HAND_OVER\"." >&2
        exit 1
    fi
fi
# When the broker requests deferred preview builds, hand over payloads only if pending jobs already
# built all of them; defaults to eager hand-over if either broker or script lacks support.
DEFER_RUNTIME=${SEEDDESK_GATE_DEFER_RUNTIME:-${SEEDDESK_GATE_DEFER_APP_PREVIEW:-}}
unset SEEDDESK_GATE_DEFER_APP_PREVIEW
unset SEEDDESK_GATE_DEFER_RUNTIME
case "$DEFER_RUNTIME" in
    '' | 1) ;;
    *)
        echo "SEEDDESK_GATE_DEFER_RUNTIME is 1 or unset." >&2
        exit 2
        ;;
esac
if [ -n "$DEFER_RUNTIME" ] && { [ -z "$HAND_OVER" ] || [ -z "$ARTIFACT_HANDOFF_SOCKET" ]; }; then
    echo "Only a gate that records its preview through the protected handoff can defer it." >&2
    exit 1
fi

# Fail fast before running jobs if config/host-requirements.json packages are missing, treating this
# as a host condition rather than a candidate failure hours later.
/usr/bin/python3 -I -B "$ROOT/scripts/host_requirements.py" --root "$ROOT" gate

# Pre-check backing filesystem space as a host condition (not candidate failure), scoping required
# space to named apps when HAND_OVER=apps* or full runtime+VM otherwise.
STORAGE_SCOPE=full
case "$HAND_OVER" in
    apps | 'apps '*) STORAGE_SCOPE=$HAND_OVER ;;
esac
/usr/bin/python3 -I -B "$ROOT/scripts/host_storage.py" check --root "$ROOT" \
    --scope "$STORAGE_SCOPE" --production "$ROOT/target"

# Private worktree gates run owed flake_gate.py checks after host checks (so incapable hosts exit 78
# before repeating) with observer vars unset so it reports as its own gate; make check refuses if
# changed.
if [ -z "$FULL_REPOSITORY" ] && [ -n "$PRIVATE_WORKTREE_GATE" ]; then
    env -u SEEDDESK_GATE_PROGRESS_DIRECTORY -u SEEDDESK_GATE_PROGRESS_PARENT -u SEEDDESK_GATE_PROGRESS_ATTEMPT \
        /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" ensure ${KEEP_GOING:+--keep-going} \
        ${ACCEPTS_COMMIT:+--accepts-commit "$ACCEPTS_COMMIT"}
fi
# After a mid-gate merge restart, run the 5 passing flake checks owed by the merge under
# SEEDDESK_FLAKE_ATTEMPT (after host checks, before jobs); unrelated outstanding flake proofs still
# exit 78.
if [ -z "$FULL_REPOSITORY" ] && [ -n "$MERGED_FROM" ]; then
    env -u SEEDDESK_GATE_PROGRESS_DIRECTORY -u SEEDDESK_GATE_PROGRESS_PARENT -u SEEDDESK_GATE_PROGRESS_ATTEMPT \
        SEEDDESK_FLAKE_ATTEMPT="${SEEDDESK_GATE_PROGRESS_ATTEMPT:-}" SEEDDESK_SDSCHEDULER_REQUEST_KIND=flake_gate \
        /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" ensure --merged-from "$MERGED_FROM" \
        ${KEEP_GOING:+--keep-going}
fi

# Select gate machinery (offered canonical copy in target/ if compatible, else branch's own) via
# scripts/gate_machinery.py, then unset the offer so jobs never see it while merge restarts
# re-evaluate.
MACHINERY_OFFER=${SEEDDESK_GATE_MACHINERY:-}
MACHINERY_OFFER_COMMIT=${SEEDDESK_GATE_MACHINERY_COMMIT:-}
MACHINERY=$(/usr/bin/python3 -I -B "$ROOT/scripts/gate_machinery.py" select --root "$ROOT")
unset SEEDDESK_GATE_MACHINERY
unset SEEDDESK_GATE_MACHINERY_COMMIT

set -- /usr/bin/python3 -I -B "$MACHINERY/scripts/test_job_gate.py" run --root "$ROOT"
if [ -n "$ACCEPTS_COMMIT" ]; then
    # A gate refuses, never diagnoses: it plans only make check's clean commit.
    set -- "$@" --accepts-commit "$ACCEPTS_COMMIT"
fi
if [ -n "$FULL_REPOSITORY" ]; then
    set -- "$@" --full-repository
    if [ "$MACHINERY" = "$ROOT" ]; then
        set -- "$@" --tree-check
        if [ -n "$TREE_CHECK_STORE" ]; then
            set -- "$@" --tree-check-store "$TREE_CHECK_STORE"
        fi
    else
        tree_check
    fi
fi
if [ -n "$KEEP_GOING" ]; then
    set -- "$@" --keep-going
    if [ -n "$VM_KEEP_GOING" ]; then
        set -- "$@" --vm-keep-going
    fi
    if [ -n "$RECORDS_DIRECTORY" ]; then
        set -- "$@" --records-directory "$RECORDS_DIRECTORY"
    fi
fi
HAND_OVER_RESULT=
if [ -n "$HAND_OVER" ]; then
    set -- "$@" --hand-over "$HAND_OVER"
fi
if [ -n "$DEFER_RUNTIME" ]; then
    HAND_OVER_RESULT=$(mktemp "${TMPDIR:-/tmp}/seeddesk-hand-over.XXXXXX")
    set -- "$@" --defer-runtime --hand-over-result "$HAND_OVER_RESULT"
fi
RESTART_RESULT=
if [ -n "${SEEDDESK_GATE_CANONICAL_REFRESH:-}" ] && [ -z "$FULL_REPOSITORY" ]; then
    RESTART_RESULT=$(mktemp "${TMPDIR:-/tmp}/seeddesk-gate-restart.XXXXXX")
    set -- "$@" --restart-result "$RESTART_RESULT"
fi
JOB_GATE_STATUS=0
if [ -n "$TREE_CHECK_TIMES" ]; then
    SEEDDESK_GATE_TREE_CHECK=$TREE_CHECK_TIMES "$@" || JOB_GATE_STATUS=$?
else
    "$@" || JOB_GATE_STATUS=$?
fi
if [ "$JOB_GATE_STATUS" -eq 4 ] && [ -z "$FULL_REPOSITORY" ]; then
    # Exit 4 means the broker merged canonical mid-gate: re-exec this shell so preflight/planning
    # use merged code, passing the one-shot handoff capability in env just across exec before the
    # new shell unsets it.
    if [ -n "$HAND_OVER_RESULT" ]; then
        rm -f "$HAND_OVER_RESULT"
    fi
    RESTART_STATUS=0
    PINNED_REPOSITORIES=$(/usr/bin/python3 -I -B "$MACHINERY/scripts/test_job_gate.py" restart \
        --root "$ROOT" --result "$RESTART_RESULT") || RESTART_STATUS=$?
    # The commit the gate went on from, which the receipt the planner just
    # validated names: the restarted shell makes the Flake Gate runs this
    # merge made owed (above).
    if [ "$RESTART_STATUS" -eq 0 ]; then
        GATE_STARTED=$(/usr/bin/python3 -I -B -c 'import json, sys; print(json.load(open(sys.argv[1]))["started"])' \
            "$RESTART_RESULT") || RESTART_STATUS=$?
    fi
    rm -f "$RESTART_RESULT"
    if [ "$RESTART_STATUS" -ne 0 ]; then
        exit "$RESTART_STATUS"
    fi
    export SEEDDESK_GATE_MERGED_FROM="$GATE_STARTED"
    if [ -n "$PINNED_REPOSITORIES" ]; then
        export SEEDDESK_APP_REPOSITORIES="$PINNED_REPOSITORIES"
    fi
    if [ -n "$ARTIFACT_HANDOFF_SOCKET" ]; then
        export SEEDDESK_ARTIFACT_HANDOFF_SOCKET="$ARTIFACT_HANDOFF_SOCKET"
        export SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL="$ARTIFACT_HANDOFF_CREDENTIAL"
        export SEEDDESK_ARTIFACT_QUARANTINE="$ARTIFACT_QUARANTINE"
    fi
    if [ -n "$DECLARED_HAND_OVER" ]; then
        export SEEDDESK_GATE_HAND_OVER="$DECLARED_HAND_OVER"
    fi
    if [ -n "$DEFER_RUNTIME" ]; then
        export SEEDDESK_GATE_DEFER_RUNTIME="$DEFER_RUNTIME"
    fi
    if [ -n "$MACHINERY_OFFER" ]; then
        export SEEDDESK_GATE_MACHINERY="$MACHINERY_OFFER"
        export SEEDDESK_GATE_MACHINERY_COMMIT="$MACHINERY_OFFER_COMMIT"
    fi
    set -- "$ROOT/scripts/test-all.sh"
    if [ -n "$KEEP_GOING" ]; then
        set -- "$@" --keep-going
    fi
    if [ -n "$PROFILE_MODE" ]; then
        set -- "$@" "--profile=$PROFILE_MODE"
    fi
    exec "$@"
fi
if [ -n "$RESTART_RESULT" ]; then
    rm -f "$RESTART_RESULT"
fi
if [ "$JOB_GATE_STATUS" -ne 0 ]; then
    if [ -n "$HAND_OVER_RESULT" ]; then
        rm -f "$HAND_OVER_RESULT"
    fi
    exit "$JOB_GATE_STATUS"
fi

if [ -n "$FULL_REPOSITORY" ]; then
    echo "The Full Repository diagnostic finished successfully; it accepts nothing."
    exit 0
fi

HANDED_OVER=runtime
if [ -n "$HAND_OVER_RESULT" ]; then
    HANDED_OVER=$(cat "$HAND_OVER_RESULT")
    rm -f "$HAND_OVER_RESULT"
    case "$HANDED_OVER" in
        runtime | apps | deferred) ;;
        *)
            echo "The job gate did not say whether it handed its preview over." >&2
            exit 1
            ;;
    esac
fi
if [ -n "$ARTIFACT_HANDOFF_SOCKET" ] && [ "$HANDED_OVER" = deferred ]; then
    # Some preview payloads are missing: record acceptance with the preview
    # still to build, which a Build preview press completes.
    printf '%s\n' "$ARTIFACT_HANDOFF_CREDENTIAL" | \
        python3 "$ROOT/scripts/artifact-handoff.py" client \
        --socket "$ARTIFACT_HANDOFF_SOCKET" \
        --credential-stdin --deferred
    ARTIFACT_HANDOFF_SOCKET=
    ARTIFACT_HANDOFF_CREDENTIAL=
    echo "This preview still needs payloads; a press on Build preview builds them before Try this version."
fi

if [ -n "$ARTIFACT_HANDOFF_SOCKET" ]; then
    # Freeze gate-built release outputs via artifact-handoff.py: the broker retains a sealed copy
    # via a keeper process fd (not needed by this gate), while a launch copies them into quarantine.
    SEALED_OUTPUT=$(printf '%s\n' "$ARTIFACT_HANDOFF_CREDENTIAL" | \
        python3 "$ROOT/scripts/artifact-handoff.py" client \
        --socket "$ARTIFACT_HANDOFF_SOCKET" \
        --credential-stdin)
    ARTIFACT_HANDOFF_SOCKET=
    ARTIFACT_HANDOFF_CREDENTIAL=
    if [ -n "$SEALED_OUTPUT" ]; then
        set -f
        # shellcheck disable=SC2086
        set -- $SEALED_OUTPUT
        set +f
        if [ "$#" -ne 2 ] || [ "$1" != bundle-v2 ]; then
            echo "The protected artifact handoff returned an unsupported response." >&2
            exit 1
        fi
        case "$2" in
            /proc/*/fd/*)
                SEALED_REMAINDER=${2#/proc/}
                SEALED_KEEPER=${SEALED_REMAINDER%%/*}
                case "$SEALED_KEEPER" in
                    '' | *[!0-9]*)
                        echo "The protected artifact handoff returned an unsafe descriptor path." >&2
                        exit 1
                        ;;
                esac
                kill "$SEALED_KEEPER" >/dev/null 2>&1 || true
                ;;
            *)
                echo "The protected artifact handoff returned an unsafe descriptor path." >&2
                exit 1
                ;;
        esac
    fi
    if [ "$HANDED_OVER" = runtime ]; then
        echo "The release outputs this gate built and tested are frozen for its caller."
    else
        echo "The application preview handover is recorded for this gate's caller."
    fi
fi

echo "All mandatory SeedDesk acceptance jobs for this revision passed"
