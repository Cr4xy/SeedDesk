#!/bin/sh
set -eu

# Runs -p seeddesk-mutator alone via scripts/cargo.sh so root Cargo.lock/toolchain/audit apply
# without Cargo workspace feature unification pulling root test-only features into core or
# wayland-client. Fault twin is build-rust-mutator-fault (scripts/runtime_components.py).

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

PACKAGE=seeddesk-mutator
PACKAGES='seeddesk-mutator seeddesk-mutator-backend seeddesk-mutator-locale seeddesk-mutator-paint seeddesk-mutator-test-jobs'
TARGET_DIRECTORY=
BUILD_ID=
BUILD_ONLY=
CHECK_ONLY=
OBSERVE_INPUTS=

usage() {
    echo "usage: scripts/mutator-lane.sh --check-only --target-dir ABSOLUTE_PATH" >&2
    echo "       scripts/mutator-lane.sh --build-only --target-dir ABSOLUTE_PATH --build-id ID" >&2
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
            echo "Unknown Mutator package argument: $1" >&2
            usage
            ;;
    esac
done

# The caller owns the target directory and the build identity: staging and the
# VM harness read one release directory per build and expect the Mutator's
# executable to stand in it beside the desktop's.
[ -n "$TARGET_DIRECTORY" ] || usage
if [ -n "$CHECK_ONLY" ]; then
    [ -z "$BUILD_ONLY$BUILD_ID$OBSERVE_INPUTS" ] || usage
else
    [ "$BUILD_ONLY" = 1 ] || usage
    [ -n "$BUILD_ID" ] || usage
fi

if [ -n "$CHECK_ONLY" ]; then
    echo "Checking the Mutator packages."

    set --
    for package in $PACKAGES; do
        ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" fmt -p "$package" -- --check
        set -- "$@" -p "$package"
    done
    ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" clippy --release "$@" --all-targets --all-features --locked -- -D warnings
    # Request 4 native workers via scripts/cargo.sh rather than libtest --test-threads so wrapper
    # accounting stays accurate; keep compilation budget and the feature-off test below unchanged.
    ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" --native-test-workers 4 \
        test --release "$@" --all-targets --all-features --locked

    # Without its `mutator` feature the package has no client toolkit, no
    # generated client bindings, and so no binary to build at all: the one target
    # it owns names that feature in `required-features`. The phase therefore proves
    # that the package and the root lockfile still resolve with the feature off,
    # and it deliberately omits `--all-targets`, which would select an empty set
    # and make Cargo print a no-op filter warning on every run.
    ./scripts/cargo.sh --target-dir "$TARGET_DIRECTORY" test --release \
        -p "$PACKAGE" --no-default-features --locked
    exit 0
fi

# The release invocation compiles in the Mutator's own component target; the
# coordinator validates and publishes the executable separately.
echo "Building the Mutator's production release artifact."
set --
if [ -n "$OBSERVE_INPUTS" ]; then
    set -- --message-format=json-render-diagnostics
fi
./scripts/cargo.sh \
    --target-dir "$TARGET_DIRECTORY" \
    --build-id "$BUILD_ID" \
    build -p "$PACKAGE" --release --locked --bins "$@"
