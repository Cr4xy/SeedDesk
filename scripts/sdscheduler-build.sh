#!/bin/sh
set -eu

# Build SDScheduler into target/sdscheduler-build (writable inside read-only
# source sandboxes) and install it atomically into target/release/sdscheduler.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUTPUT="${1:-$ROOT/target/release/sdscheduler}"
BUILD_DIR="$ROOT/target/sdscheduler-build"
JOBS=$(nproc 2>/dev/null || echo 4)
for BUDGET in "${SEEDDESK_TEST_WORKER_CPUS:-}" "${SEEDDESK_GATE_CARGO_JOBS:-}"; do
    case "$BUDGET" in
        '' | *[!0-9]* | 0) ;;
        *)
            if [ "$BUDGET" -lt "$JOBS" ]; then
                JOBS=$BUDGET
            fi
            ;;
    esac
done

make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" "$BUILD_DIR/SDScheduler"

OUTPUT_DIR=$(dirname -- "$OUTPUT")
mkdir -p "$OUTPUT_DIR"
TMP_OUTPUT="$OUTPUT_DIR/.$(basename -- "$OUTPUT").tmp.$$"
trap 'rm -f -- "$TMP_OUTPUT"' EXIT INT TERM
install -m 0755 -- "$BUILD_DIR/SDScheduler" "$TMP_OUTPUT"
mv -f -- "$TMP_OUTPUT" "$OUTPUT"
trap - EXIT INT TERM
