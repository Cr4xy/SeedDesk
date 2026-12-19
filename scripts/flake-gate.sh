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

# KEEP_GOING=1 continues independent runs after a failure; the Flake Gate
# still fails if any run failed (scripts/flake_gate.py).
case "${KEEP_GOING:-0}" in
    0 | 1) ;;
    *) echo "KEEP_GOING must be 0 or 1." >&2; exit 2 ;;
esac

if [ "$(id -u)" -eq 0 ]; then
    echo "Run the Flake Gate as the desktop account, without sudo." >&2
    exit 1
fi
if [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ]; then
    DECLARED_WORKTREE=$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" && pwd)
    if [ "$DECLARED_WORKTREE" != "$ROOT" ]; then
        echo "SEEDDESK_MUTATOR_WORKTREE must name this exact checkout ($ROOT)." >&2
        exit 1
    fi
    case "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" in
        '')
            if [ -z "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] ||
               [ -z "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] ||
               [ -z "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ]; then
                echo "The Flake Gate requires this chat's authenticated build broker." >&2
                exit 1
            fi
            if [ -n "${SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT:-}" ]; then
                if [ "${KEEP_GOING:-0}" = 1 ]; then
                    # The keep-going option travels to the broker as a typed
                    # request property, which only a Mutator that says so takes.
                    if [ "${SEEDDESK_MUTATOR_FLAKE_GATE_KEEP_GOING:-}" != 1 ]; then
                        echo "This installed Mutator cannot run the Flake Gate with KEEP_GOING=1; land the change that adds it and Restart SeedDesk, or run make flake-gate without it." >&2
                        exit 1
                    fi
                    exec "$SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT" --seeddesk-mutator-flake-gate-client --keep-going
                fi
                exec "$SEEDDESK_MUTATOR_FLAKE_GATE_CLIENT" --seeddesk-mutator-flake-gate-client
            fi
            echo "This installed Mutator cannot run the Flake Gate for this chat; restart SeedDesk into a Mutator that can." >&2
            exit 1
            ;;
        1)
            if [ "${SEEDDESK_ISOLATED_VALIDATION:-}" != 1 ] ||
               [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
                echo "The internal Flake Gate marker is inconsistent with an isolated trusted run." >&2
                exit 1
            fi
            ;;
        *) echo "Invalid internal Flake Gate marker." >&2; exit 1 ;;
    esac
elif [ -n "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE+x}${SEEDDESK_MUTATOR_BUILD_SOCKET+x}${SEEDDESK_MUTATOR_BUILD_CREDENTIAL+x}${SEEDDESK_MUTATOR_BUILD_CLIENT+x}" ]; then
    echo "Mutator build-broker state was supplied outside a Mutator worktree." >&2
    exit 1
else
    # Load configured asset repositories (held for this shell's PID, inherited by the `exec`'d
    # `flake_gate.py`) just like `make check`.
    . "$ROOT/scripts/canonical-asset-repositories.sh"
    canonical_asset_repositories "$ROOT"
    # Share SDScheduler flake proofs with job gates under `<git-common-dir>/seeddesk/proofs` (keyed
    # by content + probed env so identical content is run once per gate) and share tree-check cache.
    # Validations given their own SEEDDESK_PROOF_STORE or SEEDDESK_GATE_BASE_OID keep them.
    if [ -z "${SEEDDESK_PROOF_STORE:-}" ] && [ -z "${SEEDDESK_GATE_BASE_OID:-}" ]; then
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
fi

# Five passing runs of every test job a changed test file names, each job
# after the build jobs it depends on, through the Test Worker Pool exactly as
# the job gate runs its jobs (scripts/flake_gate.py).
if [ "${KEEP_GOING:-0}" = 1 ]; then
    exec /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" run --keep-going
fi
exec /usr/bin/python3 -I -B "$ROOT/scripts/flake_gate.py" run
