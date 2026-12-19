#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

# Pin the last published runtime snapshot via scripts/runtime_snapshots.py so concurrent builds
# cannot mutate release dirs mid-run; invoke /usr/bin/python3 by path because tests shadow python3.
if [ -z "${SEEDDESK_VM_RUNTIME+x}" ]; then
    exec /usr/bin/python3 -B "$ROOT/scripts/runtime_snapshots.py" pin -- \
        "$ROOT/scripts/run-vm-layer.sh" "$@"
fi
PINNED_RUNTIME=$SEEDDESK_VM_RUNTIME
unset SEEDDESK_VM_RUNTIME

MODES=
PRODUCTION_RELEASE_DIRECTORY=
FAULT_RELEASE_DIRECTORY=
# Every selected case, in the order given; the harness runs their union of
# prerequisite closures once, in declared order, in one guest.
DIAGNOSTIC_CASES=
KEEP_GOING=${SEEDDESK_VM_CASE_CHAIN_KEEP_GOING:-}
REPEAT=
REPEAT_FIRST=
REPETITION_PROFILE=
REPETITION_PROFILE_PLAN=
REPETITION_SEED=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --mode)
            [ "$#" -ge 2 ] || { echo "--mode requires a value" >&2; exit 2; }
            case "$2" in
                vkms | full | desktop | mutator) ;;
                *)
                    echo "VM mode must be one of: vkms, full, desktop, mutator." >&2
                    exit 2
                    ;;
            esac
            case " $MODES " in
                *" $2 "*)
                    echo "A VM validation attempt cannot name mode $2 twice." >&2
                    exit 2
                    ;;
            esac
            MODES="${MODES:+$MODES }$2"
            shift 2
            ;;
        --case)
            [ "$#" -ge 2 ] || { echo "--case requires a value" >&2; exit 2; }
            case "$2" in
                '' | *[!a-z0-9-]* | -* | *- | *--*)
                    echo "A VM diagnostic case must use lowercase letters, digits, and internal hyphens." >&2
                    exit 2
                    ;;
            esac
            if [ "${#2}" -gt 64 ]; then
                echo "A VM diagnostic case must be at most 64 characters." >&2
                exit 2
            fi
            case " $DIAGNOSTIC_CASES " in
                *" $2 "*)
                    echo "A VM attempt cannot select case $2 twice." >&2
                    exit 2
                    ;;
            esac
            DIAGNOSTIC_CASES="${DIAGNOSTIC_CASES:+$DIAGNOSTIC_CASES }$2"
            shift 2
            ;;
        --keep-going)
            KEEP_GOING=1
            shift
            ;;
        --repeat)
            [ "$#" -ge 2 ] || { echo "--repeat requires a value" >&2; exit 2; }
            case "$2" in
                '' | *[!0-9]* | 0*)
                    echo "A VM repetition count is a positive whole number." >&2
                    exit 2
                    ;;
            esac
            if [ "$2" -lt 1 ] || [ "$2" -gt 64 ]; then
                echo "A VM repetition count must be between 1 and 64." >&2
                exit 2
            fi
            REPEAT=$2
            shift 2
            ;;
        --repetition-first)
            [ "$#" -ge 2 ] || { echo "--repetition-first requires a value" >&2; exit 2; }
            case "$2" in
                '' | *[!0-9]* | 0*)
                    echo "A first repetition index is a positive whole number." >&2
                    exit 2
                    ;;
            esac
            if [ "$2" -lt 1 ] || [ "$2" -gt 64 ]; then
                echo "A first repetition index must be between 1 and 64." >&2
                exit 2
            fi
            REPEAT_FIRST=$2
            shift 2
            ;;
        --repetition-profile)
            [ "$#" -ge 2 ] || { echo "--repetition-profile requires a value" >&2; exit 2; }
            case "$2" in
                '' | *[!a-z0-9-]* | -* | *- | *--*)
                    echo "A VM machine profile uses lowercase letters, digits, and internal hyphens." >&2
                    exit 2
                    ;;
            esac
            REPETITION_PROFILE=$2
            shift 2
            ;;
        --repetition-seed)
            [ "$#" -ge 2 ] || { echo "--repetition-seed requires a value" >&2; exit 2; }
            case "$2" in
                '' | *[!0-9a-f]*)
                    echo "A VM repetition seed is lowercase hexadecimal." >&2
                    exit 2
                    ;;
            esac
            if [ "${#2}" -gt 64 ]; then
                echo "A VM repetition seed is at most 64 characters." >&2
                exit 2
            fi
            REPETITION_SEED=$2
            shift 2
            ;;
        --repetition-profile-plan)
            [ "$#" -ge 2 ] || { echo "--repetition-profile-plan requires a value" >&2; exit 2; }
            [ -n "$2" ] || { echo "--repetition-profile-plan requires profile:count groups" >&2; exit 2; }
            REPETITION_PROFILE_PLAN=$2
            shift 2
            ;;
        --production-release-directory)
            [ "$#" -ge 2 ] || { echo "--production-release-directory requires a value" >&2; exit 2; }
            PRODUCTION_RELEASE_DIRECTORY=$2
            shift 2
            ;;
        --fault-release-directory)
            [ "$#" -ge 2 ] || { echo "--fault-release-directory requires a value" >&2; exit 2; }
            FAULT_RELEASE_DIRECTORY=$2
            shift 2
            ;;
        *)
            echo "usage: scripts/run-vm-layer.sh --mode MODE [--mode MODE ...] --production-release-directory DIRECTORY --fault-release-directory DIRECTORY [--keep-going] [--case CASE [--case CASE ...] | --case CASE [--repeat COUNT] [--repetition-first INDEX] [--repetition-profile NAME | --repetition-profile-plan NAME:COUNT,...] [--repetition-seed HEX]]" >&2
            exit 2
            ;;
    esac
done

if [ -z "$MODES" ]; then
    echo "At least one VM mode is required." >&2
    exit 2
fi
if [ -z "$PRODUCTION_RELEASE_DIRECTORY" ] || [ -z "$FAULT_RELEASE_DIRECTORY" ]; then
    echo "Both normal and fault release directories are required." >&2
    exit 2
fi
if [ -z "$PINNED_RUNTIME" ]; then
    echo "No finished runtime was pinned for this run." >&2
    exit 1
fi
PRODUCTION_RELEASE_DIRECTORY=$PINNED_RUNTIME/production
FAULT_RELEASE_DIRECTORY=$PINNED_RUNTIME/fault
if [ -n "$DIAGNOSTIC_CASES" ]; then
    set -- $MODES
    if [ "$#" -ne 1 ]; then
        echo "A diagnostic case requires exactly one VM mode." >&2
        exit 2
    fi
fi
if [ -z "$REPEAT" ] && \
   [ -n "$REPEAT_FIRST$REPETITION_PROFILE$REPETITION_PROFILE_PLAN$REPETITION_SEED" ]; then
    echo "A repetition profile, seed, or first index needs --repeat." >&2
    exit 2
fi
if [ -n "$REPETITION_PROFILE" ] && [ -n "$REPETITION_PROFILE_PLAN" ]; then
    echo "--repetition-profile and --repetition-profile-plan are mutually exclusive." >&2
    exit 2
fi
if [ -n "$REPEAT" ] && [ -z "$DIAGNOSTIC_CASES" ]; then
    echo "Repeating a VM case requires the case to repeat: add --case." >&2
    exit 2
fi
if [ -n "$KEEP_GOING" ] && [ -n "$REPEAT" ]; then
    echo "--keep-going cannot be combined with --repeat." >&2
    exit 2
fi
if [ -n "$REPEAT" ]; then
    set -- $DIAGNOSTIC_CASES
    if [ "$#" -ne 1 ]; then
        echo "A VM repetition repeats exactly one case: select one --case." >&2
        exit 2
    fi
fi

set -- python3 tests/vm/vm_test.py \
    --compositor "$PRODUCTION_RELEASE_DIRECTORY/seeddesk" \
    --controller "$PRODUCTION_RELEASE_DIRECTORY/seeddeskctl" \
    --desktop "$PRODUCTION_RELEASE_DIRECTORY/seeddesk-desktop" \
    --renderer "$PRODUCTION_RELEASE_DIRECTORY/seeddesk-renderer" \
    --xwayland "$PRODUCTION_RELEASE_DIRECTORY/Xwayland" \
    --wayland-probe "$PRODUCTION_RELEASE_DIRECTORY/seeddesk_vm_wayland_probe" \
    --shutdown-probe "$PRODUCTION_RELEASE_DIRECTORY/seeddesk_vm_shutdown_probe" \
    --mutator-seed "$PRODUCTION_RELEASE_DIRECTORY/seeddesk_vm_mutator_seed" \
    --fault-compositor "$FAULT_RELEASE_DIRECTORY/seeddesk" \
    --fault-controller "$FAULT_RELEASE_DIRECTORY/seeddeskctl" \
    --fault-desktop "$FAULT_RELEASE_DIRECTORY/seeddesk-desktop" \
    --fault-renderer "$FAULT_RELEASE_DIRECTORY/seeddesk-renderer"
if [ -n "$KEEP_GOING" ]; then
    set -- "$@" --keep-going
fi
for MODE in $MODES; do
    set -- "$@" --mode "$MODE"
done
for DIAGNOSTIC_CASE in $DIAGNOSTIC_CASES; do
    set -- "$@" --case "$DIAGNOSTIC_CASE"
done
if [ -n "$REPEAT" ]; then
    set -- "$@" --repeat "$REPEAT"
fi
if [ -n "$REPEAT_FIRST" ]; then
    set -- "$@" --repetition-first "$REPEAT_FIRST"
fi
if [ -n "$REPETITION_PROFILE" ]; then
    set -- "$@" --repetition-profile "$REPETITION_PROFILE"
fi
if [ -n "$REPETITION_PROFILE_PLAN" ]; then
    set -- "$@" --repetition-profile-plan "$REPETITION_PROFILE_PLAN"
fi
if [ -n "$REPETITION_SEED" ]; then
    set -- "$@" --repetition-seed "$REPETITION_SEED"
fi

RUNTIME_DATA_ASSETS=$(/usr/bin/python3 -B "$ROOT/scripts/runtime_assets.py" names)
FOUND_APP_CATALOG=
for PRODUCTION_APPLICATION in "$PRODUCTION_RELEASE_DIRECTORY"/seeddesk-*; do
    if [ ! -f "$PRODUCTION_APPLICATION" ] || [ ! -x "$PRODUCTION_APPLICATION" ]; then
        continue
    fi
    APPLICATION_OUTPUT=${PRODUCTION_APPLICATION##*/}
    case " $RUNTIME_DATA_ASSETS " in
        *" $APPLICATION_OUTPUT "*) continue ;;
    esac
    if [ "$APPLICATION_OUTPUT" = seeddesk-desktop ] || [ "$APPLICATION_OUTPUT" = seeddesk-renderer ]; then
        continue
    fi
    APPLICATION_ID=${APPLICATION_OUTPUT#seeddesk-}
    FAULT_APPLICATION="$FAULT_RELEASE_DIRECTORY/$APPLICATION_OUTPUT"
    case "$APPLICATION_ID" in
        app-*)
            # Only app-catalog links fault instrumentation and uses the fault target; other
            # repository app payloads do not, so both VM bundles share their exact production bytes.
            if [ "$APPLICATION_ID" != app-catalog ]; then
                FAULT_APPLICATION=$PRODUCTION_APPLICATION
            fi
            ;;
    esac
    if [ ! -f "$FAULT_APPLICATION" ] || [ ! -x "$FAULT_APPLICATION" ]; then
        echo "The fault build omitted generation application $APPLICATION_ID." >&2
        exit 1
    fi
    if [ "$APPLICATION_ID" = app-catalog ]; then
        FOUND_APP_CATALOG=1
    fi
    set -- "$@" \
        --application "$APPLICATION_ID=$PRODUCTION_APPLICATION" \
        --fault-application "$APPLICATION_ID=$FAULT_APPLICATION"
done
if [ -z "$FOUND_APP_CATALOG" ]; then
    echo "The production build omitted seeddesk-app-catalog." >&2
    exit 1
fi
if [ ! -x "$PRODUCTION_RELEASE_DIRECTORY/Xwayland" ]; then
    echo "The release output omitted SeedDesk's own X server." >&2
    exit 1
fi

# Capability selection stays in the ordinary VM scenario graph; it reads
# config/test-capabilities.json and the selected recipe, reports each skipped
# case, and refuses an all-skipped chain. Observation keeps this executor.
exec "$@"
