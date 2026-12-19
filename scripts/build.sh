#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

# Pre-rename Mutator brokers still invoke `make build` inside their trusted sandbox; normalize only
# that internal call to check.sh (which validates broker env and absent client credentials).
# Keep the wire boundary unchanged so old and new clients never let a compile-only exit 0 attest
# acceptance.
if [ -n "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" ]; then
    if [ -z "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
        echo "The internal acceptance request requires its exact Mutator worktree." >&2
        exit 1
    fi
    echo "The installed Mutator requested acceptance using the old command name; running make check's authoritative workflow."
    exec "$ROOT/scripts/check.sh" "$@"
fi

# Any other validation owner accidentally retaining the old target must fail
# closed, rather than treating a compile-only result as acceptance.
if [ -n "${SEEDDESK_ISOLATED_VALIDATION:-}${SEEDDESK_GATE_BASE_OID:-}${SEEDDESK_ARTIFACT_HANDOFF_SOCKET:-}" ]; then
    echo "make build only compiles. This validation caller must use make check or its existing test-all gate." >&2
    exit 1
fi
if [ "${GATE_FRESH:-0}" != 0 ]; then
    echo "GATE_FRESH belongs to make check; make build runs no acceptance gate." >&2
    exit 2
fi

exec "$ROOT/scripts/canonical-runtime.sh" --require-retention "$@"
