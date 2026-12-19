#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
VM_SELECTION_DIRECTORY="$ROOT/.artifacts/focused-vm-selection"
VM_SELECTION_FILE="$VM_SELECTION_DIRECTORY/request"
VM_SELECTION_LOCK="$VM_SELECTION_DIRECTORY/lock"

case "${VM_MODE:-}" in
    vkms | full | desktop | mutator) ;;
    *)
        echo "usage: make test-vm VM_MODE=vkms|full|desktop|mutator [VM_KEEP_GOING=1] [VM_REVISION=local-commit] [VM_CASE=case-name [VM_REPEAT=count] [VM_REPEAT_FIRST=index] [VM_PROFILE=name] [VM_SEED=hex]]" >&2
        exit 2
        ;;
esac

# Outer invocation stages VM_SELECTION_FILE under an exclusive lock so new selectors work across an
# older running broker; a current broker's VM_CASE overrides it.
# Repetition and revision have no broker protocol and are always read from that staged file, then
# validated before building.
if [ "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" = 1 ] && [ -f "$VM_SELECTION_FILE" ]; then
    VM_SELECTION_LINES=$(wc -l <"$VM_SELECTION_FILE")
    if [ "$VM_SELECTION_LINES" -ne 7 ] && [ "$VM_SELECTION_LINES" -ne 8 ]; then
        echo "The focused VM case handoff is malformed." >&2
        exit 1
    fi
    VM_SELECTION_MODE=$(sed -n '1p' "$VM_SELECTION_FILE")
    VM_SELECTION_CASE=$(sed -n '2p' "$VM_SELECTION_FILE")
    if [ "$VM_SELECTION_MODE" != "$VM_MODE" ]; then
        echo "The focused VM case handoff names a different mode." >&2
        exit 1
    fi
    if [ -n "${VM_CASE+x}" ] && [ "$VM_CASE" != "$VM_SELECTION_CASE" ]; then
        echo "The focused VM case handoff names a different case." >&2
        exit 1
    fi
    VM_CASE=$VM_SELECTION_CASE
    VM_REPEAT=$(sed -n '3p' "$VM_SELECTION_FILE")
    VM_REPEAT_FIRST=$(sed -n '4p' "$VM_SELECTION_FILE")
    VM_PROFILE=$(sed -n '5p' "$VM_SELECTION_FILE")
    VM_SEED=$(sed -n '6p' "$VM_SELECTION_FILE")
    VM_REVISION=$(sed -n '7p' "$VM_SELECTION_FILE")
    VM_KEEP_GOING=$(sed -n '8p' "$VM_SELECTION_FILE")
fi
VM_CASE=${VM_CASE:-}
VM_REPEAT=${VM_REPEAT:-}
VM_REPEAT_FIRST=${VM_REPEAT_FIRST:-}
VM_PROFILE=${VM_PROFILE:-}
VM_SEED=${VM_SEED:-}
VM_REVISION=${VM_REVISION:-}
VM_KEEP_GOING=${VM_KEEP_GOING:-0}
case "$VM_KEEP_GOING" in
    0 | 1) ;;
    *)
        echo "VM_KEEP_GOING must be 0 or 1." >&2
        exit 2
        ;;
esac
if [ "$VM_KEEP_GOING" = 1 ] && [ -n "$VM_REPEAT" ]; then
    echo "VM_KEEP_GOING cannot be combined with VM_REPEAT." >&2
    exit 2
fi
case "$VM_CASE" in
    '' ) ;;
    *[!a-z0-9-]* | -* | *- | *--*)
        echo "VM_CASE must use lowercase letters, digits, and internal hyphens." >&2
        exit 2
        ;;
esac
if [ "${#VM_CASE}" -gt 64 ]; then
    echo "VM_CASE must be at most 64 characters." >&2
    exit 2
fi
for VM_COUNT_NAME in VM_REPEAT VM_REPEAT_FIRST; do
    eval "VM_COUNT_VALUE=\$$VM_COUNT_NAME"
    case "$VM_COUNT_VALUE" in
        '') continue ;;
        *[!0-9]* | 0*)
            echo "$VM_COUNT_NAME must be a whole number from 1 through 64." >&2
            exit 2
            ;;
    esac
    if [ "$VM_COUNT_VALUE" -lt 1 ] || [ "$VM_COUNT_VALUE" -gt 64 ]; then
        echo "$VM_COUNT_NAME must be a whole number from 1 through 64." >&2
        exit 2
    fi
done
case "$VM_PROFILE" in
    '' ) ;;
    *[!a-z0-9-]* | -* | *- | *--*)
        echo "VM_PROFILE must name a declared machine profile." >&2
        exit 2
        ;;
esac
case "$VM_SEED" in
    '' ) ;;
    *[!0-9a-f]*)
        echo "VM_SEED must be lowercase hexadecimal." >&2
        exit 2
        ;;
esac
if [ "${#VM_SEED}" -gt 64 ]; then
    echo "VM_SEED must be at most 64 characters." >&2
    exit 2
fi
if [ -z "$VM_REPEAT" ] && [ -n "$VM_REPEAT_FIRST$VM_PROFILE$VM_SEED" ]; then
    echo "VM_PROFILE, VM_SEED, and VM_REPEAT_FIRST need VM_REPEAT." >&2
    exit 2
fi
if [ -n "$VM_REPEAT" ] && [ -z "$VM_CASE" ]; then
    echo "VM_REPEAT needs the case to repeat: set VM_CASE." >&2
    exit 2
fi

if [ "$(id -u)" -eq 0 ]; then
    echo "A focused VM test runs as the desktop account, never with sudo." >&2
    exit 1
fi
if [ "${SEEDDESK_SDSCHEDULER_PLACED:-}" != 1 ]; then
    if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
        echo "make test-vm is a Mutator diagnostic operation. Run it inside a Mutator chat worktree." >&2
        exit 1
    fi
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
fi

# Resolve before staging: the wire carries one exact existing commit, never a
# mutable ref, a path to another checkout, or text interpreted by the shell.
if [ -n "$VM_REVISION" ]; then
    VM_REVISION=$(python3 -B "$ROOT/scripts/focused_vm_revision.py" resolve "$VM_REVISION")
fi

# The ordinary agent sandbox deliberately has no KVM device or shared slot
# lock. Delegate this one selected, non-accepting layer to the same trusted
# process that runs acceptance, then re-enter only with its active marker.
if [ "${SEEDDESK_SDSCHEDULER_PLACED:-}" != 1 ]; then
case "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" in
    '')
        if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] || \
           [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] || \
           [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
            echo "A focused Mutator VM test requires its complete authenticated build broker environment." >&2
            exit 1
        fi
        mkdir -p "$VM_SELECTION_DIRECTORY"
        exec 9>"$VM_SELECTION_LOCK"
        flock -x 9
        VM_SELECTION_TEMP=$(mktemp "$VM_SELECTION_DIRECTORY/request.XXXXXX")
        cleanup_vm_selection() {
            rm -f "$VM_SELECTION_FILE"
            if [ -n "${VM_SELECTION_TEMP:-}" ]; then
                rm -f "$VM_SELECTION_TEMP"
            fi
        }
        trap cleanup_vm_selection EXIT
        trap 'exit 129' HUP
        trap 'exit 130' INT
        trap 'exit 143' TERM
        printf '%s\n%s\n%s\n%s\n%s\n%s\n%s\n' "$VM_MODE" "$VM_CASE" \
            "$VM_REPEAT" "$VM_REPEAT_FIRST" "$VM_PROFILE" "$VM_SEED" "$VM_REVISION" \
            >"$VM_SELECTION_TEMP"
        if [ "$VM_KEEP_GOING" = 1 ]; then
            printf '%s\n' "$VM_KEEP_GOING" >>"$VM_SELECTION_TEMP"
        fi
        chmod 600 "$VM_SELECTION_TEMP"
        mv -f "$VM_SELECTION_TEMP" "$VM_SELECTION_FILE"
        VM_SELECTION_TEMP=
        set +e
        "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-test-vm-client "$VM_MODE"
        VM_CLIENT_STATUS=$?
        set -e
        exit "$VM_CLIENT_STATUS"
        ;;
    1)
        if [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] || \
           [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
            echo "The internal focused VM test marker is inconsistent with an isolated trusted run." >&2
            exit 1
        fi
        ;;
    *)
        echo "The internal focused VM test marker has an invalid value." >&2
        exit 1
        ;;
esac
fi

if [ -n "$VM_REVISION" ]; then
    export VM_MODE VM_CASE VM_REPEAT VM_REPEAT_FIRST VM_PROFILE VM_SEED VM_REVISION VM_KEEP_GOING
    exec python3 -B "$ROOT/scripts/focused_vm_revision.py" run "$VM_REVISION"
fi

# Submit to SDScheduler (for local or remote KVM runners) unless already inside an admitted
# SDScheduler job, forwarding component keys and checked-test envs via `focused_vm_runtime.py
# submit`.
if [ -z "${SEEDDESK_JOB_ID:-}" ] && [ -z "${SEEDDESK_SDSCHEDULER_PLACED:-}" ]; then
    export VM_MODE VM_CASE VM_REPEAT VM_REPEAT_FIRST VM_PROFILE VM_SEED VM_KEEP_GOING
    exec /usr/bin/python3 -B "$ROOT/scripts/focused_vm_runtime.py" submit
fi

. "$ROOT/scripts/source-fingerprint.sh"
SOURCE_FINGERPRINT=$(seeddesk_source_fingerprint)
BUILD_ID=$(git rev-parse --verify HEAD)
if [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
    BUILD_ID="$BUILD_ID-dirty"
fi

# Resolve case apps before compiling so invalid modes/cases fail fast and only declared closure apps
# build.
# Returns one app per line, or `COMPLETE` to build the full catalog when no case is selected or a
# case in the closure declares no apps.
FOCUSED_VM_APPLICATIONS=$(python3 tests/vm/vm_case_applications.py \
    --mode "$VM_MODE" --case "$VM_CASE")

echo "Preparing the runtime required by the focused $VM_MODE VM layer."
echo "This diagnostic runs no unrelated test or lint layer and cannot accept the revision or enable Try or Merge."
python3 scripts/focused_vm_runtime.py --mode "$VM_MODE" --case "$VM_CASE" "$BUILD_ID" "$FOCUSED_VM_APPLICATIONS"
# A selected case that runs the file-operations probe needs its checked test
# build, which the focused runtime above does not contain.
SEEDDESK_GATE_CARGO_JOBS=$(python3 -B "$ROOT/scripts/focused_vm_runtime.py" cargo-jobs-budget) \
    python3 -B "$ROOT/scripts/job_trace.py" run --name "file-operations probe build" -- \
    python3 -B tests/vm/vm_acceptance/file_ops_probe.py "$VM_MODE" "$VM_CASE"

if [ -n "$VM_REPEAT" ]; then
    echo "Starting the focused $VM_MODE VM diagnostic case $VM_CASE once for its prerequisites, then repeating it $VM_REPEAT times from one guest snapshot."
elif [ -n "$VM_CASE" ]; then
    echo "Starting the focused $VM_MODE VM diagnostic case $VM_CASE and its declared prerequisites."
else
    echo "Starting only the focused $VM_MODE VM layer."
fi
set -- ./scripts/run-vm-layer.sh \
    --mode "$VM_MODE" \
    --production-release-directory "$ROOT/target/release" \
    --fault-release-directory "$ROOT/.artifacts/fault-target/release"
if [ "$VM_KEEP_GOING" = 1 ]; then
    set -- "$@" --keep-going
fi
if [ -n "$VM_CASE" ]; then
    set -- "$@" --case "$VM_CASE"
fi
if [ -n "$VM_REPEAT" ]; then
    set -- "$@" --repeat "$VM_REPEAT"
fi
if [ -n "$VM_REPEAT_FIRST" ]; then
    set -- "$@" --repetition-first "$VM_REPEAT_FIRST"
fi
if [ -n "$VM_PROFILE" ]; then
    set -- "$@" --repetition-profile "$VM_PROFILE"
fi
if [ -n "$VM_SEED" ]; then
    set -- "$@" --repetition-seed "$VM_SEED"
fi
"$@"

if [ "$(seeddesk_source_fingerprint)" != "$SOURCE_FINGERPRINT" ]; then
    echo "The worktree changed while its focused VM layer ran; refusing the mixed result." >&2
    exit 1
fi

if [ -n "$VM_REPEAT" ]; then
    echo "The focused $VM_MODE VM diagnostic case $VM_CASE passed every one of its $VM_REPEAT repetitions. This was diagnostic only; the final clean commit still requires make check."
elif [ -n "$VM_CASE" ]; then
    echo "The focused $VM_MODE VM diagnostic case $VM_CASE passed. This was diagnostic only; the final clean commit still requires make check."
else
    echo "The focused $VM_MODE VM layer passed. This was diagnostic only; the final clean commit still requires make check."
fi
