#!/bin/sh
set -eu

# Builds the deferred release runtime for Try this version (via Build preview and the broker) using
# the same Test Worker Pool component jobs and component store keys as the gate, without running
# tests or writing proofs.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

if [ "$(id -u)" -eq 0 ]; then
    echo "A preview is built as the desktop account, never with sudo." >&2
    exit 1
fi

if [ "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" != 1 ] || \
   [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] || \
   [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
    echo "A preview is built by a press on Build preview in the Mutator window, through the chat's build broker; nothing else starts it." >&2
    exit 1
fi
if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    echo "A preview build belongs to a Mutator worktree." >&2
    exit 1
fi
DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
    echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT), not $DECLARED_WORKTREE." >&2
    exit 1
fi

if [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
    echo "A preview describes an exact clean commit; this worktree has changed since its gate accepted it." >&2
    exit 1
fi

. "$ROOT/scripts/source-fingerprint.sh"
SOURCE_FINGERPRINT=$(seeddesk_source_fingerprint)

ARTIFACT_HANDOFF_SOCKET=${SEEDDESK_ARTIFACT_HANDOFF_SOCKET:-}
ARTIFACT_HANDOFF_CREDENTIAL=${SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL:-}
ARTIFACT_QUARANTINE=${SEEDDESK_ARTIFACT_QUARANTINE:-}
if [ -z "$ARTIFACT_HANDOFF_SOCKET" ] || [ -z "$ARTIFACT_HANDOFF_CREDENTIAL" ] || [ -z "$ARTIFACT_QUARANTINE" ]; then
    echo "The trusted preview artifact handoff is incomplete." >&2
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

PREVIEW_HAND_OVER=${SEEDDESK_GATE_HAND_OVER:-runtime}
unset SEEDDESK_GATE_HAND_OVER
case "$PREVIEW_HAND_OVER" in
    runtime | apps | 'apps '?*) ;;
    *) echo "The preview build must name its runtime or applications." >&2; exit 1 ;;
esac
echo "Building the preview of accepted revision $BUILD_ID for Try this version."
echo "This build runs no test: the gate already accepted this exact commit."

/usr/bin/python3 -I -B "$ROOT/scripts/test_job_gate.py" build --root "$ROOT" --hand-over "$PREVIEW_HAND_OVER" --preview

SEALED_OUTPUT=$(printf '%s\n' "$ARTIFACT_HANDOFF_CREDENTIAL" | \
    python3 scripts/artifact-handoff.py client \
    --socket "$ARTIFACT_HANDOFF_SOCKET" \
    --credential-stdin)
if [ -z "$SEALED_OUTPUT" ]; then
    echo "The preview artifact handoff returned no protected runtime." >&2
    exit 1
fi
set -f
# shellcheck disable=SC2086
set -- $SEALED_OUTPUT
set +f
if [ "$#" -ne 2 ] || [ "$1" != bundle-v2 ]; then
    echo "The preview artifact handoff returned an unsupported response." >&2
    exit 1
fi
case "$2" in
    /proc/*/fd/*)
        SEALED_REMAINDER=${2#/proc/}
        SEALED_KEEPER=${SEALED_REMAINDER%%/*}
        case "$SEALED_KEEPER" in
            '' | *[!0-9]*)
                SEALED_KEEPER=
                echo "The preview artifact handoff returned an unsafe descriptor path." >&2
                exit 1
                ;;
        esac
        ;;
    *)
        echo "The preview artifact handoff returned an unsafe descriptor path." >&2
        exit 1
        ;;
esac
cleanup_sealed_artifacts

if [ "$(seeddesk_source_fingerprint)" != "$SOURCE_FINGERPRINT" ] || \
   [ "$(git rev-parse --verify HEAD)" != "$BUILD_ID" ] || \
   [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
    echo "The worktree changed while its preview was built; refusing the mixed result." >&2
    exit 1
fi

echo "The preview of $BUILD_ID is built for Try this version."
