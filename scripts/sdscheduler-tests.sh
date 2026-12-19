#!/bin/sh
set -eu


ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BUILD_DIR="$ROOT/target/sdscheduler-tests"
BUILD_LOCK="$BUILD_DIR/.build.lock"
JOBS=$(nproc 2>/dev/null || echo 4)

mkdir -p "$BUILD_DIR"
build_tests() {
    make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" "$BUILD_DIR/SDScheduler-tests"
}
if command -v flock >/dev/null 2>&1; then
    (
        flock 9
        build_tests
    ) 9>>"$BUILD_LOCK"
else
    build_tests
fi

# The checkout the tests read committed documents from, such as config/rustup-selector.json.
SDSCHEDULER_TESTS_REPOSITORY_ROOT=$ROOT
export SDSCHEDULER_TESTS_REPOSITORY_ROOT

FILTERS=${SEEDDESK_TEST_JOB_ONLY:-${SEEDDESK_TEST_JOB_FOCUS:-}}
if [ -z "$FILTERS" ]; then
    exec "$BUILD_DIR/SDScheduler-tests"
fi

STATUS=0
printf '%s\n' "$FILTERS" | while IFS= read -r pattern; do
    [ -n "$pattern" ] || continue
    "$BUILD_DIR/SDScheduler-tests" --filter "$pattern" || exit $?
done || STATUS=$?
exit "$STATUS"
