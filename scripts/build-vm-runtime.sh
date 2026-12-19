#!/bin/sh
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

case "$#" in
    1) BUILD_ID=$1; FOCUSED_VM_CASE_SELECTED=0 ;;
    # Focused cases pass their fixture-prerequisite app closure as one space-separated $2; kept
    # distinct from omitted $2 because a case declaring zero apps is still a selection.
    2) BUILD_ID=$1; FOCUSED_VM_CASE_SELECTED=1; FOCUSED_VM_APPS=$2 ;;
    *)
        echo "usage: scripts/build-vm-runtime.sh BUILD_ID [FOCUSED_VM_APPLICATIONS]" >&2
        exit 2
        ;;
esac

case "$BUILD_ID" in
    *-dirty) REVISION_ID=${BUILD_ID%-dirty} ;;
    *) REVISION_ID=$BUILD_ID ;;
esac
case "$REVISION_ID" in
    '' | *[!0123456789abcdef]*)
        echo "The VM runtime build identity is invalid." >&2
        exit 2
        ;;
esac

TARGET_DIRECTORY="$ROOT/target"

# Focused VM jobs run in a 16 GiB RAM cgroup with swap disabled (`MemorySwapMax=0`); bound compiler
# parallelism and serialize build steps so concurrent Cargo processes cannot OOM.
SEEDDESK_GATE_CARGO_JOBS=$(python3 -B "$ROOT/scripts/focused_vm_runtime.py" cargo-jobs-budget)
export SEEDDESK_GATE_CARGO_JOBS

HAS_COMPONENT_STORE=0
if [ -n "${SEEDDESK_COMPONENT_STORE:-}${SEEDDESK_COMPONENT_STORE_READ_ONLY:-}" ]; then
    HAS_COMPONENT_STORE=1
fi
HAS_COMPONENT_KEYS=0
if [ "$HAS_COMPONENT_STORE" -eq 1 ] && [ -n "${SEEDDESK_RUNTIME_COMPONENT_KEYS:-}" ]; then
    HAS_COMPONENT_KEYS=1
fi

WITHOUT_MUTATOR=0
if [ "${SEEDDESK_FOCUSED_VM_WITHOUT_MUTATOR:-0}" = 1 ]; then
    WITHOUT_MUTATOR=1
fi

# Builds a non-accepting focused VM runtime (`make vm-build` uses `scripts/test_job_gate.py build`
# with the component store instead).
# Narrowing only replaces undeclared app binaries with a stand-in payload while still cataloging and
# staging every app so the Start menu and broker artifact check see the full set.
set -- build \
    --root "$ROOT" \
    --target-directory "$TARGET_DIRECTORY" \
    --wrapper "$ROOT/scripts/cargo.sh"
if [ "$HAS_COMPONENT_KEYS" -eq 1 ]; then
    set -- "$@" --reuse-components
fi
if [ "$FOCUSED_VM_CASE_SELECTED" -eq 1 ]; then
    set -- "$@" --focused-vm-selection
    for FOCUSED_VM_APP in ${FOCUSED_VM_APPS:-}; do
        set -- "$@" --focused-vm-app "$FOCUSED_VM_APP"
    done
fi
python3 -B scripts/job_trace.py run --name "focused VM applications build" -- \
    python3 scripts/app_catalog.py "$@"

# Build production components serially first (reusing the runner's read-only component store), then
# fault executables serially afterwards so they never contend for the VM cgroup's memory ceiling.
python3 -B scripts/focused_vm_runtime.py prepare-production \
    --target-dir "$TARGET_DIRECTORY" \
    "$BUILD_ID"

if [ "$WITHOUT_MUTATOR" -eq 1 ]; then
    python3 -B scripts/fault_runtime.py build --without-mutator "$BUILD_ID"
    python3 -B scripts/fault_runtime.py catalog --without-mutator "$BUILD_ID"
else
    python3 -B scripts/fault_runtime.py build "$BUILD_ID"
    python3 -B scripts/fault_runtime.py catalog "$BUILD_ID"
fi

if [ "$HAS_COMPONENT_KEYS" -eq 1 ] && \
   python3 -B scripts/runtime_components.py reuse --focused --build-id "$BUILD_ID" build-xserver; then
    :
else
    python3 -B scripts/job_trace.py run --name "Xwayland build" -- \
        python3 scripts/xwayland_server.py build \
        --cache-directory "$TARGET_DIRECTORY/seeddesk-xwayland" \
        --output "$TARGET_DIRECTORY/release/Xwayland"
fi

if [ "$HAS_COMPONENT_KEYS" -eq 1 ] && \
   python3 -B scripts/runtime_components.py reuse --focused --build-id "$BUILD_ID" build-sdscheduler; then
    :
else
    python3 -B scripts/job_trace.py run --name "sdscheduler build" -- \
        "$ROOT/scripts/sdscheduler-build.sh"
fi
