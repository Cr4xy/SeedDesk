#!/bin/sh
set -eu

# ACCEPT_KNOWN_ADVISORIES=1 is for make run-fast and make run alone: neither
# it nor the variable scripts/cargo.sh reads reaches a focused command from
# this environment (scripts/account.mk unexports both as well).
unset ACCEPT_KNOWN_ADVISORIES SEEDDESK_ACCEPT_KNOWN_ADVISORIES
# The same holds for ACCEPT_UNREADABLE_AUDITS=1 and its variable.
unset ACCEPT_UNREADABLE_AUDITS SEEDDESK_ACCEPT_UNREADABLE_AUDITS
# Nor does a dependency refusal here suggest it, whatever command started this
# (scripts/cargo.sh).
SEEDDESK_INVOKED_AS=gate
export SEEDDESK_INVOKED_AS

# In Mutator chats the broker runs this as a non-accepting diagnostic (bounded .artifacts/ evidence,
# VM failures in .artifacts/vm-failures/). EXPORT=.artifacts/footage/<take> returns whole on the
# local host (never a gate runner) via a leading SEEDDESK_FOCUSED_EXPORT= token.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

# The Makefile exports CMD's unexpanded text under this name; the build broker's
# focused router may also pass it as $1.
COMMAND=${SEEDDESK_FOCUSED_COMMAND:-${1:-}}
if [ -z "$(printf '%s' "$COMMAND" | tr -d ' \t\n')" ]; then
    echo "usage: make focused CMD='<command line>'" >&2
    echo "example: make focused CMD='./scripts/cargo.sh check -p seeddesk-mutator --all-targets'" >&2
    exit 2
fi

EXPORT=${SEEDDESK_FOCUSED_EXPORT:-}
case "$COMMAND" in
    "SEEDDESK_FOCUSED_EXPORT="*" "*)
        CARRIED=${COMMAND%% *}
        EXPORT=${CARRIED#SEEDDESK_FOCUSED_EXPORT=}
        COMMAND=${COMMAND#* }
        ;;
esac

if [ "$(id -u)" -eq 0 ]; then
    echo "A focused command runs as the desktop account, never with sudo." >&2
    exit 1
fi

# Fast-reject lines guaranteed to fail before queueing using only the command and tracked files
# (scripts/focused_admission.py); already-placed or local runs skip re-judgment.
refuse_inadmissible_line() {
    /usr/bin/python3 -I -B "$ROOT/scripts/focused_admission.py" --root "$ROOT" --export="$EXPORT" -- "$COMMAND"
}

if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ] && [ -z "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
    if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] || \
       [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] || \
       [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
        echo "A Mutator focused command requires its complete authenticated build broker environment." >&2
        exit 1
    fi
    refuse_inadmissible_line || exit 1
    LINE=$COMMAND
    if [ -n "$EXPORT" ]; then
        LINE="SEEDDESK_FOCUSED_EXPORT=$EXPORT $COMMAND"
    fi
    if [ -n "${SEEDDESK_FOCUSED_INPUT_MANIFEST:-}" ]; then
        exec "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-focused-command-client "$LINE" --inputs "$SEEDDESK_FOCUSED_INPUT_MANIFEST"
    fi
    exec "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-focused-command-client "$LINE"
fi

# Only a line this script submits to the pool brings a result back.
unset SEEDDESK_FOCUSED_EXPORT

if [ -n "${SEEDDESK_FOCUSED_INPUT_MANIFEST:-}" ]; then
    echo "Submit diagnostic input files from this chat's workspace, before the diagnostic starts. This requires the updated build broker; land the update and Restart SeedDesk." >&2
    exit 1
fi

DIAGNOSTIC_INPUTS=${SEEDDESK_DIAGNOSTIC_INPUTS:-}
DIAGNOSTIC_SCRATCH=${SEEDDESK_DIAGNOSTIC_SCRATCH:-}
if [ -n "$DIAGNOSTIC_INPUTS" ] || [ -n "$DIAGNOSTIC_SCRATCH" ]; then
    if [ -z "$DIAGNOSTIC_INPUTS" ] || [ -z "$DIAGNOSTIC_SCRATCH" ]; then
        echo "make focused: incomplete diagnostic inputs environment (both SEEDDESK_DIAGNOSTIC_INPUTS and SEEDDESK_DIAGNOSTIC_SCRATCH are required)." >&2
        exit 1
    fi
    if [ -L "$DIAGNOSTIC_INPUTS" ] || [ ! -d "$DIAGNOSTIC_INPUTS" ] || \
       [ -L "$DIAGNOSTIC_INPUTS/manifest.json" ] || [ ! -f "$DIAGNOSTIC_INPUTS/manifest.json" ]; then
        echo "make focused: diagnostic inputs directory '$DIAGNOSTIC_INPUTS' or its manifest.json is missing." >&2
        exit 1
    fi
    if [ -L "$DIAGNOSTIC_SCRATCH" ] || [ ! -d "$DIAGNOSTIC_SCRATCH" ] || [ ! -w "$DIAGNOSTIC_SCRATCH" ]; then
        echo "make focused: diagnostic scratch directory '$DIAGNOSTIC_SCRATCH' is missing or not writable." >&2
        exit 1
    fi
fi

case "$COMMAND" in
    *"scripts/test_job_gate.py"*|*"scripts/quick_check.py"*)
        exec /bin/sh -c "$COMMAND"
        ;;
esac

# Commands that submit their own pool requests (make job, make footage) must run unwrapped so each
# build uses its own admission peak and shared checkout cache rather than one ad-hoc request budget.
submits_its_own_requests() {
    case "$COMMAND" in
        "make footage "*) return 0 ;;
        "make job ID="*) [ -z "$EXPORT" ] && [ -z "$DIAGNOSTIC_INPUTS" ] || return 1 ;;
        *) return 1 ;;
    esac
    JOB=${COMMAND#"make job ID="}
    case "$JOB" in
        ''|*[!A-Za-z0-9._-]*) return 1 ;;
    esac
    /usr/bin/python3 -I -B "$ROOT/scripts/test_jobs.py" --root "$ROOT" build-job "$JOB" 2>/dev/null
}

if [ -z "${SEEDDESK_JOB_ID:-}" ] && [ -z "${SEEDDESK_SDSCHEDULER_PLACED:-}" ]; then
    refuse_inadmissible_line || exit 1
    if submits_its_own_requests; then
        # The recording request footage.py submits brings back the folder
        # EXPORT names, which it reads here.
        SEEDDESK_FOCUSED_EXPORT=$EXPORT
        export SEEDDESK_FOCUSED_EXPORT
        exec /bin/sh -c "$COMMAND"
    fi
    set -- --env "SEEDDESK_FOCUSED_EXPORT=$EXPORT"
    if [ -n "$EXPORT" ]; then
        set -- "$@" --export-result "$EXPORT"
    fi
    if [ -n "$DIAGNOSTIC_INPUTS" ]; then
        set -- "$@" --diagnostic-inputs "$DIAGNOSTIC_INPUTS"
    fi
    exec /usr/bin/python3 -B "$ROOT/scripts/sdscheduler_client.py" run \
        --root "$ROOT" --kind check --label focused --dirty --print-log --export-evidence "$@" \
        --shell-command "$COMMAND" -- /bin/sh -c "$COMMAND"
fi

exec /bin/sh -c "$COMMAND"
