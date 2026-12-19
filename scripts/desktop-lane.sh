#!/bin/sh
set -eu

# Desktop generation Cargo driver for `make test-fast` (--check-only) and
# `scripts/release-builds.py` (--build-only); fault twins are linked by
# `build-rust-desktop-all-features` for integration tests, not release builds.
# Disables default features on the root protocol crate so Smithay, DRM/KMS, libseat, and input
# ownership never compile into the worker.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

PACKAGE=seeddesk-desktop
PACKAGES='seeddesk-desktop seeddesk-portal-service seeddesk-shell-paint seeddesk-shell-workspace seeddesk-window-policy seeddesk-shell-status seeddesk-session-policy seeddesk-shell-accessibility seeddesk-shell-notifications seeddesk-shell-capture seeddesk-storage-services seeddesk-private-bus seeddesk-desktop-applications seeddesk-portal-policy seeddesk-desktop-input seeddesk-portal-contract'
TARGET_DIRECTORY=
BUILD_ID=
BUILD_ONLY=
CHECK_ONLY=
OBSERVE_INPUTS=

usage() {
    echo "usage: scripts/desktop-lane.sh --check-only --target-dir ABSOLUTE_PATH" >&2
    echo "       scripts/desktop-lane.sh --build-only --target-dir ABSOLUTE_PATH --build-id ID" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --build-only)
            BUILD_ONLY=1
            shift
            ;;
        --observe-build-inputs)
            OBSERVE_INPUTS=1
            shift
            ;;
        --check-only)
            CHECK_ONLY=1
            shift
            ;;
        --target-dir)
            [ "$#" -ge 2 ] || usage
            TARGET_DIRECTORY=$2
            shift 2
            ;;
        --build-id)
            [ "$#" -ge 2 ] || usage
            BUILD_ID=$2
            shift 2
            ;;
        *)
            echo "Unknown desktop package argument: $1" >&2
            usage
            ;;
    esac
done

[ -n "$TARGET_DIRECTORY" ] || usage
if [ -n "$CHECK_ONLY" ]; then
    [ -z "$BUILD_ONLY$BUILD_ID$OBSERVE_INPUTS" ] || usage
else
    [ "$BUILD_ONLY" = 1 ] || usage
    [ -n "$BUILD_ID" ] || usage
fi

if [ -n "$CHECK_ONLY" ]; then
    echo "Checking the desktop generation packages."
    set --
    for package in $PACKAGES; do
        ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" fmt -p "$package" -- --check
        set -- "$@" -p "$package"
    done
    ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" clippy --release "$@" --all-targets --all-features --locked -- -D warnings
    python3 scripts/desktop_tests.py --target-dir "$TARGET_DIRECTORY" \
        --configuration all-features --list crates/seeddesk-desktop/test-lists/features.toml
    python3 scripts/desktop_tests.py --target-dir "$TARGET_DIRECTORY" \
        --configuration no-default-features --list crates/seeddesk-desktop/test-lists/normal.toml
    exit 0
fi

# The release invocation compiles in the desktop generation's own component
# target; the coordinator validates and publishes the executables separately.
echo "Building the desktop generation's production release artifact."
set --
if [ -n "$OBSERVE_INPUTS" ]; then
    set -- --message-format=json-render-diagnostics
fi
./scripts/cargo.sh \
    --target-dir "$TARGET_DIRECTORY" \
    --build-id "$BUILD_ID" \
    build -p "$PACKAGE" --release --locked --bins "$@"
