#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

if [ "$(id -u)" -eq 0 ]; then
    echo "A VM lab bundle is built as the desktop account, never with sudo." >&2
    exit 1
fi

if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    echo "make vm-build is a Mutator diagnostic operation. Use make build for the canonical checkout." >&2
    exit 1
fi
DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
    echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
    exit 1
fi

# Broker-classified bundle scope (apps ID..., none for docs-only, or runtime); FAULT_TWINS=1 forces
# runtime regardless of range because only runtime builds include fault-instrumented twins.
HAND_OVER=runtime
case "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" in
    '')
        case "${FAULT_TWINS:-}" in
            '' | 0) ;;
            1)
                SEEDDESK_VM_BUILD_FAULT_TWINS=1
                export SEEDDESK_VM_BUILD_FAULT_TWINS
                ;;
            *)
                echo "FAULT_TWINS is 1 or unset." >&2
                exit 2
                ;;
        esac
        if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] || \
           [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] || \
           [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
            echo "A Mutator VM lab build requires its complete authenticated build broker environment." >&2
            exit 1
        fi
        exec "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-vm-build-client
        ;;
    1)
        if [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] || \
           [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
            echo "The internal Mutator build broker marker is inconsistent with an isolated VM lab build." >&2
            exit 1
        fi
        HAND_OVER=${SEEDDESK_VM_BUILD_HAND_OVER:-runtime}
        unset SEEDDESK_VM_BUILD_HAND_OVER
        case "$HAND_OVER" in
            runtime | none | apps | 'apps '?*) ;;
            *)
                echo "The broker declared \"$HAND_OVER\", which is none, runtime or apps with optional application identifiers." >&2
                exit 2
                ;;
        esac
        ;;
    *)
        echo "The internal Mutator build broker marker has an invalid value." >&2
        exit 1
        ;;
esac

if [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
    echo "A VM lab bundle must describe an exact clean commit. Commit the intended work first." >&2
    exit 1
fi

. "$ROOT/scripts/source-fingerprint.sh"
SOURCE_FINGERPRINT=$(seeddesk_source_fingerprint)

ARTIFACT_HANDOFF_SOCKET=${SEEDDESK_ARTIFACT_HANDOFF_SOCKET:-}
ARTIFACT_HANDOFF_CREDENTIAL=${SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL:-}
ARTIFACT_QUARANTINE=${SEEDDESK_ARTIFACT_QUARANTINE:-}
if [ -z "$ARTIFACT_HANDOFF_SOCKET" ] || [ -z "$ARTIFACT_HANDOFF_CREDENTIAL" ] || [ -z "$ARTIFACT_QUARANTINE" ]; then
    echo "The trusted VM lab artifact handoff is incomplete." >&2
    exit 1
fi
unset SEEDDESK_ARTIFACT_HANDOFF_SOCKET
unset SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL
unset SEEDDESK_ARTIFACT_QUARANTINE

BUILD_ID=$(git rev-parse --verify HEAD)
SEALED_KEEPER=
cleanup_sealed_artifacts() {
    if [ -n "$SEALED_KEEPER" ]; then
        kill "$SEALED_KEEPER" >/dev/null 2>&1 || true
        SEALED_KEEPER=
    fi
}
trap cleanup_sealed_artifacts 0

echo "Building a diagnostic VM bundle for exact revision $BUILD_ID."
echo "This operation performs no acceptance test and cannot enable Try or Merge."

# Reuse cached runtime components from the store and compile only the rest; opened asset-repo apps
# (SEEDDESK_VM_BUILD_REPOSITORY_APPS) are always built alongside and overlaid by the Mutator
# regardless of HAND_OVER.
case "$HAND_OVER" in
    none)
        echo "Nothing changed since this chat's copied canonical runtime but documentation; the Mutator carries that runtime over as this bundle."
        if [ -n "${SEEDDESK_VM_BUILD_REPOSITORY_APPS:-}" ]; then
            /usr/bin/python3 -I -B "$ROOT/scripts/test_job_gate.py" build --root "$ROOT" --hand-over none
        fi
        ;;
    *)
        /usr/bin/python3 -I -B "$ROOT/scripts/test_job_gate.py" build --root "$ROOT" --hand-over "$HAND_OVER"
        ;;
esac
case "$HAND_OVER" in
    apps | 'apps '*)
        echo "The Mutator composes the changed applications over this chat's copied canonical runtime; that bundle carries no fault-instrumented twins, which make vm-build FAULT_TWINS=1 builds."
        ;;
esac

# Setup helpers are separate from the runtime. Compile them here through
# SDScheduler and export the prepared fixtures back into this checkout.
/usr/bin/python3 -B "$ROOT/scripts/sdscheduler_client.py" run \
    --root "$ROOT" --kind build --label vm-lab-setup --history-key vm-lab-setup --clean \
    --export .artifacts/vm-lab-fixtures --export-dir "$ROOT" -- \
    /usr/bin/python3 -B tests/vm/vm_substrate.py prepare-fixtures

# A lab boots on this machine, so its guest image has to stand here, wherever
# the gates' own VM jobs ran. It takes half an hour once per guest environment.
/usr/bin/python3 -B "$ROOT/scripts/sdscheduler_client.py" run \
    --root "$ROOT" --kind vm --label vm-lab-image --clean --local-only -- \
    /usr/bin/python3 -B tests/vm/vm_substrate.py prepare-image

if [ "$HAND_OVER" = runtime ]; then
    SEALED_OUTPUT=$(printf '%s\n' "$ARTIFACT_HANDOFF_CREDENTIAL" | \
        python3 scripts/artifact-handoff.py client \
        --socket "$ARTIFACT_HANDOFF_SOCKET" \
        --credential-stdin)
    if [ -z "$SEALED_OUTPUT" ]; then
        echo "The VM lab artifact handoff returned no protected bundle." >&2
        exit 1
    fi
    set -f
    set -- $SEALED_OUTPUT
    set +f
    HANDOFF_PROTOCOL=$1
    shift
    for SEALED_PATH in "$@"; do
        case "$SEALED_PATH" in
            /proc/*/fd/*)
                SEALED_REMAINDER=${SEALED_PATH#/proc/}
                SEALED_PID=${SEALED_REMAINDER%%/*}
                SEALED_DESCRIPTOR=${SEALED_REMAINDER#*/fd/}
                case "$SEALED_PID:$SEALED_DESCRIPTOR" in
                    *[!0-9:]* | :* | *:) echo "The VM lab artifact handoff returned an unsafe descriptor path." >&2; exit 1 ;;
                esac
                if [ -z "$SEALED_KEEPER" ]; then
                    SEALED_KEEPER=$SEALED_PID
                elif [ "$SEALED_KEEPER" != "$SEALED_PID" ]; then
                    echo "The VM lab artifact handoff returned multiple keepers." >&2
                    exit 1
                fi
                ;;
            *) echo "The VM lab artifact handoff returned an unsafe descriptor path." >&2; exit 1 ;;
        esac
    done
    if [ "$HANDOFF_PROTOCOL:$#" != bundle-v2:1 ]; then
        echo "The VM lab artifact handoff returned an unsupported response." >&2
        exit 1
    fi
    kill "$SEALED_KEEPER" >/dev/null 2>&1 || true
    SEALED_KEEPER=
fi

if [ "$(seeddesk_source_fingerprint)" != "$SOURCE_FINGERPRINT" ] || \
   [ "$(git rev-parse --verify HEAD)" != "$BUILD_ID" ] || \
   [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
    echo "The worktree changed while its VM lab bundle was built; refusing the mixed result." >&2
    exit 1
fi

echo "Diagnostic VM bundle built for $BUILD_ID. It is not an accepted SeedDesk revision."
