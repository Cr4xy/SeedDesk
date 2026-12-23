#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

if [ "$#" -gt 1 ]; then
    echo "usage: scripts/test-all-profile.sh [light|heavy]" >&2
    exit 2
fi
PROFILE_MODE=${1:-light}
case "$PROFILE_MODE" in
    light | heavy) ;;
    *)
        echo "usage: scripts/test-all-profile.sh [light|heavy]" >&2
        exit 2
        ;;
esac

if [ "$(id -u)" -eq 0 ]; then
    echo "A run of every Test Job goes as the desktop account, never with sudo." >&2
    exit 1
fi

KEEP_GOING=${KEEP_GOING:-0}
RECORDS_DIRECTORY=${SEEDDESK_FULL_REPOSITORY_RECORDS_DIRECTORY:-${RECORDS_DIRECTORY:-}}
VM_KEEP_GOING=${VM_KEEP_GOING:-0}
case "$VM_KEEP_GOING" in
    0 | 1) ;;
    *) echo "VM_KEEP_GOING must be 0 or 1." >&2; exit 2 ;;
esac
if [ "$VM_KEEP_GOING" = 1 ] && [ "$KEEP_GOING" != 1 ]; then
    echo "VM_KEEP_GOING requires KEEP_GOING=1 for the Full Repository diagnostic." >&2
    exit 2
fi
case "$KEEP_GOING" in
    0 | 1) ;;
    *) echo "KEEP_GOING must be 0 or 1." >&2; exit 2 ;;
esac
if [ -n "$RECORDS_DIRECTORY" ] && [ "$KEEP_GOING" != 1 ]; then
    echo "RECORDS_DIRECTORY requires KEEP_GOING=1." >&2
    exit 2
fi

# Agent sandboxes block KVM; this authenticated diagnostic grants acceptance-level capability
# without producing an acceptance receipt, preview, VM-lab bundle, or substitute for make check.
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
        exit 1
    fi
    case "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" in
        '')
            if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] || \
               [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] || \
               [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
                echo "A Mutator test-all profile requires its complete authenticated build broker environment." >&2
                exit 1
            fi
            if [ -n "$RECORDS_DIRECTORY" ]; then
                echo "RECORDS_DIRECTORY is for a host terminal. In a Mutator chat KEEP_GOING=1 keeps every record in a new folder below .artifacts/test-jobs/full-repository/ in this worktree, which the run names." >&2
                exit 2
            fi
            set --
            if [ "$PROFILE_MODE" = heavy ]; then
                set -- heavy
            fi
            if [ "$KEEP_GOING" = 1 ]; then
                set -- "$@" --keep-going
            fi
            if [ "$VM_KEEP_GOING" = 1 ]; then
                set -- "$@" --vm-keep-going
            fi
            exec "$SEEDDESK_MUTATOR_BUILD_CLIENT" \
                --seeddesk-mutator-test-all-profile-client "$@"
            ;;
        1)
            if [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] || \
               [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
                echo "The internal test-all profile marker is inconsistent with an isolated trusted run." >&2
                exit 1
            fi
            ;;
        *)
            echo "The internal Mutator build broker marker has an invalid value." >&2
            exit 1
            ;;
    esac
elif [ -n "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE+x}${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
    echo "Mutator build-broker state was supplied outside a Mutator worktree." >&2
    exit 1
fi

echo "This diagnostic runs every Test Job once, ignoring proofs and writing none. It cannot accept the revision or enable Try or Merge."
build_timing() { :; }
if [ -f "$ROOT/scripts/build-timing.sh" ]; then
    . "$ROOT/scripts/build-timing.sh"
fi
# The diagnostic runs the same job runner and pool as make check, over every
# job whatever this checkout changed; its input may be dirty.
set -- ./scripts/test-all.sh --full-repository "--profile=$PROFILE_MODE"
if [ "$KEEP_GOING" = 1 ]; then
    set -- "$@" --keep-going
    if [ "$VM_KEEP_GOING" = 1 ]; then
        set -- "$@" --vm-keep-going
    fi
    if [ -n "$RECORDS_DIRECTORY" ]; then
        set -- "$@" --records-directory "$RECORDS_DIRECTORY"
    fi
fi
build_timing gate start
set +e
"$@"
PROFILE_STATUS=$?
set -e
if [ "$PROFILE_STATUS" -eq 0 ]; then
    build_timing gate succeeded
else
    build_timing gate failed
fi
exit "$PROFILE_STATUS"
