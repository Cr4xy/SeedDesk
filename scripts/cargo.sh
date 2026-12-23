#!/bin/sh
# fixture-dependency: rust-toolchain.toml
# fixture-dependency: scripts/native_programs.py
set -eu

# Cargo and rustup both discover repository-local control files from their
# invocation directory. SeedDesk promotes some build outputs to root, so every
# gate and launch invokes, from /, the exact Rust release this checkout's
# rust-toolchain.toml pins, and names the candidate manifest explicitly. A
# private CARGO_HOME keeps user or repository-carried Cargo configuration out
# while selected cache directories remain reusable.
#
# A repository app is built and tested by its own Makefile rather than by this
# repository's, so this wrapper has a second mode that runs one app's `make`
# goals. It stays the one place the sanitized environment is built: the app's
# Makefile is handed the same pinned toolchain, the same private CARGO_HOME,
# and the exact target directory whose executable becomes the app's own
# generation artifact.

ROOT=$(CDPATH= cd -- "$(/usr/bin/dirname -- "$0")/.." && pwd)

# A check, Clippy or test run by hand in a Mutator chat's own shell is a
# diagnostic like `make focused CMD='scripts/cargo.sh …'`: its exact command
# line goes to the chat's build broker, which places it like the chat's gates,
# on this machine or the chat's gate
# runner server, and the output and exit status come back here. A build, a
# test build kept with --no-run and a benchmark stay here, since the agent uses
# or measures what they produce on this machine. Inside the broker, a placed
# line, a Test Worker Pool job, a foreground build or a call with the internal
# options nothing is handed on. While the broker runs another gate or
# diagnostic for this chat, the command runs here, as it always did.
seeddesk_quote() {
    printf "'%s'" "$(printf '%s' "$1" | /usr/bin/sed "s/'/'\\\\''/g")"
}
if [ -n "${SEEDDESK_MUTATOR_BUILD_CLIENT:-}" ] && [ -n "${SEEDDESK_MUTATOR_BUILD_SOCKET:-}" ] &&
   [ -n "${SEEDDESK_MUTATOR_BUILD_CREDENTIAL:-}" ] && [ -z "${SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE:-}" ] &&
   [ -z "${SEEDDESK_GATE_RUNNER_PLACED:-}" ] && [ -z "${SEEDDESK_TEST_WORKER_CPUS:-}" ] &&
   [ -z "${SEEDDESK_JOB_ID:-}" ] && [ "${SEEDDESK_RESOURCE_CLASS:-background}" != foreground ] &&
   [ -n "${SEEDDESK_MUTATOR_WORKTREE:-}" ] &&
   [ "$(CDPATH= cd -- "$SEEDDESK_MUTATOR_WORKTREE" 2>/dev/null && pwd)" = "$ROOT" ]; then
    HAND_OFF_COMMAND=
    HAND_OFF_EXPECT=
    HAND_OFF_POSSIBLE=1
    HAND_OFF_RELATIVE_MANIFEST=0
    for HAND_OFF_ARGUMENT in "$@"; do
        if [ -n "$HAND_OFF_COMMAND" ]; then
            case "$HAND_OFF_ARGUMENT" in
                --no-run | --bench | --bench=* | --benches) HAND_OFF_COMMAND=build ;;
            esac
            continue
        fi
        case "$HAND_OFF_EXPECT:$HAND_OFF_ARGUMENT" in
            manifest:/*) HAND_OFF_EXPECT= ;;
            manifest:*) HAND_OFF_EXPECT=; HAND_OFF_RELATIVE_MANIFEST=1 ;;
            :--manifest-path) HAND_OFF_EXPECT=manifest ;;
            :--) HAND_OFF_EXPECT=command ;;
            :-*) HAND_OFF_POSSIBLE=0; break ;;
            *) HAND_OFF_COMMAND=$HAND_OFF_ARGUMENT; HAND_OFF_EXPECT= ;;
        esac
    done
    HAND_OFF_HERE=$(pwd -P)
    HAND_OFF_ROOT=$(CDPATH= cd -- "$ROOT" && pwd -P)
    case "$HAND_OFF_HERE/" in
        "$HAND_OFF_ROOT"/*) HAND_OFF_DIRECTORY=${HAND_OFF_HERE#"$HAND_OFF_ROOT"} ;;
        *) HAND_OFF_DIRECTORY=-
           [ "$HAND_OFF_RELATIVE_MANIFEST" -eq 0 ] || HAND_OFF_POSSIBLE=0 ;;
    esac
    if [ "$HAND_OFF_POSSIBLE" -eq 1 ] && [ "$HAND_OFF_COMMAND" = build ]; then
        echo "scripts/cargo.sh: this build runs on this machine, where its outputs are used; checks, Clippy and tests run where make focused would place them." >&2
    elif [ "$HAND_OFF_POSSIBLE" -eq 1 ]; then
        case "$HAND_OFF_COMMAND" in
            check | clippy | test)
                HAND_OFF_LINE=
                for HAND_OFF_NAME in SEEDDESK_APP_FRAME_DIR RUST_BACKTRACE RUST_LOG RUST_TEST_THREADS RUST_MIN_STACK; do
                    eval "HAND_OFF_SET=\${$HAND_OFF_NAME+x}"
                    if [ -n "$HAND_OFF_SET" ]; then
                        eval "HAND_OFF_VALUE=\$$HAND_OFF_NAME"
                        HAND_OFF_LINE="$HAND_OFF_LINE$HAND_OFF_NAME=$(seeddesk_quote "$HAND_OFF_VALUE") "
                    fi
                done
                # Relative to the directory it ran in, which the line enters
                # first: a server's checkout has another absolute path.
                HAND_OFF_UP=
                HAND_OFF_REST=$HAND_OFF_DIRECTORY
                while [ -n "$HAND_OFF_REST" ] && [ "$HAND_OFF_REST" != - ]; do
                    HAND_OFF_UP="../$HAND_OFF_UP"
                    HAND_OFF_REST=${HAND_OFF_REST%/*}
                done
                HAND_OFF_LINE="$HAND_OFF_LINE$(seeddesk_quote "${HAND_OFF_UP:-./}scripts/cargo.sh")"
                for HAND_OFF_ARGUMENT in "$@"; do
                    HAND_OFF_LINE="$HAND_OFF_LINE $(seeddesk_quote "$HAND_OFF_ARGUMENT")"
                done
                case "$HAND_OFF_DIRECTORY" in
                    - | '') ;;
                    *) HAND_OFF_LINE="cd -- $(seeddesk_quote ".$HAND_OFF_DIRECTORY") && $HAND_OFF_LINE" ;;
                esac
                # A line that would fail in its first second wherever it is
                # placed is refused here rather than after its wait for the
                # pool (scripts/focused_admission.py).
                /usr/bin/python3 -I -B "$ROOT/scripts/focused_admission.py" --root "$ROOT" \
                    --caller scripts/cargo.sh -- "$HAND_OFF_LINE" || exit 1
                HAND_OFF_TEMPORARY=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/seeddesk-cargo-hand-off.XXXXXX")
                # The client's own complaint, if any, is kept to tell a refusal
                # from the command's own failure; everything still shows live.
                { { "$SEEDDESK_MUTATOR_BUILD_CLIENT" --seeddesk-mutator-focused-command-client "$HAND_OFF_LINE" 2>&1 1>&3 3>&- &&
                    echo 0 >"$HAND_OFF_TEMPORARY/status" || echo "$?" >"$HAND_OFF_TEMPORARY/status"; } |  # atomic-write: exempt private status file nothing reads until the client ends
                    /usr/bin/tee "$HAND_OFF_TEMPORARY/errors" >&2; } 3>&1
                HAND_OFF_STATUS=$(cat "$HAND_OFF_TEMPORARY/status")
                if [ "$HAND_OFF_STATUS" -eq 1 ] && /usr/bin/grep -q \
                        "focused command client failed: Mutator build broker rejected the request" "$HAND_OFF_TEMPORARY/errors"; then
                    rm -rf -- "$HAND_OFF_TEMPORARY"
                    echo "scripts/cargo.sh: the chat's build broker is busy with another gate or diagnostic, so this command runs on this machine." >&2
                else
                    rm -rf -- "$HAND_OFF_TEMPORARY"
                    exit "$HAND_OFF_STATUS"
                fi
                ;;
        esac
    fi
fi
# Where this checkout keeps its repository apps, one directory each: the same
# setting as APPS_DIRECTORY in scripts/app_location.py and src/repository_apps.rs.
APPS_LOCATION=apps
# The apps of the asset repositories the trusted host names in
# SEEDDESK_APP_REPOSITORIES are apps too. scripts/app_location.py admits one
# from that list and names it through the link it keeps below
# app-repositories/ in this checkout, so the app's manifest has one name here
# wherever its repository was checked out. Without the list nothing outside
# $APPS_LOCATION is an app.
REPOSITORY_APP_PATH=
REPOSITORY_DEPENDENCY_POLICY=1
admit_repository_app() {
    [ -n "${SEEDDESK_APP_REPOSITORIES:-}" ] || return 1
    REPOSITORY_APP_ANSWER=$(/usr/bin/python3 -I -B "$ROOT/scripts/app_location.py" repository-app \
        --root "$ROOT" -- "$1") || return 1
    REPOSITORY_APP_TAB=$(printf '\t')
    REPOSITORY_APP_PATH=${REPOSITORY_APP_ANSWER##*"$REPOSITORY_APP_TAB"}
    REPOSITORY_APP_REST=${REPOSITORY_APP_ANSWER%"$REPOSITORY_APP_TAB"*}
    REPOSITORY_DEPENDENCY_POLICY=${REPOSITORY_APP_REST##*"$REPOSITORY_APP_TAB"}
    case "$REPOSITORY_APP_PATH" in
        app-repositories/*/*) ;;
        *)
            echo "The asset repository helper named no app below app-repositories/: $REPOSITORY_APP_PATH" >&2
            exit 1
            ;;
    esac
    case "$REPOSITORY_DEPENDENCY_POLICY" in
        0 | 1) ;;
        *)
            echo "The asset repository helper gave no dependency policy for $REPOSITORY_APP_PATH." >&2
            exit 1
            ;;
    esac
    return 0
}
if [ -n "${SEEDDESK_GATE_PROGRESS_DIRECTORY:-}" ] &&
    [ -z "${SEEDDESK_GATE_PROGRESS_CARGO_ACTIVE:-}" ]; then
    exec /usr/bin/python3 -I -B "$ROOT/scripts/job_trace.py" cargo \
        --root "$ROOT" -- "$0" "$@"
fi
unset SEEDDESK_GATE_PROGRESS_CARGO_ACTIVE
MANIFEST="$ROOT/Cargo.toml"
TARGET_DIRECTORY="$ROOT/target"
TARGET_DIRECTORY_SET=0
BUILD_ID=
BUILD_ID_SET=0
APP_DIRECTORY=
APP_CARGO_JOBS=
NATIVE_TEST_WORKERS=
APP_FORMAT_RECEIPT_FD=
APP_FORMAT_RECEIPT_PATH=
APP_SHARED_TEST_RECEIPT_FD=
APP_SHARED_TEST_RECEIPT_PATH=
APP_DEPENDENCY_CACHE=${SEEDDESK_APP_DEPENDENCY_CACHE:-}
case "$APP_DEPENDENCY_CACHE" in
    '' | disabled | "$ROOT/.artifacts/"*) ;;
    *)
        echo "A diagnostic app dependency cache must be disabled or below this checkout's .artifacts directory." >&2
        exit 1
        ;;
esac
RUST_COVERAGE_PROFILE_DIRECTORY=
# The fixed-length name a checked test build hands Cargo for this checkout
# (scripts/checked_test_reuse.py): a link below this checkout's target that
# names the checkout itself. Every check below still reads the checkout by its
# real name; only the paths Cargo, rustc and build scripts see -- and so every
# path compiled into the test executables -- go through the link, so that
# another checkout can take those executables and rewrite that one prefix.
RELOCATABLE_ROOT=
# Set by --fault-executables: a checked compilation whose executables become
# the fault executables VM fault cases, headless sessions and the merge
# manager's harness run (scripts/runtime_components.py fault). It keeps line
# tables under the checked-test policy below, and applies that policy to a
# `build` as well, which otherwise always compiles as its manifest says.
FAULT_EXECUTABLES=0
# Set by --clippy-configuration: the name of a Clippy configuration below
# config/clippy-<name>/ a Clippy run reads in place of the nearest clippy.toml.
# `host-open` holds the opens of the Merge Manager and seeddesk-workflow to
# seeddesk_core::beneath (config/clippy-host-open/clippy.toml).
CLIPPY_CONFIGURATION=
DEPENDENCY_SECURITY_ATTEMPT_REQUIRED=${SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED:-}
# A person's own build continuing past a known security advisory
# (ACCEPT_KNOWN_ADVISORIES=1 on make run-fast or make run). scripts/run.sh sets
# it for the builds it starts itself, and SDScheduler for the jobs of the one
# runtime build it was asked to build that way; scripts/account.mk never
# exports either name. An authoritative gate attempt never accepts one, and
# the precheck accepts nothing else under it (scripts/dependency_security.py).
ACCEPTING_KNOWN_ADVISORIES=${SEEDDESK_ACCEPT_KNOWN_ADVISORIES:-}
# The same, set the same way, for ACCEPT_UNREADABLE_AUDITS=1: a crate only an
# audit set that could not be read might vouch for.
ACCEPTING_UNREADABLE_AUDITS=${SEEDDESK_ACCEPT_UNREADABLE_AUDITS:-}
# The command the person ran, whose next step a precheck refusal outside a gate
# names (scripts/dependency_security.py): root setup sets SEEDDESK_INVOKED_AS
# for sudo make run and sudo make run-fast, and scripts/run.sh for its own
# launches. The gate scripts and focused runs set `gate`, and a Test Worker Pool
# job is told nothing: neither names a command, so their refusals suggest no
# override. Any other build is a person's and takes make run-fast's next step.
if [ -n "${SEEDDESK_INVOKED_AS:-}" ]; then
    INVOKED_AS=$SEEDDESK_INVOKED_AS
elif [ -n "${SEEDDESK_JOB_ID:-}${SEEDDESK_TEST_WORKER_CPUS:-}" ]; then
    INVOKED_AS=gate
else
    INVOKED_AS='make run-fast'
fi
# The worker CPUs the Test Worker Pool admitted the job this command runs in
# with (scripts/test_job_rust.py sets it). An
# ordinary focused command has none and keeps Cargo's own defaults.
GATE_CARGO_JOBS=${SEEDDESK_GATE_CARGO_JOBS:-}
# Set on every job the Test Worker Pool admitted (sdscheduler/src/host.cpp):
# the worker CPUs the job may use. Nothing inside an admitted job asks the pool
# again; everything else that compiles in the background does.
TEST_WORKER_CPUS=${SEEDDESK_TEST_WORKER_CPUS:-}
case "$TEST_WORKER_CPUS" in
    '') ;;
    *[!0-9]* | 0)
        echo "The Test Worker Pool's admitted CPU count must be a positive integer." >&2
        exit 1
        ;;
    *)
        if [ "$TEST_WORKER_CPUS" -gt 4096 ]; then
            echo "The Test Worker Pool's admitted CPU count may not exceed 4096." >&2
            exit 1
        fi
        ;;
esac

case "$GATE_CARGO_JOBS" in
    '') ;;
    *[!0-9]* | 0)
        echo "The acceptance gate worker budget must be a positive integer." >&2
        exit 1
        ;;
    *)
        if [ "$GATE_CARGO_JOBS" -gt 1024 ]; then
            echo "The acceptance gate worker budget may not exceed 1024." >&2
            exit 1
        fi
        ;;
esac

case "$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" in
    '' | 1) ;;
    *)
        echo "The dependency-security attempt requirement is malformed." >&2
        exit 1
        ;;
esac
case "$ACCEPTING_KNOWN_ADVISORIES" in
    '' | 1) ;;
    *)
        echo "SEEDDESK_ACCEPT_KNOWN_ADVISORIES may only be 1 or empty." >&2
        exit 1
        ;;
esac
case "$ACCEPTING_UNREADABLE_AUDITS" in
    '' | 1) ;;
    *)
        echo "SEEDDESK_ACCEPT_UNREADABLE_AUDITS may only be 1 or empty." >&2
        exit 1
        ;;
esac
case "$INVOKED_AS" in
    'make run' | 'make run-fast' | 'sudo make run' | 'sudo make run-fast') INVOKED_AS_NAMED=1 ;;
    gate) INVOKED_AS_NAMED= ;;
    *)
        echo "SEEDDESK_INVOKED_AS may only be make run, make run-fast, sudo make run, sudo make run-fast or gate." >&2
        exit 1
        ;;
esac
if [ "$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" = 1 ] && [ -n "$ACCEPTING_KNOWN_ADVISORIES" ]; then
    echo "This build belongs to an authoritative gate, which never builds past a known security advisory; ACCEPT_KNOWN_ADVISORIES=1 does not apply." >&2
    ACCEPTING_KNOWN_ADVISORIES=
fi
if [ "$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" = 1 ] && [ -n "$ACCEPTING_UNREADABLE_AUDITS" ]; then
    echo "This build belongs to an authoritative gate, which never accepts a crate only an unreadable audit set might vouch for; ACCEPT_UNREADABLE_AUDITS=1 does not apply." >&2
    ACCEPTING_UNREADABLE_AUDITS=
fi

usage() {
    echo "usage: scripts/cargo.sh [--manifest-path ROOT_OR_APP_CARGO_TOML] [--target-dir ABSOLUTE_PATH] [--build-id ID] [--app-cargo-jobs COUNT] [--native-test-workers COUNT] [--rust-coverage-profile-dir ABSOLUTE_PATH] COMMAND [ARG ...]" >&2
    echo "       scripts/cargo.sh [--manifest-path ROOT_OR_APP_CARGO_TOML] --target-dir PATH_BELOW_THIS_CHECKOUT --relocatable-root LINK test [ARG ...]" >&2
    echo "       scripts/cargo.sh --fault-executables [--target-dir ABSOLUTE_PATH] [--relocatable-root LINK] test|build --release [ARG ...]" >&2
    echo "       scripts/cargo.sh [--manifest-path ROOT_APP_OR_SHARED_CRATE_CARGO_TOML] lock [--check]" >&2
    echo "       scripts/cargo.sh lock --all [--check]" >&2
    echo "       scripts/cargo.sh --target-dir ABSOLUTE_PATH --build-id ID build-app-catalog" >&2
    echo "       scripts/cargo.sh install-toolchain" >&2
    echo "       scripts/cargo.sh --clippy-configuration host-open [--target-dir ABSOLUTE_PATH] clippy [ARG ...]" >&2
    echo "       scripts/cargo.sh --app-directory APPS_DIRECTORY --target-dir ABSOLUTE_PATH GOAL [GOAL ...]" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --manifest-path)
            [ "$#" -ge 2 ] || usage
            MANIFEST=$2
            shift 2
            ;;
        --target-dir)
            [ "$#" -ge 2 ] || usage
            TARGET_DIRECTORY=$2
            TARGET_DIRECTORY_SET=1
            shift 2
            ;;
        --build-id)
            [ "$#" -ge 2 ] || usage
            BUILD_ID=$2
            BUILD_ID_SET=1
            shift 2
            ;;
        --app-directory)
            [ "$#" -ge 2 ] || usage
            APP_DIRECTORY=$2
            shift 2
            ;;
        --app-cargo-jobs)
            [ "$#" -ge 2 ] || usage
            APP_CARGO_JOBS=$2
            shift 2
            ;;
        --native-test-workers)
            [ "$#" -ge 2 ] || usage
            [ -n "$2" ] || usage
            [ -z "$NATIVE_TEST_WORKERS" ] || usage
            NATIVE_TEST_WORKERS=$2
            shift 2
            ;;
        --app-format-receipt-fd)
            [ "$#" -ge 2 ] || usage
            APP_FORMAT_RECEIPT_FD=$2
            shift 2
            ;;
        --app-format-receipt-path)
            [ "$#" -ge 2 ] || usage
            APP_FORMAT_RECEIPT_PATH=$2
            shift 2
            ;;
        --app-shared-test-receipt-fd)
            [ "$#" -ge 2 ] || usage
            APP_SHARED_TEST_RECEIPT_FD=$2
            shift 2
            ;;
        --app-shared-test-receipt-path)
            [ "$#" -ge 2 ] || usage
            APP_SHARED_TEST_RECEIPT_PATH=$2
            shift 2
            ;;
        --rust-coverage-profile-dir)
            [ "$#" -ge 2 ] || usage
            [ -z "$RUST_COVERAGE_PROFILE_DIRECTORY" ] || usage
            RUST_COVERAGE_PROFILE_DIRECTORY=$2
            shift 2
            ;;
        --relocatable-root)
            [ "$#" -ge 2 ] || usage
            [ -z "$RELOCATABLE_ROOT" ] || usage
            [ -n "$2" ] || usage
            RELOCATABLE_ROOT=$2
            shift 2
            ;;
        --fault-executables)
            [ "$FAULT_EXECUTABLES" -eq 0 ] || usage
            FAULT_EXECUTABLES=1
            shift
            ;;
        --clippy-configuration)
            [ "$#" -ge 2 ] || usage
            [ -z "$CLIPPY_CONFIGURATION" ] || usage
            [ "$2" = host-open ] || usage
            CLIPPY_CONFIGURATION=$2
            shift 2
            ;;
        --)
            shift
            break
            ;;
        *)
            break
            ;;
    esac
done

[ "$#" -gt 0 ] || usage
# A relative manifest path names a manifest below the directory the command
# was run from, as Cargo's own option does; everything below compares the
# absolute path.
case "$MANIFEST" in
    /*) ;;
    *) MANIFEST="$PWD/${MANIFEST#./}" ;;
esac
case "$NATIVE_TEST_WORKERS" in
    '' | [1-9] | [1-5][0-9] | 6[0-4]) ;;
    *)
        echo "The native test worker request must be an integer from 1 through 64." >&2
        exit 1
        ;;
esac
if [ -n "$APP_FORMAT_RECEIPT_FD" ] && [ -n "$APP_FORMAT_RECEIPT_PATH" ]; then
    echo "The coordinated app-format receipt may use one descriptor path only." >&2
    exit 1
fi
if [ -n "$APP_SHARED_TEST_RECEIPT_FD" ] && [ -n "$APP_SHARED_TEST_RECEIPT_PATH" ]; then
    echo "The coordinated shared-test receipt may use one descriptor path only." >&2
    exit 1
fi
if [ -n "$APP_SHARED_TEST_RECEIPT_FD" ]; then
    case "$APP_SHARED_TEST_RECEIPT_FD" in
        *[!0-9]* | 0 | 1 | 2)
            echo "The coordinated shared-test receipt must be an inherited descriptor above 2." >&2
            exit 1
            ;;
    esac
    if [ ! -f "/proc/self/fd/$APP_SHARED_TEST_RECEIPT_FD" ]; then
        echo "The coordinated shared-test receipt is not an inherited sealed file." >&2
        exit 1
    fi
fi
if [ -n "$APP_SHARED_TEST_RECEIPT_PATH" ]; then
    case "$APP_SHARED_TEST_RECEIPT_PATH" in
        /proc/[1-9]*'/fd/'[3-9] | /proc/[1-9]*'/fd/'[1-9][0-9]*) ;;
        *)
            echo "The coordinated shared-test receipt path is not one inherited process descriptor." >&2
            exit 1
            ;;
    esac
    if [ ! -f "$APP_SHARED_TEST_RECEIPT_PATH" ]; then
        echo "The coordinated shared-test receipt path does not name its sealed file." >&2
        exit 1
    fi
fi
case "$APP_CARGO_JOBS" in
    '') ;;
    *[!0-9]* | 0)
        echo "An application Cargo worker budget must be a positive integer." >&2
        exit 1
        ;;
    *)
        if [ "$APP_CARGO_JOBS" -gt 64 ]; then
            echo "An application Cargo worker budget may not exceed 64." >&2
            exit 1
        fi
        ;;
esac
if [ -n "$APP_FORMAT_RECEIPT_FD" ]; then
    case "$APP_FORMAT_RECEIPT_FD" in
        *[!0-9]* | 0 | 1 | 2)
            echo "The coordinated app-format receipt must be an inherited descriptor above 2." >&2
            exit 1
            ;;
    esac
    if [ ! -p "/proc/self/fd/$APP_FORMAT_RECEIPT_FD" ]; then
        echo "The coordinated app-format receipt is not an inherited one-shot pipe." >&2
        exit 1
    fi
fi
if [ -n "$APP_FORMAT_RECEIPT_PATH" ]; then
    case "$APP_FORMAT_RECEIPT_PATH" in
        /proc/[1-9]*'/fd/'[3-9] | /proc/[1-9]*'/fd/'[1-9][0-9]*) ;;
        *)
            echo "The coordinated app-format receipt path is not one inherited process descriptor." >&2
            exit 1
            ;;
    esac
    if [ ! -p "$APP_FORMAT_RECEIPT_PATH" ]; then
        echo "The coordinated app-format receipt path does not name its one-shot pipe." >&2
        exit 1
    fi
fi
CARGO_COMMAND=
POOL_MEASURE_AS=
DEPENDENCY_SECURITY_REQUIRED=0
if [ -z "$APP_DIRECTORY" ]; then
    CARGO_COMMAND=$1
    shift

    case "$CARGO_COMMAND" in
        build | build-app-catalog | check | clean | clippy | fmt | install-toolchain | lock | metadata | test | tree | version) ;;
        *)
            echo "Unsupported trusted Cargo command: $CARGO_COMMAND" >&2
            usage
            ;;
    esac
fi
if [ -n "$CLIPPY_CONFIGURATION" ] && [ "$CARGO_COMMAND" != clippy ]; then
    echo "A Clippy configuration applies to clippy alone." >&2
    usage
fi
if [ -z "$APP_DIRECTORY" ]; then
    case "$CARGO_COMMAND" in
        # `tree` reads the same resolution `metadata` does, for diagnosing
        # which dependency or feature enables what; it compiles nothing.
        build | check | clippy | metadata | test | tree)
            DEPENDENCY_SECURITY_REQUIRED=1
            ;;
        # `lock` writes a lockfile rather than consuming one: it resolves
        # against nothing but releases SeedDesk's lockfiles already pin, and
        # every later command checks the lockfile it writes.
        build-app-catalog | clean | fmt | install-toolchain | lock | version) ;;
    esac
    # Focused chat check-mode compilation has its own Cargo lock, separate
    # from production and checked-test builds. Preserve explicit targets.
    case "$CARGO_COMMAND" in
        check | clippy)
            if [ "$TARGET_DIRECTORY_SET" -eq 0 ] && [ -z "$TEST_WORKER_CPUS" ] &&
               [ -n "${SEEDDESK_MUTATOR_BRANCH:-}" ] &&
               [ "${SEEDDESK_RESOURCE_CLASS:-background}" != foreground ]; then
                TARGET_DIRECTORY="$ROOT/target/seeddesk-checked-tests/root-quick-check"
            fi
            ;;
    esac
else
    # An app's Makefile decides how the app is built; this wrapper decides only
    # which app and with what environment. A goal is therefore one plain name,
    # never a path, an option, or a variable assignment that could reach past
    # the app's own Makefile.
    if [ "$BUILD_ID_SET" -eq 1 ] || [ "$MANIFEST" != "$ROOT/Cargo.toml" ]; then
        echo "A repository app's Makefile takes neither a generation build ID nor a Cargo manifest." >&2
        usage
    fi
    for GOAL in "$@"; do
        case "$GOAL" in
            '' | *[!a-z0-9-]* | -*)
                echo "A repository app make goal must be one lower-case name: $GOAL" >&2
                exit 1
                ;;
        esac
    done
    if [ -n "$APP_FORMAT_RECEIPT_FD" ] &&
       { [ "$#" -ne 1 ] || [ "$1" != test-all ]; }; then
        echo "A coordinated app-format receipt belongs only to one authoritative test-all goal." >&2
        exit 1
    fi
    if [ -n "$APP_SHARED_TEST_RECEIPT_FD" ] &&
       { [ "$#" -ne 1 ] || [ "$1" != test-all ]; }; then
        echo "A coordinated shared-test receipt belongs only to one authoritative test-all goal." >&2
        exit 1
    fi
    DEPENDENCY_SECURITY_REQUIRED=1
fi
if [ -n "$NATIVE_TEST_WORKERS" ] &&
   { [ "$CARGO_COMMAND" != test ] || [ -n "$APP_DIRECTORY" ]; }; then
    echo "A native test worker request belongs to a Cargo test invocation." >&2
    exit 1
fi

if [ -n "$APP_DIRECTORY" ] && [ -n "$APP_FORMAT_RECEIPT_PATH" ]; then
    echo "Only the catalog coordinator may hand an app gate its receipt descriptor." >&2
    exit 1
fi
if [ -n "$APP_DIRECTORY" ] && [ -n "$APP_SHARED_TEST_RECEIPT_PATH" ]; then
    echo "Only the catalog coordinator may hand an app gate its shared-test receipt descriptor." >&2
    exit 1
fi
if [ -z "$APP_DIRECTORY" ] && [ -n "$APP_FORMAT_RECEIPT_FD" ]; then
    echo "A nested app Cargo command must receive the coordinator's descriptor path." >&2
    exit 1
fi
if [ -z "$APP_DIRECTORY" ] && [ -n "$APP_SHARED_TEST_RECEIPT_FD" ]; then
    echo "A nested app Cargo command must receive the coordinator's shared-test descriptor path." >&2
    exit 1
fi
if [ -n "$RUST_COVERAGE_PROFILE_DIRECTORY" ]; then
    if [ -n "$APP_DIRECTORY" ] || [ "$CARGO_COMMAND" != test ]; then
        echo "Rust source coverage belongs only to a standalone trusted root-workspace test command." >&2
        exit 1
    fi
    case "$RUST_COVERAGE_PROFILE_DIRECTORY" in
        /*) ;;
        *)
            echo "The Rust source-coverage profile directory must be absolute." >&2
            exit 1
            ;;
    esac
fi
case "$TARGET_DIRECTORY" in
    /*) ;;
    *)
        echo "The trusted Cargo target directory must be absolute: $TARGET_DIRECTORY" >&2
        exit 1
        ;;
esac
if [ "$BUILD_ID_SET" -eq 1 ] && [ -z "$BUILD_ID" ]; then
    echo "The trusted Cargo build ID must not be empty." >&2
    exit 1
fi
ROOT_MANIFEST=0
APP_BUILD_ID=
APP_SHARED_BUILD_ID=
CHECKOUT_BUILD_ID=
APP_ROOT_MANIFEST=0
SHARED_TEST_APP_MANIFEST=
SHARED_TEST_ALL_FEATURES=0
# The manifest the dependency precheck judges, when it is not $MANIFEST: a
# footage change of an app is judged as the app it copies.
DEPENDENCY_MANIFEST=
if [ -n "$APP_DIRECTORY" ]; then
    # An app is one directory standing directly below $APPS_LOCATION, and its Makefile
    # is the only thing this mode runs. Resolving neither through a symbolic
    # link is what keeps an accepted app from building something outside the
    # tree the catalog validated.
    case "$APP_DIRECTORY" in
        "$ROOT/$APPS_LOCATION/"*)
            APP_NAME=${APP_DIRECTORY#"$ROOT/$APPS_LOCATION/"}
            case "$APP_NAME" in
                '' | */*)
                    echo "A trusted repository app must stand directly below $APPS_LOCATION/: $APP_DIRECTORY" >&2
                    exit 1
                    ;;
            esac
            ;;
        *)
            if admit_repository_app "$APP_DIRECTORY"; then
                APP_DIRECTORY="$ROOT/$REPOSITORY_APP_PATH"
            else
                echo "A trusted repository app must stand below $ROOT/$APPS_LOCATION, or at the top of an asset repository the host names: $APP_DIRECTORY" >&2
                exit 1
            fi
            ;;
    esac
    if [ ! -d "$APP_DIRECTORY" ] || [ -L "$APP_DIRECTORY" ]; then
        echo "A trusted repository app must be a real directory: $APP_DIRECTORY" >&2
        exit 1
    fi
    if [ ! -f "$APP_DIRECTORY/Makefile" ] || [ -L "$APP_DIRECTORY/Makefile" ]; then
        echo "A repository app builds and tests itself, so it must carry a real Makefile: $APP_DIRECTORY/Makefile" >&2
        exit 1
    fi
    MANIFEST="$APP_DIRECTORY/Cargo.toml"
    APP_ROOT_MANIFEST=1
    if [ ! -f "$MANIFEST" ] || [ -L "$MANIFEST" ]; then
        echo "A repository app must carry a real Cargo manifest: $MANIFEST" >&2
        exit 1
    fi
    if [ ! -x /usr/bin/make ]; then
        HOST_BUILD_REPAIR=$(/usr/bin/python3 -I -B "$ROOT/scripts/host_repair.py" build-driver) || HOST_BUILD_REPAIR="install need build-driver; run python3 scripts/host_requirements.py check --tier install"
        echo "The trusted app build needs /usr/bin/make. Repair: $HOST_BUILD_REPAIR" >&2
        exit 1
    fi
else
    case "$MANIFEST" in
        "$ROOT/Cargo.toml")
            ROOT_MANIFEST=1
            ;;
        "$ROOT/root/Cargo.toml" | "$ROOT/host/"*/Cargo.toml)
            /usr/bin/python3 -I -B "$ROOT/scripts/native_programs.py" --root "$ROOT" "$MANIFEST" || exit 1
            ;;
        "$ROOT/$APPS_LOCATION/"*/Cargo.toml)
            APP_MANIFEST_REMAINDER=${MANIFEST#"$ROOT/$APPS_LOCATION/"}
            APP_MANIFEST_DIRECTORY=${APP_MANIFEST_REMAINDER%/Cargo.toml}
            case "$APP_MANIFEST_DIRECTORY" in
                '' | */*)
                    echo "A trusted app Cargo manifest must stand directly below $APPS_LOCATION/: $MANIFEST" >&2
                    exit 1
                    ;;
            esac
            if [ ! -d "$ROOT/$APPS_LOCATION/$APP_MANIFEST_DIRECTORY" ] || [ -L "$ROOT/$APPS_LOCATION/$APP_MANIFEST_DIRECTORY" ]; then
                echo "A trusted app package directory must be a real directory: $ROOT/$APPS_LOCATION/$APP_MANIFEST_DIRECTORY" >&2
                exit 1
            fi
            APP_ROOT_MANIFEST=1
            ;;
        "$ROOT/target/footage-changes/"*/Cargo.toml)
            # make footage's copy N-APP of SeedDesk's own app APP with a demo
            # script's `change` applied (scripts/footage.py, prepare_changes):
            # the recording request may write only below target/, and builds
            # the copy for its recording alone. It is built, never tested,
            # formatted or locked. Its manifest and lockfile are the app's own,
            # byte for byte, so the dependency precheck judges the app's.
            if [ "$CARGO_COMMAND" != build ]; then
                echo "A footage change of an app is only built: $MANIFEST" >&2
                exit 1
            fi
            APP_MANIFEST_DIRECTORY=${MANIFEST#"$ROOT/target/footage-changes/"}
            APP_MANIFEST_DIRECTORY=${APP_MANIFEST_DIRECTORY%/Cargo.toml}
            case "$APP_MANIFEST_DIRECTORY" in
                '' | */*)
                    echo "A footage change of an app must stand directly below target/footage-changes/: $MANIFEST" >&2
                    exit 1
                    ;;
            esac
            if [ ! -d "$ROOT/target/footage-changes/$APP_MANIFEST_DIRECTORY" ] ||
               [ -L "$ROOT/target/footage-changes/$APP_MANIFEST_DIRECTORY" ] ||
               [ -L "$ROOT/target/footage-changes" ] || [ -L "$ROOT/target" ]; then
                echo "A footage change of an app must be a real directory: $ROOT/target/footage-changes/$APP_MANIFEST_DIRECTORY" >&2
                exit 1
            fi
            FOOTAGE_CHANGED_APP="$ROOT/$APPS_LOCATION/${APP_MANIFEST_DIRECTORY#*-}"
            if [ "${APP_MANIFEST_DIRECTORY#*-}" = "$APP_MANIFEST_DIRECTORY" ] ||
               [ ! -d "$FOOTAGE_CHANGED_APP" ] || [ -L "$FOOTAGE_CHANGED_APP" ] ||
               ! /usr/bin/cmp -s -- "$FOOTAGE_CHANGED_APP/Cargo.toml" "$MANIFEST" ||
               ! /usr/bin/cmp -s -- "$FOOTAGE_CHANGED_APP/Cargo.lock" "${MANIFEST%/Cargo.toml}/Cargo.lock"; then
                echo "A footage change of an app keeps the manifest and lockfile of the app below $APPS_LOCATION/ it copies: $MANIFEST" >&2
                exit 1
            fi
            DEPENDENCY_MANIFEST="$FOOTAGE_CHANGED_APP/Cargo.toml"
            APP_MANIFEST_DIRECTORY=
            APP_ROOT_MANIFEST=1
            ;;
        "$ROOT/crates/apps/"*/Cargo.toml)
            if [ "$CARGO_COMMAND" != fmt ] && [ "$CARGO_COMMAND" != metadata ] &&
               [ "$CARGO_COMMAND" != tree ] && [ "$CARGO_COMMAND" != lock ] &&
               [ "$CARGO_COMMAND" != test ] && [ "$CARGO_COMMAND" != clippy ]; then
                echo "A shared application crate manifest may only be used for formatting, checked dependency metadata, its own lockfile, its locked tests, or Clippy: $MANIFEST" >&2
                exit 1
            fi
            RESOLVED_APP_SHARED_MANIFEST=$(/usr/bin/realpath -e -- "$MANIFEST") || {
                echo "A shared application crate manifest is unavailable: $MANIFEST" >&2
                exit 1
            }
            if [ "$RESOLVED_APP_SHARED_MANIFEST" != "$MANIFEST" ] ||
               [ ! -f "$MANIFEST" ] || [ -L "$MANIFEST" ]; then
                echo "A shared application crate manifest must be a real canonical file below $ROOT/crates/apps: $MANIFEST" >&2
                exit 1
            fi
            APP_SHARED_REMAINDER=${MANIFEST#"$ROOT/crates/apps/"}
            APP_MANIFEST_DIRECTORY="shared/${APP_SHARED_REMAINDER%/Cargo.toml}"
            if { [ "$CARGO_COMMAND" = test ] || [ "$CARGO_COMMAND" = clippy ]; } &&
               { [ ! -f "${MANIFEST%/Cargo.toml}/Cargo.lock" ] || [ -L "${MANIFEST%/Cargo.toml}/Cargo.lock" ]; }; then
                echo "A shared package's own tests or Clippy need its own regular lockfile. Write it with: ./scripts/cargo.sh --manifest-path $MANIFEST lock" >&2
                exit 1
            fi
            ;;
        */Cargo.toml)
            if admit_repository_app "$(/usr/bin/dirname -- "$MANIFEST")"; then
                MANIFEST="$ROOT/$REPOSITORY_APP_PATH/Cargo.toml"
                APP_ROOT_MANIFEST=1
            else
                echo "The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app: $MANIFEST" >&2
                exit 1
            fi
            ;;
        *)
            echo "The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app: $MANIFEST" >&2
            exit 1
            ;;
    esac
    if [ ! -f "$MANIFEST" ] || [ -L "$MANIFEST" ]; then
        echo "The trusted Cargo manifest must be a real regular file: $MANIFEST" >&2
        exit 1
    fi
    if [ "$CARGO_COMMAND" = test ]; then
        # A dependency package with dev dependencies cannot be tested as a
        # nonmember in an app's workspace. Its own generated lockfile covers
        # the real dev graph; app builds keep covering the production graph.
        # Outside the package's own manifest no feature flags may be passed
        # (app_api.py refuses them), and standalone shared workspaces run
        # their tests with all features enabled; enable them after the
        # shared-test receipt check so that check sees the original arguments.
        SHARED_TEST_MANIFEST=$(/usr/bin/python3 -I -B "$ROOT/scripts/app_api.py" test-manifest \
            --root "$ROOT" --manifest "$MANIFEST" -- "$@") || exit 1
        if [ "$SHARED_TEST_MANIFEST" != "$MANIFEST" ]; then
            if [ "$APP_ROOT_MANIFEST" -eq 1 ]; then
                SHARED_TEST_APP_MANIFEST=$MANIFEST
            fi
            SHARED_TEST_ALL_FEATURES=1
            MANIFEST=$SHARED_TEST_MANIFEST
            ROOT_MANIFEST=0
            APP_ROOT_MANIFEST=0
            REPOSITORY_APP_PATH=
            REPOSITORY_DEPENDENCY_POLICY=1
            APP_SHARED_REMAINDER=${MANIFEST#"$ROOT/crates/apps/"}
            APP_MANIFEST_DIRECTORY="shared/${APP_SHARED_REMAINDER%/Cargo.toml}"
            echo "Testing the shared package in its own locked workspace: $MANIFEST"
        fi
    fi
    if [ "$BUILD_ID_SET" -eq 1 ] && [ "$ROOT_MANIFEST" -ne 1 ]; then
        echo "Only SeedDesk's root workspace may receive a generation build ID." >&2
        exit 1
    fi
    if [ "$CARGO_COMMAND" != fmt ] && { [ "$ROOT_MANIFEST" -ne 1 ] || [ "$BUILD_ID_SET" -ne 1 ]; }; then
        # The checkout's own identity: what an app build stamps into its
        # executables, and what the programs a root check runs -- its test
        # executables -- are told they belong to, since nothing stamped
        # them. A root release build names its identity explicitly instead.
        # A root check of a tree that is no Git checkout hands nothing down,
        # and its programs answer as unidentified. An app of an asset repository
        # is identified by its own repository's revision.
        IDENTITY_ROOT=$ROOT
        if [ -n "$REPOSITORY_APP_PATH" ]; then
            IDENTITY_ROOT="$ROOT/$REPOSITORY_APP_PATH"
        fi
        if CHECKOUT_BUILD_ID=$(/usr/bin/git -C "$IDENTITY_ROOT" rev-parse --verify HEAD 2>/dev/null); then
            CHECKOUT_BUILD_STATUS=$(/usr/bin/git -C "$IDENTITY_ROOT" status --porcelain --untracked-files=normal)
            if [ -n "$CHECKOUT_BUILD_STATUS" ]; then
                CHECKOUT_BUILD_ID="$CHECKOUT_BUILD_ID-dirty"
            fi
        elif [ "$ROOT_MANIFEST" -ne 1 ]; then
            echo "The repository revision naming this app build could not be determined." >&2
            exit 1
        else
            CHECKOUT_BUILD_ID=
        fi
        if [ "$ROOT_MANIFEST" -ne 1 ]; then
            APP_BUILD_ID=$CHECKOUT_BUILD_ID
            # The SeedDesk revision whose shared crates the app compiles with,
            # which its test executables are told as their shared build
            # identity: this checkout's, the very same identity for one of
            # SeedDesk's own apps.
            APP_SHARED_BUILD_ID=$APP_BUILD_ID
            if [ "$IDENTITY_ROOT" != "$ROOT" ]; then
                if APP_SHARED_BUILD_ID=$(/usr/bin/git -C "$ROOT" rev-parse --verify HEAD 2>/dev/null); then
                    APP_SHARED_BUILD_STATUS=$(/usr/bin/git -C "$ROOT" status --porcelain --untracked-files=normal)
                    if [ -n "$APP_SHARED_BUILD_STATUS" ]; then
                        APP_SHARED_BUILD_ID="$APP_SHARED_BUILD_ID-dirty"
                    fi
                else
                    APP_SHARED_BUILD_ID=
                fi
            fi
        fi
    fi
fi
if [ -n "$APP_CARGO_JOBS" ] &&
   { [ "$APP_ROOT_MANIFEST" -ne 1 ] || [ "$ROOT_MANIFEST" -eq 1 ]; }; then
    echo "A bounded Cargo worker budget belongs only to one repository application." >&2
    exit 1
fi
if [ -n "$RUST_COVERAGE_PROFILE_DIRECTORY" ]; then
    if [ "$ROOT_MANIFEST" -ne 1 ] || [ "$BUILD_ID_SET" -eq 1 ]; then
        echo "Rust source coverage belongs only to a non-production root-workspace test command." >&2
        exit 1
    fi
    COVERAGE_PARENT="$ROOT/.artifacts/feature-coverage"
    if [ ! -d "$RUST_COVERAGE_PROFILE_DIRECTORY" ] || \
       [ -L "$RUST_COVERAGE_PROFILE_DIRECTORY" ] || \
       [ -L "$ROOT/.artifacts" ] || [ -L "$COVERAGE_PARENT" ]; then
        echo "The Rust source-coverage profile directory must be a real directory in this checkout's ignored coverage output." >&2
        exit 1
    fi
    RESOLVED_COVERAGE_PROFILE_DIRECTORY=$(/usr/bin/realpath -e -- "$RUST_COVERAGE_PROFILE_DIRECTORY") || {
        echo "The Rust source-coverage profile directory is unavailable." >&2
        exit 1
    }
    RESOLVED_COVERAGE_PARENT=$(/usr/bin/realpath -e -- "$COVERAGE_PARENT") || {
        echo "The Rust source-coverage output parent is unavailable." >&2
        exit 1
    }
    case "$RESOLVED_COVERAGE_PROFILE_DIRECTORY" in
        "$RESOLVED_COVERAGE_PARENT"/*) ;;
        *)
            echo "The Rust source-coverage profile directory must stay below this checkout's ignored coverage output." >&2
            exit 1
            ;;
    esac
    if [ -L "$TARGET_DIRECTORY" ]; then
        echo "The Rust source-coverage target directory must not be a symbolic link." >&2
        exit 1
    fi
    RESOLVED_COVERAGE_TARGET_DIRECTORY=$(/usr/bin/realpath -m -- "$TARGET_DIRECTORY") || {
        echo "The Rust source-coverage target directory is unavailable." >&2
        exit 1
    }
    case "$RESOLVED_COVERAGE_TARGET_DIRECTORY" in
        "$RESOLVED_COVERAGE_PARENT"/*) ;;
        *)
            echo "The Rust source-coverage target directory must stay below this checkout's ignored coverage output." >&2
            exit 1
            ;;
    esac
    case "$RESOLVED_COVERAGE_TARGET_DIRECTORY" in
        "$RESOLVED_COVERAGE_PROFILE_DIRECTORY" | "$RESOLVED_COVERAGE_PROFILE_DIRECTORY"/*)
            echo "The Rust source-coverage target and raw-profile directories must be separate." >&2
            exit 1
            ;;
    esac
    case "$RESOLVED_COVERAGE_PROFILE_DIRECTORY" in
        "$RESOLVED_COVERAGE_TARGET_DIRECTORY"/*)
            echo "The Rust source-coverage target and raw-profile directories must be separate." >&2
            exit 1
            ;;
    esac
    TARGET_DIRECTORY=$RESOLVED_COVERAGE_TARGET_DIRECTORY
    RUST_COVERAGE_PROFILE_DIRECTORY=$RESOLVED_COVERAGE_PROFILE_DIRECTORY
fi

# What Cargo is told: this checkout's own paths, or, for a checked test build
# that names its relocatable root, the same paths through that link. The link
# must be the one scripts/checked_test_reuse.py makes for this checkout --
# directly below target/seeddesk-checked-tests/.relocatable, naming exactly
# this checkout -- and only a checked compilation (a test, or a build of fault
# executables) of a manifest and a target below this checkout takes one.
# Nothing else in this wrapper changes: the manifest and dependency checks,
# the identity and the caches read the checkout by its real name.
CARGO_ROOT=$ROOT
CARGO_MANIFEST=$MANIFEST
CARGO_TARGET_DIRECTORY=$TARGET_DIRECTORY
if [ -n "$RELOCATABLE_ROOT" ]; then
    if [ -n "$APP_DIRECTORY" ] || [ "$BUILD_ID_SET" -eq 1 ] ||
       { [ "$CARGO_COMMAND" != test ] &&
         { [ "$CARGO_COMMAND" != build ] || [ "$FAULT_EXECUTABLES" -ne 1 ]; }; } ||
       [ -n "$RUST_COVERAGE_PROFILE_DIRECTORY" ]; then
        echo "A relocatable root belongs only to a checked test compilation." >&2
        exit 1
    fi
    case "$RELOCATABLE_ROOT" in
        "$ROOT/target/seeddesk-checked-tests/.relocatable/"r*)
            RELOCATABLE_NAME=${RELOCATABLE_ROOT#"$ROOT/target/seeddesk-checked-tests/.relocatable/"}
            case "$RELOCATABLE_NAME" in
                *[!r]*)
                    echo "The relocatable root is not this checkout's checked-test link: $RELOCATABLE_ROOT" >&2
                    exit 1
                    ;;
            esac
            ;;
        *)
            echo "The relocatable root is not this checkout's checked-test link: $RELOCATABLE_ROOT" >&2
            exit 1
            ;;
    esac
    if [ ! -L "$RELOCATABLE_ROOT" ] ||
       [ "$(/usr/bin/realpath -e -- "$RELOCATABLE_ROOT")" != "$(/usr/bin/realpath -e -- "$ROOT")" ]; then
        echo "The relocatable root must be a link naming this checkout: $RELOCATABLE_ROOT" >&2
        exit 1
    fi
    case "$MANIFEST" in
        "$ROOT/"*) ;;
        *)
            echo "A relocatable test compilation names a manifest below this checkout: $MANIFEST" >&2
            exit 1
            ;;
    esac
    case "$TARGET_DIRECTORY" in
        "$ROOT/"*) ;;
        *)
            echo "A relocatable test compilation names a target below this checkout: $TARGET_DIRECTORY" >&2
            exit 1
            ;;
    esac
    CARGO_ROOT=$RELOCATABLE_ROOT
    CARGO_MANIFEST="$RELOCATABLE_ROOT${MANIFEST#"$ROOT"}"
    CARGO_TARGET_DIRECTORY="$RELOCATABLE_ROOT${TARGET_DIRECTORY#"$ROOT"}"
fi

# The build identity of the executables a build produced, stamped into each
# of them after linking by scripts/build_identity.py: every SeedDesk
# executable reserves a slot for it in its own image and reads it from there
# when it runs. Nothing compiles it in, so a commit that changes no source
# recompiles nothing, and a copy of an executable carries its identity along.
# Cargo links its unstamped linker output into the profile directory again at
# every build, even one that compiled nothing, so a build stamps every time;
# the stamper replaces a file through a copy and a rename, so a running
# instance keeps the image it started from, leaves alone a file that already
# names the identity, and puts back by a hard link the stamp it already made
# of the same linker output instead of writing it again.
stamp_build_id() {
    if ! /usr/bin/python3 -I -B "$ROOT/scripts/build_identity.py" stamp \
        --build-id "$2" -- "$1"; then
        echo "The build identity could not be stamped into $1." >&2
        exit 1
    fi
}

# Every SeedDesk executable a root build left at the top of a Cargo profile
# directory, excluding the declared runtime data assets, whose executable
# mode lets them cross the flat runtime transport. A build that selects
# one binary leaves the others as an earlier build left them, and one built
# before executables reserved a slot cannot be stamped: everything this
# revision builds reserves one, so such a file is a leftover, not a product of
# this build, and is left as it is. Whoever probes it refuses it.
stamp_build_ids() {
    stamp_directory=$1
    stamp_identity=$2
    [ -d "$stamp_directory" ] || return 0
    stamp_data_assets=$(/usr/bin/python3 -B "$ROOT/scripts/runtime_assets.py" names)
    set --
    for stamp_candidate in "$stamp_directory"/seeddesk*; do
        [ -f "$stamp_candidate" ] && [ -x "$stamp_candidate" ] || continue
        case " $stamp_data_assets " in
            *" ${stamp_candidate##*/} "*) continue ;;
        esac
        case "$stamp_candidate" in
            *.tmp-*) continue ;;
        esac
        set -- "$@" "$stamp_candidate"
    done
    [ "$#" -gt 0 ] || return 0
    if ! /usr/bin/python3 -I -B "$ROOT/scripts/build_identity.py" stamp \
        --build-id "$stamp_identity" --skip-without-slot -- "$@"; then
        echo "The build identity could not be stamped into the executables under $stamp_directory." >&2
        exit 1
    fi
}

# Match Cargo's explicit diagnostic profiles as well as its defaults. Stop at
# libtest's separator: a test filter named --release cannot select a profile.
cargo_profile_directory() {
    profile_next=
    for profile_argument in "$@"; do
        if [ -n "$profile_next" ]; then
            case "$profile_argument" in dev | test) echo debug ;; *) echo "$profile_argument" ;; esac
            return
        fi
        case "$profile_argument" in
            --) break ;;
            --release | --profile=release) echo release; return ;;
            --profile) profile_next=1 ;;
            --profile=dev | --profile=test) echo debug; return ;;
            --profile=*) echo "${profile_argument#--profile=}"; return ;;
        esac
    done
    echo debug
}

# Fault executables are a release compilation of the root workspace under the
# checked-test policy, stamped later with their fault identity rather than
# here with a production one.
if [ "$FAULT_EXECUTABLES" -eq 1 ]; then
    if [ -n "$APP_DIRECTORY" ] || [ "$ROOT_MANIFEST" -ne 1 ] || [ "$BUILD_ID_SET" -eq 1 ] ||
       [ -n "$RUST_COVERAGE_PROFILE_DIRECTORY" ] ||
       { [ "$CARGO_COMMAND" != test ] && [ "$CARGO_COMMAND" != build ]; } ||
       [ "$(cargo_profile_directory "$@")" != release ]; then
        echo "--fault-executables names a release test or build of the root workspace, without a build identity." >&2
        exit 1
    fi
fi

if [ -n "$APP_FORMAT_RECEIPT_PATH" ] &&
   [ -z "$APP_DIRECTORY" ] && [ "$APP_ROOT_MANIFEST" -ne 1 ]; then
    echo "A coordinated app-format receipt must name one repository application's root manifest." >&2
    exit 1
fi
if [ -n "$APP_SHARED_TEST_RECEIPT_PATH" ] &&
   [ -z "$APP_DIRECTORY" ] && [ "$APP_ROOT_MANIFEST" -ne 1 ] &&
   [ -z "$SHARED_TEST_APP_MANIFEST" ]; then
    echo "A coordinated shared-test receipt must name one repository application's root manifest." >&2
    exit 1
fi
if [ -n "$APP_FORMAT_RECEIPT_PATH" ] &&
   [ -z "$APP_DIRECTORY" ] && [ "$CARGO_COMMAND" = fmt ]; then
    if [ "$#" -ne 3 ] || [ "$1" != --all ] ||
       [ "$2" != -- ] || [ "$3" != --check ]; then
        echo "The app Makefile's coordinated format command changed; refusing to skip a different formatting request." >&2
        exit 1
    fi
    RECEIPT_PATH=$APP_FORMAT_RECEIPT_PATH
    if ! IFS= read -r APP_FORMAT_RECEIPT <"$RECEIPT_PATH"; then
        echo "The coordinated app-format receipt was empty or had already been used." >&2
        exit 1
    fi
    if IFS= read -r APP_FORMAT_RECEIPT_EXTRA <"$RECEIPT_PATH"; then
        echo "The coordinated app-format receipt contained unexpected extra data." >&2
        exit 1
    fi
    EXPECTED_APP_FORMAT_RECEIPT=$(printf 'seeddesk-app-format-v1\t%s' "$MANIFEST")
    if [ "$APP_FORMAT_RECEIPT" != "$EXPECTED_APP_FORMAT_RECEIPT" ]; then
        echo "The coordinated app-format receipt belongs to a different application." >&2
        exit 1
    fi
    # The coordinator issued this one-shot receipt only after checking every
    # shared app crate and every package owned by this app.  Returning here
    # avoids only the Makefile's duplicate `cargo fmt --all`; the literal
    # test-all goal continues with Clippy, tests, and its release build.
    exit 0
fi
if [ -n "$APP_SHARED_TEST_RECEIPT_PATH" ] &&
   [ -z "$APP_DIRECTORY" ] && [ "$CARGO_COMMAND" = test ] &&
   [ "$#" -eq 4 ] && [ "$1" = --release ] && [ "$2" = --locked ] && [ "$3" = -p ]; then
    SHARED_TEST_PACKAGE=$4
    case "$SHARED_TEST_PACKAGE" in
        '' | *[!A-Za-z0-9_.-]*)
            echo "The app Makefile named an invalid shared package test." >&2
            exit 1
            ;;
    esac
    SHARED_TEST_RECEIPT_VERSION=
    SHARED_TEST_RECEIPT_MANIFEST=
    SHARED_TEST_FOUND=0
    SHARED_TEST_LINE=0
    while IFS= read -r SHARED_TEST_VALUE; do
        SHARED_TEST_LINE=$((SHARED_TEST_LINE + 1))
        case "$SHARED_TEST_LINE" in
            1) SHARED_TEST_RECEIPT_VERSION=$SHARED_TEST_VALUE ;;
            2) SHARED_TEST_RECEIPT_MANIFEST=$SHARED_TEST_VALUE ;;
            *)
                case "$SHARED_TEST_VALUE" in
                    '' | *[!A-Za-z0-9_.-]*)
                        echo "The coordinated shared-test receipt is malformed." >&2
                        exit 1
                        ;;
                esac
                if [ "$SHARED_TEST_VALUE" = "$SHARED_TEST_PACKAGE" ]; then
                    SHARED_TEST_FOUND=1
                fi
                ;;
        esac
    done <"$APP_SHARED_TEST_RECEIPT_PATH"
    if [ "$SHARED_TEST_RECEIPT_VERSION" != seeddesk-app-shared-tests-release-v2 ] ||
       [ "$SHARED_TEST_RECEIPT_MANIFEST" != "${SHARED_TEST_APP_MANIFEST:-$MANIFEST}" ] ||
       [ "$SHARED_TEST_LINE" -lt 3 ]; then
        echo "The coordinated shared-test receipt belongs to a different application or contract." >&2
        exit 1
    fi
    if [ "$SHARED_TEST_FOUND" -eq 1 ]; then
        echo "Shared package $SHARED_TEST_PACKAGE already passed for this app's exact resolved graph."
        exit 0
    fi
fi
if [ "$SHARED_TEST_ALL_FEATURES" -eq 1 ]; then
    set -- --all-features "$@"
fi
# The exact Rust release this checkout builds with: the one channel line of
# its own rust-toolchain.toml, read with the pattern scripts/rust_toolchain.py
# applies to the same line. Every rustup call below names this release, so
# neither the account's `stable` nor its default nor any directory's selector
# chooses the compiler, and a newer release reaches a build only as a commit
# that changes the pin.
RUST_TOOLCHAIN_FILE="$ROOT/rust-toolchain.toml"
RUST_TOOLCHAIN_READER="$ROOT/scripts/rust_toolchain.py"
case "$MANIFEST" in
    "$ROOT/root/Cargo.toml")
        RUST_TOOLCHAIN_FILE="$ROOT/root/rust-toolchain.toml"
        RUST_TOOLCHAIN_READER="$ROOT/root/scripts/rust_toolchain.py"
        ;;
esac
RUST_TOOLCHAIN=
if [ -f "$RUST_TOOLCHAIN_FILE" ] && [ ! -L "$RUST_TOOLCHAIN_FILE" ]; then
    RUST_TOOLCHAIN=$(/usr/bin/sed -n 's/^channel = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p' "$RUST_TOOLCHAIN_FILE")
fi
case "$RUST_TOOLCHAIN" in
    '' | *[!0-9.]*)
        echo "This checkout names no exact Rust release: $RUST_TOOLCHAIN_FILE must hold one line such as channel = \"1.97.1\"." >&2
        exit 1
        ;;
esac

# The Merge Manager declares its independently installed, read-only store.
# Keep this selection through the cleared compiler environment and nested app
# invocations. A missing protected store refuses; it never selects the account.
TOOLCHAIN_RUSTUP_HOME=
TOOLCHAIN_BIN_PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
if [ -n "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}" ]; then
    case "$SEEDDESK_MERGE_TOOLCHAIN_ROOT" in
        /*) ;;
        *) echo "The protected Rust toolchain path must be absolute." >&2; exit 1 ;;
    esac
    TOOLCHAIN_RUSTUP_HOME="$SEEDDESK_MERGE_TOOLCHAIN_ROOT/rustup"
    if [ ! -d "$TOOLCHAIN_RUSTUP_HOME/toolchains" ] || [ ! -f "$SEEDDESK_MERGE_TOOLCHAIN_ROOT/ready.json" ]; then
        echo "The pinned protected Rust installation is missing; refusing to use the account toolchain." >&2
        exit 1
    fi
    RUSTUP_HOME=$TOOLCHAIN_RUSTUP_HOME
    RUSTUP_AUTO_INSTALL=0
    export RUSTUP_HOME RUSTUP_AUTO_INSTALL
fi

# The trusted Rust toolchain selector: the first root-owned, package-owned
# rustup config/rustup-selector.json names, verified by scripts/rust_toolchain.py,
# which every Python caller uses too. RUSTUP is what runs. RUSTUP_ARGV0 is set
# only for a multi-call program that is rustup under another name, such as
# Fedora's rustup-init; then the verified RUSTUP_LAUNCHER runs it under that
# name with the RUSTUP_LAUNCH script, so every rustup call below is
#   ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" ...
# and an argv-carrying runner can exec it as one command line.
if ! RUSTUP_SELECTION=$(/usr/bin/python3 -I -B "$RUST_TOOLCHAIN_READER" selector); then
    HOST_TOOLCHAIN_REPAIR=$(/usr/bin/python3 -I -B "$ROOT/scripts/host_repair.py" rust-toolchain) || HOST_TOOLCHAIN_REPAIR="install need rust-toolchain; run python3 scripts/host_requirements.py check --tier install"
    echo "The trusted Rust toolchain selector is missing or not protected. Repair: sudo make run-fast, or $HOST_TOOLCHAIN_REPAIR, then scripts/cargo.sh install-toolchain as yourself. Verify: scripts/cargo.sh version" >&2
    exit 1
fi
# Command substitution drops the empty trailing lines of a selector that runs
# under its own name, so those reads meet the end of input and stay empty.
RUSTUP_ARGV0=
RUSTUP_LAUNCHER=
RUSTUP_LAUNCH=
{ IFS= read -r RUSTUP; IFS= read -r RUSTUP_ARGV0 || :; IFS= read -r RUSTUP_LAUNCHER || :; IFS= read -r RUSTUP_LAUNCH || :; } <<EOF
$RUSTUP_SELECTION
EOF

# Installing the toolchain every build here selects is this wrapper's job as
# well, so it stays the one script that names the toolchain selector:
# scripts/install-host-dependencies.sh asks for it, as the account that
# builds, on a machine that has never built SeedDesk. The pinned release is
# installed beside every other toolchain, with the profile, components and any
# targets its file declares, by scripts/rust_toolchain.py from /, so no directory's
# toolchain file chooses another. An account without a default toolchain gets
# this one, so cargo works in its own terminal too; a default the person chose
# is left alone.
if [ "$CARGO_COMMAND" = install-toolchain ]; then
    if [ -n "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}" ]; then
        echo "The protected Rust toolchain is installed by the host Merge Manager before validation." >&2
        exit 1
    fi
    [ "$#" -eq 0 ] || usage
    cd /
    /usr/bin/python3 -I -B "$ROOT/scripts/rust_toolchain.py" install --root "$ROOT"
    if ! ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" default >/dev/null 2>&1; then
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" default "$RUST_TOOLCHAIN"
    fi
    exit 0
fi

# Every test executable runs through the one Rust test boundary — its own
# disposable home and the gate's observers — whether or not a Test Worker Pool
# is reachable: a copy of these scripts outside any Git repository has none
# and still tests the same way. Background work was admitted as a whole by the
# pool; a foreground launch or restart build runs its tests under its own
# supervisor.
RUST_COMPILER_VERSION=$(RUSTUP_AUTO_INSTALL=0 ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" rustc -vV 2>/dev/null) || {
    echo "Rust $RUST_TOOLCHAIN, the release this checkout's rust-toolchain.toml pins, is not installed for $(/usr/bin/id -un). Repair: scripts/cargo.sh install-toolchain, as yourself and not with sudo. Verify: scripts/cargo.sh version" >&2
    exit 1
}
RUST_HOST_TRIPLE=$(printf '%s\n' "$RUST_COMPILER_VERSION" | /usr/bin/sed -n 's/^host: //p')
case "$RUST_HOST_TRIPLE" in
    '' | *[!A-Za-z0-9_.-]*)
        echo "The trusted Rust toolchain returned an invalid host triple for its test runner: $RUST_HOST_TRIPLE" >&2
        exit 1
        ;;
esac
if [ -n "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}" ]; then
    TOOLCHAIN_BIN_PATH="$TOOLCHAIN_RUSTUP_HOME/toolchains/$RUST_TOOLCHAIN-$RUST_HOST_TRIPLE/bin:$TOOLCHAIN_BIN_PATH"
fi
RUST_TEST_RUNNER_VARIABLE=CARGO_TARGET_$(printf '%s' "$RUST_HOST_TRIPLE" | \
    /usr/bin/tr 'abcdefghijklmnopqrstuvwxyz-' 'ABCDEFGHIJKLMNOPQRSTUVWXYZ_')_RUNNER
RESOURCE_TEST_RUNNER="$ROOT/scripts/rust_test_runtime.py"
if [ "${SEEDDESK_RESOURCE_CLASS:-background}" = foreground ]; then
    RESOURCE_TEST_RUNNER="$ROOT/scripts/resource_rust_test.py"
fi
RESOURCE_TEST_RUNNER_ASSIGNMENT="$RUST_TEST_RUNNER_VARIABLE=/usr/bin/python3 $RESOURCE_TEST_RUNNER"

# Cargo walks ancestors of its current directory, and rustup also considers
# local selectors there. Root is configuration-free on a supported host and
# cannot be populated by a proposal or an unprivileged desktop process.
for CONTROL in /.cargo/config /.cargo/config.toml /rust-toolchain /rust-toolchain.toml; do
    if [ -e "$CONTROL" ] || [ -L "$CONTROL" ]; then
        echo "The trusted Rust invocation directory is not configuration-free: $CONTROL exists." >&2
        exit 1
    fi
done

INVOKING_UID=$(/usr/bin/id -u)
INVOKING_USER=$(/usr/bin/id -un)
PASSWD_ENTRY=$(/usr/bin/getent passwd "$INVOKING_UID") || {
    echo "Could not resolve the invoking account for trusted Rust toolchain state." >&2
    exit 1
}
TRUSTED_HOME=$(printf '%s\n' "$PASSWD_ENTRY" | /usr/bin/cut -d: -f6)
case "$TRUSTED_HOME" in
    /*) ;;
    *)
        echo "The invoking account has no absolute home directory." >&2
        exit 1
        ;;
esac
if [ -z "$TOOLCHAIN_RUSTUP_HOME" ]; then
    TOOLCHAIN_RUSTUP_HOME="$TRUSTED_HOME/.rustup"
fi
if [ "$TRUSTED_HOME" = / ] || [ ! -d "$TOOLCHAIN_RUSTUP_HOME" ]; then
    echo "The invoking account has no usable rustup toolchain store at $TRUSTED_HOME/.rustup. Repair: scripts/cargo.sh install-toolchain, as that account and not with sudo. Verify: test -d $TRUSTED_HOME/.rustup" >&2
    exit 1
fi
# On Linux `rustup run` puts only the cargo home's bin first, and cargo looks
# rustc and its other tools up by name. A rustup that runs under its own name
# comes with proxies for them beside it; a multi-call selector run under
# another name, Fedora's rustup-init, comes with none, so the toolchain's own
# bin directory goes first (scripts/rust_toolchain.py run_path).
if [ -n "$RUSTUP_ARGV0" ] && [ -z "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}" ]; then
    TOOLCHAIN_BIN_PATH="$TOOLCHAIN_RUSTUP_HOME/toolchains/$RUST_TOOLCHAIN-$RUST_HOST_TRIPLE/bin:$TOOLCHAIN_BIN_PATH"
fi
if [ "$RUST_TOOLCHAIN_FILE" = "$ROOT/rust-toolchain.toml" ] &&
   /usr/bin/grep -Eq '^[[:space:]]*targets[[:space:]]*=' "$RUST_TOOLCHAIN_FILE"; then
    PINNED_TARGETS=$(/usr/bin/python3 -I -B "$ROOT/scripts/rust_toolchain.py" targets --root "$ROOT") || exit 1
    if [ -n "$PINNED_TARGETS" ]; then
        while IFS= read -r PINNED_TARGET; do
            [ -n "$PINNED_TARGET" ] || continue
            if [ ! -d "$TOOLCHAIN_RUSTUP_HOME/toolchains/$RUST_TOOLCHAIN-$RUST_HOST_TRIPLE/lib/rustlib/$PINNED_TARGET/lib" ]; then
                if [ -n "${SEEDDESK_MERGE_TOOLCHAIN_ROOT:-}" ]; then
                    echo "The protected Rust $RUST_TOOLCHAIN installation is missing pinned target $PINNED_TARGET; refusing to use the account toolchain." >&2
                else
                    echo "Rust $RUST_TOOLCHAIN is missing pinned target $PINNED_TARGET for $INVOKING_USER. Repair: scripts/cargo.sh install-toolchain, as yourself and not with sudo. Verify: scripts/cargo.sh version" >&2
                fi
                exit 1
            fi
        done <<EOF
$PINNED_TARGETS
EOF
    fi
fi

# Cargo must never resolve or execute dependency code until every exact
# crates.io version in the selected lockfile, including transitives, has passed
# SeedDesk's public-record policy. An authoritative gate asks its live,
# attempt-scoped authority first; that authority holds successes outside every
# candidate-writable target tree and independently binds them to the exact lock,
# policy inputs, and root-or-app identity. Standalone and focused commands keep
# the short exact-lock target cache. Both paths run with no inherited proxy,
# Python, certificate, or user-site configuration.
DEPENDENCY_SECURITY_SCRIPT="$ROOT/scripts/dependency_security.py"
DEPENDENCY_SECURITY_ATTEMPT_SCRIPT="$ROOT/scripts/dependency_security_attempt.py"
DEPENDENCY_SECURITY_ENABLED=0
if [ -f "$DEPENDENCY_SECURITY_SCRIPT" ] && [ ! -L "$DEPENDENCY_SECURITY_SCRIPT" ] && \
   [ -f "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" ] && [ ! -L "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" ]; then
    DEPENDENCY_SECURITY_ENABLED=1
elif [ -e "$DEPENDENCY_SECURITY_SCRIPT" ] || [ -L "$DEPENDENCY_SECURITY_SCRIPT" ] || \
     [ -e "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" ] || [ -L "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" ]; then
    echo "The dependency security helpers must both be real regular files." >&2
    exit 1
elif [ -f "$ROOT/crates/seeddesk-desktop/src/main.rs" ] || [ -f "$ROOT/crates/seeddesk-mutator/src/main.rs" ]; then
    echo "SeedDesk's dependency security helpers are missing." >&2
    exit 1
fi
# An asset repository whose seeddesk-app-repository.toml says
# dependency_policy = false keeps its own dependencies: none of this applies.
if [ "$DEPENDENCY_SECURITY_REQUIRED" -eq 1 ] && [ "$DEPENDENCY_SECURITY_ENABLED" -eq 1 ] &&
   [ "$REPOSITORY_DEPENDENCY_POLICY" -eq 1 ]; then
    if [ -z "$APP_DIRECTORY" ]; then
        LOCKFILE_ENFORCED=0
        for ARGUMENT in "$@"; do
            case "$ARGUMENT" in
                --locked | --frozen)
                    LOCKFILE_ENFORCED=1
                    ;;
            esac
        done
        if [ "$LOCKFILE_ENFORCED" -ne 1 ]; then
            set -- --locked "$@"
        fi
    fi
    # Only the crate verdicts a gate runner server's job was sent cross the
    # cleared environment: there the precheck judges with them and never
    # downloads crates.io's database dump (scripts/crate_standing.py).
    if [ "$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" = 1 ]; then
        /usr/bin/env -i \
            PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
            LANG=C.UTF-8 \
            LC_ALL=C.UTF-8 \
            TMPDIR=/tmp \
            TMP=/tmp \
            TEMP=/tmp \
            ${SEEDDESK_CRATE_STANDING_SUPPLIED:+"SEEDDESK_CRATE_STANDING_SUPPLIED=$SEEDDESK_CRATE_STANDING_SUPPLIED"} \
            /usr/bin/python3 -I "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" check \
            --root "$ROOT" \
            --manifest "${DEPENDENCY_MANIFEST:-$MANIFEST}" \
            --required
    else
        /usr/bin/env -i \
            PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
            LANG=C.UTF-8 \
            LC_ALL=C.UTF-8 \
            TMPDIR=/tmp \
            TMP=/tmp \
            TEMP=/tmp \
            ${SEEDDESK_CRATE_STANDING_SUPPLIED:+"SEEDDESK_CRATE_STANDING_SUPPLIED=$SEEDDESK_CRATE_STANDING_SUPPLIED"} \
            /usr/bin/python3 -I "$DEPENDENCY_SECURITY_ATTEMPT_SCRIPT" check \
            --root "$ROOT" \
            --manifest "${DEPENDENCY_MANIFEST:-$MANIFEST}" \
            --cache-directory "$TARGET_DIRECTORY/seeddesk-dependency-security" \
            ${INVOKED_AS_NAMED:+--invoked-as "$INVOKED_AS"} \
            ${ACCEPTING_KNOWN_ADVISORIES:+--accept-known-advisories} \
            ${ACCEPTING_UNREADABLE_AUDITS:+--accept-unreadable-audits}
    fi
fi

# Descriptor 8 is only a sealed locator for the live gate authority, never a
# receipt or secret. Even so, direct Cargo, rustc, tests, and build scripts do
# not receive it. The outer repository-app wrapper keeps it in `make` so later
# trusted wrapper children can ask the authority; each such child closes its
# own copy before starting Cargo.
if [ -z "$APP_DIRECTORY" ]; then
    exec 8<&-
fi

# `lock` writes the lockfile beside the manifest after a path package changed,
# or with --all every lockfile that keeps SeedDesk's dependency policy, and
# --check only says whether one would change (scripts/cargo_lockfile.py).
# Cargo resolves there against a loopback index of the crates.io releases
# SeedDesk's lockfiles already pin and compiles nothing, so the command waits
# for no Test Worker Pool and builds its own Cargo home, the app interface
# included, rather than this wrapper's.
if [ "$CARGO_COMMAND" = lock ]; then
    for LOCK_ARGUMENT in "$@"; do
        case "$LOCK_ARGUMENT" in
            --check | --all | --adopt-exact=*) ;;
            *)
                echo "The lock command takes --check, --all and --adopt-exact=CRATE@VERSION: $LOCK_ARGUMENT" >&2
                usage
                ;;
        esac
    done
    cd /
    exec /usr/bin/env -i \
        HOME="$TRUSTED_HOME" \
        USER="$INVOKING_USER" \
        LOGNAME="$INVOKING_USER" \
        PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        LANG=C.UTF-8 \
        LC_ALL=C.UTF-8 \
        TMPDIR=/tmp \
        TMP=/tmp \
        TEMP=/tmp \
        ${SEEDDESK_APP_REPOSITORIES:+"SEEDDESK_APP_REPOSITORIES=$SEEDDESK_APP_REPOSITORIES"} \
        ${SEEDDESK_CRATE_STANDING_SUPPLIED:+"SEEDDESK_CRATE_STANDING_SUPPLIED=$SEEDDESK_CRATE_STANDING_SUPPLIED"} \
        ${SEEDDESK_MERGE_TOOLCHAIN_ROOT:+"SEEDDESK_MERGE_TOOLCHAIN_ROOT=$SEEDDESK_MERGE_TOOLCHAIN_ROOT"} \
        /usr/bin/python3 -I -B "$ROOT/scripts/cargo_lockfile.py" \
        --root "$ROOT" --manifest "$MANIFEST" "$@"
fi

# Repository apps are independent locked Cargo packages and first-class
# generation artifacts. Root targets consume only the small generated catalog;
# app gates build and stage their own executables separately.
# The catalog is written below the target by its real name and named to the
# compiler by the name Cargo uses for that target.
APP_CATALOG_DIRECTORY="$CARGO_TARGET_DIRECTORY/seeddesk-app-catalog"
APP_CATALOG_SCRIPT="$ROOT/scripts/app_catalog.py"
APP_CATALOG_ENABLED=0
if [ -f "$APP_CATALOG_SCRIPT" ] && [ ! -L "$APP_CATALOG_SCRIPT" ]; then
    APP_CATALOG_ENABLED=1
elif [ -e "$APP_CATALOG_SCRIPT" ] || [ -L "$APP_CATALOG_SCRIPT" ]; then
    echo "The repository app catalog helper must be a real regular file: $APP_CATALOG_SCRIPT" >&2
    exit 1
elif [ -f "$ROOT/crates/seeddesk-desktop/src/main.rs" ] || [ -f "$ROOT/crates/seeddesk-mutator/src/main.rs" ]; then
    echo "SeedDesk's repository app catalog helper is missing: $APP_CATALOG_SCRIPT" >&2
    exit 1
fi
if [ "$ROOT_MANIFEST" -eq 1 ] && [ "$APP_CATALOG_ENABLED" -eq 1 ]; then
    # The generated document names no build, so no build ID is passed here
    # even when this invocation carries one: invocations at different
    # identities share this target and regenerate this one file side by side
    # (generate_compile_input in the helper says why), and the catalog
    # executable adds its own compiled-in identity when it answers.
    case "$CARGO_COMMAND" in
        build | build-app-catalog | check | clippy | metadata | test | tree)
            /usr/bin/python3 "$APP_CATALOG_SCRIPT" generate \
                --root "$ROOT" \
                --target-directory "$TARGET_DIRECTORY"
            ;;
        clean | fmt | version) ;;
    esac
fi

# Every invocation owns its physical cache view, including nested app wrappers
# and commands sharing a Cargo target. Neither setup nor exit may remove a
# sibling's live source tree. A descriptor-relative logical path below keeps
# compiler fingerprints stable without sharing mutable directory ownership.
PRIVATE_CARGO_HOME=$(/usr/bin/mktemp -d "/tmp/seeddesk-cargo-home.$INVOKING_UID.XXXXXXXXXXXX")
cleanup_private_cargo_home() {
    cargo_exit_status=$?
    # A successful run's downloads are kept for the next invocation; see
    # scripts/cargo_cache_view.py. A failed run keeps nothing, and keeping is
    # never allowed to change what this run reports.
    if [ "$cargo_exit_status" -eq 0 ] && [ -n "${KEPT_CARGO_CACHE:-}" ] &&
       [ -d "$PRIVATE_CARGO_HOME/registry" ]; then
        /usr/bin/python3 -I "$CARGO_CACHE_VIEW" --keep "$PRIVATE_CARGO_HOME" \
            "$KEPT_CARGO_CACHE" "$(/usr/bin/dirname -- "$MANIFEST")/Cargo.lock" \
            >/dev/null 2>&1 || :
    fi
    case "$PRIVATE_CARGO_HOME" in
        /tmp/seeddesk-cargo-home.*) /usr/bin/rm -rf -- "$PRIVATE_CARGO_HOME" "$PRIVATE_CARGO_HOME.offline" ;;
        *) echo "Refusing to clean unexpected Cargo home $PRIVATE_CARGO_HOME" >&2 ;;
    esac
}
trap cleanup_private_cargo_home 0
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Cache content is not configuration. Only these exact cache namespaces and
# lock files cross into the private Cargo home; config, credentials, aliases,
# and installed commands do not. The shared cache can be read-only inside an
# authoritative sandbox, so keep its registry directories private: existing
# entries are linked individually, and Cargo can fetch or unpack missing cache
# content beside them.
SHARED_CARGO_HOME="$TRUSTED_HOME/.cargo"
CARGO_CACHE_VIEW="$ROOT/scripts/cargo_cache_view.py"
if [ ! -f "$CARGO_CACHE_VIEW" ] || [ -L "$CARGO_CACHE_VIEW" ]; then
    echo "The trusted Cargo cache-view helper must be a real repository file." >&2
    exit 1
fi
# What earlier invocations of this checkout fetched, because the shared cache
# lacked it. Without it every invocation fetches the same crates again, and
# every Cargo command of a gate depends on crates.io being reachable. Archives
# another checkout of this account already fetched come from the account's
# shared crate archive store, checked against this lockfile.
KEPT_CARGO_CACHE=
CARGO_LOCKFILE="$(/usr/bin/dirname -- "$MANIFEST")/Cargo.lock"
# rustfmt reads local source targets through metadata --no-deps. It needs no
# registry bytes, downloads or archive publication, including on successful
# exit. Keep the private home empty of caches for this source-only operation.
OFFLINE_MARKER="$PRIVATE_CARGO_HOME.offline"
if [ "$CARGO_COMMAND" != fmt ]; then
    KEPT_CARGO_CACHE="$ROOT/target/seeddesk-kept-crates"
    /usr/bin/python3 -I "$CARGO_CACHE_VIEW" --offline-marker "$OFFLINE_MARKER" \
        "$SHARED_CARGO_HOME" "$PRIVATE_CARGO_HOME" \
        "$KEPT_CARGO_CACHE" "$CARGO_LOCKFILE"
    if [ -z "$APP_DIRECTORY" ] && [ -f "$OFFLINE_MARKER" ]; then
        case "$CARGO_COMMAND" in
            build | check | clippy | metadata | test | tree)
                OFFLINE_ENFORCED=0
                for ARGUMENT in "$@"; do
                    case "$ARGUMENT" in
                        --) break ;;
                        --offline | --frozen) OFFLINE_ENFORCED=1 ;;
                    esac
                done
                if [ "$OFFLINE_ENFORCED" -ne 1 ]; then
                    set -- --offline "$@"
                fi
                ;;
        esac
    fi
fi

# A repository app names SeedDesk's crates from the app interface rather than
# by where they lie (scripts/app_api.py), so this Cargo home is told where they
# are: in this checkout. Every Cargo process of the invocation reads it from
# here, the ones Cargo and its wrappers start included, and so does every
# variable SeedDesk's packages read while they compile and no build script of
# theirs sets, such as the app's exported notice inventory: a build of the app
# outside this wrapper configures its Cargo home the same way and needs them
# too. SeedDesk's Clippy rules for apps are handed over by name: Clippy
# otherwise takes the nearest configuration above a package, which reaches an
# app only while it stands below that file.
CLIPPY_ASSIGNMENT=
APP_SOURCE_ONLY=
if [ "$CARGO_COMMAND" = fmt ]; then
    APP_SOURCE_ONLY=--source-only
fi
if [ "$APP_ROOT_MANIFEST" -eq 1 ] && [ -z "$APP_DIRECTORY" ]; then
    /usr/bin/python3 -I -B "$ROOT/scripts/app_api.py" cargo-home \
        --root "$CARGO_ROOT" --manifest "$CARGO_MANIFEST" --cargo-home "$PRIVATE_CARGO_HOME" ${APP_SOURCE_ONLY:+"$APP_SOURCE_ONLY"}
    CLIPPY_ASSIGNMENT="CLIPPY_CONF_DIR=$ROOT/$APPS_LOCATION"
else
    case "${APP_MANIFEST_DIRECTORY:-}" in
        shared/*)
            CLIPPY_ASSIGNMENT="CLIPPY_CONF_DIR=$ROOT/$APPS_LOCATION"
            ;;
    esac
fi
# A named configuration is handed over the same way, inside the `env -i` that
# starts Cargo, which an inherited CLIPPY_CONF_DIR would not survive. It is for
# SeedDesk's own packages: an app keeps its own rules.
if [ -n "$CLIPPY_CONFIGURATION" ]; then
    if [ -n "$CLIPPY_ASSIGNMENT" ]; then
        echo "A Clippy configuration applies to SeedDesk's own packages, not to an app." >&2
        exit 1
    fi
    CLIPPY_ASSIGNMENT="CLIPPY_CONF_DIR=$ROOT/config/clippy-$CLIPPY_CONFIGURATION"
fi

# Descriptor 9 is inherited by Cargo and its compiler children. Each process
# tree resolves the same logical pathname to its own disposable cache view;
# repeated builds and copied release fingerprints therefore remain reusable.
exec 9<"$PRIVATE_CARGO_HOME"
PRIVATE_CARGO_HOME_VIEW=/proc/self/fd/9

# Release tests use optimized code, retain the assertions of the former test
# profile, and omit DWARF/incremental state. They also link without link-time
# optimization and generate code in sixteen units: the manifests' ThinLTO,
# over sixteen units in the root workspace and one in each repository app, is
# what a runtime executable is linked with, and on a test executable it is
# where most of the build goes -- the measurement behind this policy is under
# "Release acceptance and explicit debug diagnosis" in docs/agents/reference/TESTING.md. It is
# `lto="off"`, not `false`: Cargo's `false` still runs thin local LTO across
# the units. Production settings stay in the manifests:
# only `test`, `clippy` and a build of fault executables receive these values,
# so every profile setting of a production `build` comes from the manifest, and
# Cargo's own fingerprints keep the code generations apart in one target
# directory. Explicit --config arguments follow these defaults and can select
# unchecked production semantics for opt-in performance experiments.
# A test compiles SeedDesk's own crates at opt-level 1 and every other crate at
# the manifest's 3: measurements showed that compiled SeedDesk's crates
# with about 13% less CPU, and the suites ran with about 5% more. Registry and
# vendored crates keep the code generation the shared compiler cache already
# holds. In an app's graph SeedDesk's crates are patched path packages rather
# than members, so each is named. Fault executables keep 3: VM cases boot
# them. A compilation that turns debug assertions off asks for production code
# generation, as the performance workloads do, and keeps the manifest's level.
# Cargo's libtest forces unwind even when production uses panic=abort; the
# executables a test build links for its integration tests, and a build of
# fault executables, keep the manifest's panic=abort.
# A compilation of fault executables (--fault-executables) keeps line tables
# and function names instead of omitting DWARF: guest coredumps and backtraces
# of a fault executable are read for the line that failed, as a production
# executable's are (`debug = 1` in the root manifest). Its stamp compresses
# them (scripts/build_identity.py).
AUTHORITATIVE_INCREMENTAL_ASSIGNMENT=
INCREMENTAL_GUARD=
INCREMENTAL_PROFILE_DIRECTORY=$(cargo_profile_directory "$@")
if { [ "$CARGO_COMMAND" = test ] || [ "$CARGO_COMMAND" = clippy ] || [ "$FAULT_EXECUTABLES" -eq 1 ]; } &&
   [ "$INCREMENTAL_PROFILE_DIRECTORY" = release ]; then
    CHECKED_DEBUG=profile.release.debug=0
    CHECKED_STRIP='profile.release.strip="debuginfo"'
    if [ "$FAULT_EXECUTABLES" -eq 1 ]; then
        CHECKED_DEBUG='profile.release.debug="line-tables-only"'
        CHECKED_STRIP='profile.release.strip="none"'
    fi
    CHECKED_OPTIMIZATION=0
    if [ "$CARGO_COMMAND" = test ] && [ "$FAULT_EXECUTABLES" -eq 0 ]; then
        CHECKED_OPTIMIZATION=1
        for CHECKED_ARGUMENT in "$@"; do
            case "$CHECKED_ARGUMENT" in
                profile.release.debug-assertions=false | --config=profile.release.debug-assertions=false)
                    CHECKED_OPTIMIZATION=0
                    ;;
            esac
        done
    fi
    if [ "$CHECKED_OPTIMIZATION" -eq 1 ]; then
        if [ "$APP_ROOT_MANIFEST" -eq 1 ]; then
            CHECKED_PACKAGES=$(/usr/bin/python3 -I -B "$ROOT/scripts/app_api.py" packages --root "$ROOT") || {
                echo "SeedDesk's own packages could not be listed for a checked test compilation." >&2
                exit 1
            }
            for CHECKED_PACKAGE in $CHECKED_PACKAGES; do
                set -- --config "profile.release.package.$CHECKED_PACKAGE.opt-level=1" "$@"
            done
        fi
        set -- --config profile.release.opt-level=1 --config 'profile.release.package."*".opt-level=3' "$@"
    fi
    set -- --config profile.release.debug-assertions=true \
        --config profile.release.overflow-checks=true \
        --config "$CHECKED_DEBUG" \
        --config "$CHECKED_STRIP" \
        --config 'profile.release.lto="off"' \
        --config profile.release.codegen-units=16 "$@"
fi
if [ "$INCREMENTAL_PROFILE_DIRECTORY" = release ]; then
    AUTHORITATIVE_INCREMENTAL_ASSIGNMENT=CARGO_INCREMENTAL=0
elif [ "$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" = 1 ]; then
    case "$CARGO_COMMAND" in
        build | check | clippy | test)
            INCREMENTAL_GUARD="$ROOT/scripts/incremental_guard.py"
            if [ ! -f "$INCREMENTAL_GUARD" ] || [ -L "$INCREMENTAL_GUARD" ]; then
                echo "The incremental-compilation guard must be a real repository file: $INCREMENTAL_GUARD" >&2
                exit 1
            fi
            ;;
    esac
fi
# Two budgets can bound one Cargo invocation. The gate budget is the worker
# CPUs the Test Worker Pool admitted this command's job with; an application's
# own budget is a narrower, deliberate choice made where several app gates run
# beside each other. The narrower of the two wins, so neither can be used to
# exceed the other.
CARGO_WORKER_BUDGET=
if [ -n "$APP_CARGO_JOBS" ]; then
    CARGO_WORKER_BUDGET=$APP_CARGO_JOBS
fi
if [ -n "$GATE_CARGO_JOBS" ] &&
    { [ -z "$CARGO_WORKER_BUDGET" ] || [ "$GATE_CARGO_JOBS" -lt "$CARGO_WORKER_BUDGET" ]; }; then
    CARGO_WORKER_BUDGET=$GATE_CARGO_JOBS
fi
CARGO_JOBS_ASSIGNMENT=
CARGO_TEST_THREADS_ASSIGNMENT=
GATE_CARGO_JOBS_ASSIGNMENT=
if [ -n "$CARGO_WORKER_BUDGET" ]; then
    CARGO_JOBS_ASSIGNMENT="CARGO_BUILD_JOBS=$CARGO_WORKER_BUDGET"
    CARGO_TEST_THREADS_ASSIGNMENT="RUST_TEST_THREADS=$CARGO_WORKER_BUDGET"
fi
# An explicit native test worker request narrows the test harness's threads.
# The foreground runner applies it itself; every other test runs through the
# Rust test boundary directly, which takes the harness's thread count as given.
if [ -n "$NATIVE_TEST_WORKERS" ] && [ "${SEEDDESK_RESOURCE_CLASS:-background}" != foreground ] &&
    { [ -z "$CARGO_WORKER_BUDGET" ] || [ "$NATIVE_TEST_WORKERS" -lt "$CARGO_WORKER_BUDGET" ]; }; then
    CARGO_TEST_THREADS_ASSIGNMENT="RUST_TEST_THREADS=$NATIVE_TEST_WORKERS"
fi
if [ -n "$GATE_CARGO_JOBS" ]; then
    # A repository app's own Makefile runs this wrapper again from inside the
    # sanitized environment below, so the gate's budget has to survive it.
    GATE_CARGO_JOBS_ASSIGNMENT="SEEDDESK_GATE_CARGO_JOBS=$GATE_CARGO_JOBS"
fi
# The one variable a person sets for the tests themselves rather than for the
# build: the directory the tests write the frames they paint to, as PNGs — a
# repository app's paint tests (`seeddesk_app_commons::frame_png`) and the
# Mutator's window tests (crates/seeddesk-mutator/src/frontend/headless/
# frames.rs). It names output only and selects nothing, so it is handed
# through, and through an app Makefile's nested run of this wrapper too. A
# relative directory is named from this checkout's root, wherever the command
# was started — an app's Makefile runs this wrapper from the app's own
# directory, and every test from its package's — so
# `SEEDDESK_APP_FRAME_DIR=.artifacts/frames` lands in the worktree a Mutator
# chat reads, also through `make focused`, whose /tmp is the build sandbox's
# own. A gate's test jobs build their environment from a fixed list and never
# carry it.
FRAME_DIRECTORY_ASSIGNMENT=
if [ -n "${SEEDDESK_APP_FRAME_DIR:-}" ]; then
    case "$SEEDDESK_APP_FRAME_DIR" in
        /*) FRAME_DIRECTORY_ASSIGNMENT="SEEDDESK_APP_FRAME_DIR=$SEEDDESK_APP_FRAME_DIR" ;;
        *) FRAME_DIRECTORY_ASSIGNMENT="SEEDDESK_APP_FRAME_DIR=$ROOT/$SEEDDESK_APP_FRAME_DIR" ;;
    esac
fi

if [ "$CARGO_COMMAND" = fmt ]; then
    RESOURCE_WORKER_CEILING=${CARGO_WORKER_BUDGET:-1}
else
    RESOURCE_WORKER_CEILING=${CARGO_WORKER_BUDGET:-$(/usr/bin/python3 -B -c 'import os; print(len(os.sched_getaffinity(0)))')}
fi

# The scheme by which the compiler cache remaps this checkout's paths in what
# it compiles, as an inert configuration flag every compilation receives
# (REMAP_SCHEME in scripts/compiler_cache.py, which says why). Cargo's
# fingerprints hold a unit's flags, so a target compiled under an older scheme
# is compiled again instead of kept fresh. Change it together with
# REMAP_SCHEME; separated as Cargo's CARGO_ENCODED_RUSTFLAGS separates flags.
FLAG_SEPARATOR=$(printf '\037')
PATH_REMAP_RUSTFLAGS="--cfg${FLAG_SEPARATOR}seeddesk_path_remap=\"2\""

# Where the Test Worker Pool enrolls a job this command starts through it; set
# by run_sanitized when it starts one.
POOL_ENROLLMENT_ASSIGNMENT=
POOL_RELEASE_MARK_ASSIGNMENT=
POOL_RELEASE_CONTROL_ASSIGNMENT=
# The delegated background group a build sandbox names
# (`gate_slots::TEST_WORKER_CGROUP_ENV`), for the pool's requester alone, which
# hides it from the job: a hand run then gets a cgroup of its own there, held
# to its ceiling, and its tests get one each.
POOL_GROUP_ASSIGNMENT=
# Inside a job the pool divided (`SEEDDESK_TEST_JOB_CGROUP`), the
# Rust test runtime gives each of the job's tests a cgroup of its own below it,
# a repository app's tests through its Makefile's nested run of this wrapper too.
TEST_JOB_CGROUP_ASSIGNMENT=
if [ -n "$TEST_WORKER_CPUS" ] && [ -n "${SEEDDESK_TEST_JOB_CGROUP:-}" ]; then
    TEST_JOB_CGROUP_ASSIGNMENT="SEEDDESK_TEST_JOB_CGROUP=$SEEDDESK_TEST_JOB_CGROUP"
fi

run_sanitized() {
    if [ "$CARGO_COMMAND" = test ] && [ -z "$APP_DIRECTORY" ]; then
        # rustdoc runs doctests without Cargo's target runner. Give the whole
        # test invocation a disposable home as well as the fresh per-executable
        # homes in rust_test_runtime.py. Toolchain/cache selection stays exact.
        # The existing Cargo-home trap owns this directory on every exit path.
        CARGO_TEST_HOME="$PRIVATE_CARGO_HOME/test-home"
        /usr/bin/mkdir -m 700 -- "$CARGO_TEST_HOME"
        /usr/bin/mkdir -m 700 -p -- "$CARGO_TEST_HOME/.claude" "$CARGO_TEST_HOME/.codex" \
            "$CARGO_TEST_HOME/.config" "$CARGO_TEST_HOME/.cache" \
            "$CARGO_TEST_HOME/.local/share" "$CARGO_TEST_HOME/.local/state"
        /usr/bin/ln -s -- "$PRIVATE_CARGO_HOME_VIEW" "$CARGO_TEST_HOME/.cargo"
        /usr/bin/ln -s -- "$TRUSTED_HOME/.rustup" "$CARGO_TEST_HOME/.rustup"
        set -- /usr/bin/env \
            HOME="$CARGO_TEST_HOME" \
            CLAUDE_CONFIG_DIR="$CARGO_TEST_HOME/.claude" \
            CODEX_HOME="$CARGO_TEST_HOME/.codex" \
            XDG_CONFIG_HOME="$CARGO_TEST_HOME/.config" \
            XDG_CACHE_HOME="$CARGO_TEST_HOME/.cache" \
            XDG_DATA_HOME="$CARGO_TEST_HOME/.local/share" \
            XDG_STATE_HOME="$CARGO_TEST_HOME/.local/state" "$@"
    fi
    # This is a leaf boundary only for a real Cargo/rustc command. An app's
    # Makefile is a coordinator: its nested wrappers acquire their own leases.
    # Reading the toolchain version reserves no compiler or test worker, and
    # neither does formatting: rustfmt parses and rewrites source text without
    # compiling anything, so the pool it would stand in protects nothing from
    # it. That queue is shared by every checkout on this host and is served by
    # class, so a fleet of sub-second rustfmt runs otherwise waits out other
    # chats' compilations one package at a time -- `make fmt` reaching its
    # sixth of thirty-two apps in twelve minutes, and the formatter a person
    # has to run before committing waiting indefinitely behind a marked chat.
    # Printing the dependency and feature graph (`tree`) resolves manifests and
    # the lock file and builds nothing either, and it is what a person reaches
    # for while diagnosing, so it does not queue behind compilations.
    # Every other command compiles, and an unrecognized one is assumed to.
    if [ -z "$APP_DIRECTORY" ] && [ "$CARGO_COMMAND" != version ] &&
       [ "$CARGO_COMMAND" != fmt ] && [ "$CARGO_COMMAND" != tree ]; then
        case "$CARGO_COMMAND" in
            build | check | clippy | test)
                set -- /usr/bin/python3 -B "$ROOT/scripts/compiler_cache.py" --root "$ROOT" -- "$@"
                ;;
        esac
        # Put the receipt inside pool admission, immediately before the real
        # phase, including when a containing Test Job already owns the lease.
        if [ -n "${SEEDDESK_FOCUSED_SOURCE_REQUEST:-}" ]; then
            set -- /usr/bin/python3 -B "$ROOT/scripts/focused_source.py" \
                --root "$ROOT" --command "$CARGO_COMMAND" -- "$@"
        fi
        # SDScheduler owns job isolation, CPU quotas and memory limits for
        # scheduled jobs, gates, builds and focused runs. Direct invocations
        # run in place with the sanitized toolchain environment below.
    fi
    # A pool address, a landing mark and a worker admission reach the child
    # only when the caller set them, exactly as set: empty stays empty and
    # absent stays absent. The pool's host standing check refuses managed work
    # by the mere presence of these names, so a host terminal, which sets none
    # of them, must not acquire them here.
    if [ -n "$RUST_COVERAGE_PROFILE_DIRECTORY" ]; then
        # This fixed instrumentation exists only behind the explicit diagnostic
        # option above. Separate target trees keep it out of every production,
        # acceptance, and ordinary focused-test artifact. Retaining dead code
        # makes a zero-count region observable; no `cfg(coverage)` is supplied,
        # so instrumentation cannot select a different production source path.
        COVERAGE_RUSTFLAGS="-Cinstrument-coverage${FLAG_SEPARATOR}-Clink-dead-code${FLAG_SEPARATOR}--remap-path-prefix=$ROOT=/seeddesk${FLAG_SEPARATOR}$PATH_REMAP_RUSTFLAGS"
        /usr/bin/env -i \
            HOME="$TRUSTED_HOME" \
            USER="$INVOKING_USER" \
            LOGNAME="$INVOKING_USER" \
            PATH="$TOOLCHAIN_BIN_PATH" \
            LANG=C.UTF-8 \
            LC_ALL=C.UTF-8 \
            TMPDIR=/tmp \
            TMP=/tmp \
            TEMP=/tmp \
            CARGO_HOME="$PRIVATE_CARGO_HOME_VIEW" \
            SEEDDESK_COMPILER_CACHE="${SEEDDESK_COMPILER_CACHE:-}" \
            ${SEEDDESK_HOST_TARGET_DIRECTORY:+"SEEDDESK_HOST_TARGET_DIRECTORY=$SEEDDESK_HOST_TARGET_DIRECTORY"} \
            ${SEEDDESK_HOST_APP_TARGETS_DIRECTORY:+"SEEDDESK_HOST_APP_TARGETS_DIRECTORY=$SEEDDESK_HOST_APP_TARGETS_DIRECTORY"} \
            SEEDDESK_RESOURCE_CLASS="${SEEDDESK_RESOURCE_CLASS:-background}" \
            ${SEEDDESK_VALIDATION_GATE_LOCK+"SEEDDESK_VALIDATION_GATE_LOCK=$SEEDDESK_VALIDATION_GATE_LOCK"} \
            ${SEEDDESK_GATE_LANDING+"SEEDDESK_GATE_LANDING=$SEEDDESK_GATE_LANDING"} \
            ${SEEDDESK_SDSCHEDULER_PLACED:+"SEEDDESK_SDSCHEDULER_PLACED=$SEEDDESK_SDSCHEDULER_PLACED"} \
            ${SEEDDESK_TEST_WORKER_CPUS+"SEEDDESK_TEST_WORKER_CPUS=$TEST_WORKER_CPUS"} \
            SEEDDESK_TEST_WORKER_SINCE="${SEEDDESK_TEST_WORKER_SINCE:-}" \
            SEEDDESK_TEST_WORKER_CPU_TARGET="${SEEDDESK_TEST_WORKER_CPU_TARGET:-}" \
            ${SEEDDESK_TEST_WORKER_LEASE:+"SEEDDESK_TEST_WORKER_LEASE=$SEEDDESK_TEST_WORKER_LEASE"} \
            ${POOL_ENROLLMENT_ASSIGNMENT:+"$POOL_ENROLLMENT_ASSIGNMENT"} \
            ${POOL_GROUP_ASSIGNMENT:+"$POOL_GROUP_ASSIGNMENT"} \
            ${TEST_JOB_CGROUP_ASSIGNMENT:+"$TEST_JOB_CGROUP_ASSIGNMENT"} \
            ${POOL_RELEASE_MARK_ASSIGNMENT:+"$POOL_RELEASE_MARK_ASSIGNMENT"} \
            ${POOL_RELEASE_CONTROL_ASSIGNMENT:+"$POOL_RELEASE_CONTROL_ASSIGNMENT"} \
            ${SEEDDESK_FOCUSED_SOURCE_REQUEST:+"SEEDDESK_FOCUSED_SOURCE_REQUEST=$SEEDDESK_FOCUSED_SOURCE_REQUEST"} \
            ${SEEDDESK_DIAGNOSTIC_ID:+"SEEDDESK_DIAGNOSTIC_ID=$SEEDDESK_DIAGNOSTIC_ID"} \
            SEEDDESK_BUILD_TIMING_ATTEMPT="${SEEDDESK_BUILD_TIMING_ATTEMPT:-}" \
            SEEDDESK_NATIVE_TEST_CEILING="$RESOURCE_WORKER_CEILING" \
            SEEDDESK_NATIVE_TEST_WORKERS="$NATIVE_TEST_WORKERS" \
            "$RESOURCE_TEST_RUNNER_ASSIGNMENT" \
            ${SEEDDESK_JOB_SCRATCH_DIRECTORY:+"SEEDDESK_JOB_SCRATCH_DIRECTORY=$SEEDDESK_JOB_SCRATCH_DIRECTORY"} \
            ${SEEDDESK_JOB_OUTPUT_DIRECTORY:+"SEEDDESK_JOB_OUTPUT_DIRECTORY=$SEEDDESK_JOB_OUTPUT_DIRECTORY"} \
            ${SEEDDESK_TEST_FILESYSTEM_ROOT_FD:+"SEEDDESK_TEST_FILESYSTEM_ROOT_FD=$SEEDDESK_TEST_FILESYSTEM_ROOT_FD"} \
            ${FRAME_DIRECTORY_ASSIGNMENT:+"$FRAME_DIRECTORY_ASSIGNMENT"} \
            ${CLIPPY_ASSIGNMENT:+"$CLIPPY_ASSIGNMENT"} \
            CARGO_TARGET_DIR="$CARGO_TARGET_DIRECTORY" \
            SEEDDESK_APP_DEPENDENCY_CACHE="$APP_DEPENDENCY_CACHE" \
            ${SEEDDESK_TARGET_LEASE_FD:+"SEEDDESK_TARGET_LEASE_FD=$SEEDDESK_TARGET_LEASE_FD"} \
            CARGO_INCREMENTAL=0 \
            ${CARGO_JOBS_ASSIGNMENT:+"$CARGO_JOBS_ASSIGNMENT"} \
            ${CARGO_TEST_THREADS_ASSIGNMENT:+"$CARGO_TEST_THREADS_ASSIGNMENT"} \
            ${GATE_CARGO_JOBS_ASSIGNMENT:+"$GATE_CARGO_JOBS_ASSIGNMENT"} \
            CARGO_ENCODED_RUSTFLAGS="$COVERAGE_RUSTFLAGS" \
            LLVM_PROFILE_FILE="$RUST_COVERAGE_PROFILE_DIRECTORY/%m-%p.profraw" \
            RUSTUP_HOME="$TOOLCHAIN_RUSTUP_HOME" \
            RUSTUP_AUTO_INSTALL=0 \
            ${SEEDDESK_MERGE_TOOLCHAIN_ROOT:+"SEEDDESK_MERGE_TOOLCHAIN_ROOT=$SEEDDESK_MERGE_TOOLCHAIN_ROOT"} \
            RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN" \
            "$@"
    else
        /usr/bin/env -i \
            HOME="$TRUSTED_HOME" \
            USER="$INVOKING_USER" \
            LOGNAME="$INVOKING_USER" \
            PATH="$TOOLCHAIN_BIN_PATH" \
            LANG=C.UTF-8 \
            LC_ALL=C.UTF-8 \
            TMPDIR=/tmp \
            TMP=/tmp \
            TEMP=/tmp \
            CARGO_HOME="$PRIVATE_CARGO_HOME_VIEW" \
            SEEDDESK_COMPILER_CACHE="${SEEDDESK_COMPILER_CACHE:-}" \
            ${SEEDDESK_HOST_TARGET_DIRECTORY:+"SEEDDESK_HOST_TARGET_DIRECTORY=$SEEDDESK_HOST_TARGET_DIRECTORY"} \
            ${SEEDDESK_HOST_APP_TARGETS_DIRECTORY:+"SEEDDESK_HOST_APP_TARGETS_DIRECTORY=$SEEDDESK_HOST_APP_TARGETS_DIRECTORY"} \
            SEEDDESK_RESOURCE_CLASS="${SEEDDESK_RESOURCE_CLASS:-background}" \
            ${SEEDDESK_VALIDATION_GATE_LOCK+"SEEDDESK_VALIDATION_GATE_LOCK=$SEEDDESK_VALIDATION_GATE_LOCK"} \
            ${SEEDDESK_GATE_LANDING+"SEEDDESK_GATE_LANDING=$SEEDDESK_GATE_LANDING"} \
            ${SEEDDESK_SDSCHEDULER_PLACED:+"SEEDDESK_SDSCHEDULER_PLACED=$SEEDDESK_SDSCHEDULER_PLACED"} \
            ${SEEDDESK_TEST_WORKER_CPUS+"SEEDDESK_TEST_WORKER_CPUS=$TEST_WORKER_CPUS"} \
            SEEDDESK_TEST_WORKER_SINCE="${SEEDDESK_TEST_WORKER_SINCE:-}" \
            SEEDDESK_TEST_WORKER_CPU_TARGET="${SEEDDESK_TEST_WORKER_CPU_TARGET:-}" \
            ${SEEDDESK_TEST_WORKER_LEASE:+"SEEDDESK_TEST_WORKER_LEASE=$SEEDDESK_TEST_WORKER_LEASE"} \
            ${POOL_ENROLLMENT_ASSIGNMENT:+"$POOL_ENROLLMENT_ASSIGNMENT"} \
            ${POOL_GROUP_ASSIGNMENT:+"$POOL_GROUP_ASSIGNMENT"} \
            ${TEST_JOB_CGROUP_ASSIGNMENT:+"$TEST_JOB_CGROUP_ASSIGNMENT"} \
            ${POOL_RELEASE_MARK_ASSIGNMENT:+"$POOL_RELEASE_MARK_ASSIGNMENT"} \
            ${POOL_RELEASE_CONTROL_ASSIGNMENT:+"$POOL_RELEASE_CONTROL_ASSIGNMENT"} \
            ${SEEDDESK_FOCUSED_SOURCE_REQUEST:+"SEEDDESK_FOCUSED_SOURCE_REQUEST=$SEEDDESK_FOCUSED_SOURCE_REQUEST"} \
            ${SEEDDESK_DIAGNOSTIC_ID:+"SEEDDESK_DIAGNOSTIC_ID=$SEEDDESK_DIAGNOSTIC_ID"} \
            SEEDDESK_BUILD_TIMING_ATTEMPT="${SEEDDESK_BUILD_TIMING_ATTEMPT:-}" \
            SEEDDESK_NATIVE_TEST_CEILING="$RESOURCE_WORKER_CEILING" \
            SEEDDESK_NATIVE_TEST_WORKERS="$NATIVE_TEST_WORKERS" \
            "$RESOURCE_TEST_RUNNER_ASSIGNMENT" \
            ${SEEDDESK_JOB_SCRATCH_DIRECTORY:+"SEEDDESK_JOB_SCRATCH_DIRECTORY=$SEEDDESK_JOB_SCRATCH_DIRECTORY"} \
            ${SEEDDESK_JOB_OUTPUT_DIRECTORY:+"SEEDDESK_JOB_OUTPUT_DIRECTORY=$SEEDDESK_JOB_OUTPUT_DIRECTORY"} \
            ${SEEDDESK_TEST_FILESYSTEM_ROOT_FD:+"SEEDDESK_TEST_FILESYSTEM_ROOT_FD=$SEEDDESK_TEST_FILESYSTEM_ROOT_FD"} \
            ${FRAME_DIRECTORY_ASSIGNMENT:+"$FRAME_DIRECTORY_ASSIGNMENT"} \
            ${CLIPPY_ASSIGNMENT:+"$CLIPPY_ASSIGNMENT"} \
            CARGO_TARGET_DIR="$CARGO_TARGET_DIRECTORY" \
            ${SEEDDESK_APP_REPOSITORIES:+"SEEDDESK_APP_REPOSITORIES=$SEEDDESK_APP_REPOSITORIES"} \
            ${SEEDDESK_GATE_PROGRESS_DIRECTORY:+"SEEDDESK_GATE_PROGRESS_DIRECTORY=$SEEDDESK_GATE_PROGRESS_DIRECTORY"} \
            ${SEEDDESK_GATE_PROGRESS_PARENT:+"SEEDDESK_GATE_PROGRESS_PARENT=$SEEDDESK_GATE_PROGRESS_PARENT"} \
            SEEDDESK_APP_DEPENDENCY_CACHE="$APP_DEPENDENCY_CACHE" \
            ${SEEDDESK_TARGET_LEASE_FD:+"SEEDDESK_TARGET_LEASE_FD=$SEEDDESK_TARGET_LEASE_FD"} \
            ${AUTHORITATIVE_INCREMENTAL_ASSIGNMENT:+"$AUTHORITATIVE_INCREMENTAL_ASSIGNMENT"} \
            ${CARGO_JOBS_ASSIGNMENT:+"$CARGO_JOBS_ASSIGNMENT"} \
            ${CARGO_TEST_THREADS_ASSIGNMENT:+"$CARGO_TEST_THREADS_ASSIGNMENT"} \
            ${GATE_CARGO_JOBS_ASSIGNMENT:+"$GATE_CARGO_JOBS_ASSIGNMENT"} \
            CARGO_ENCODED_RUSTFLAGS="$PATH_REMAP_RUSTFLAGS" \
            RUSTUP_HOME="$TOOLCHAIN_RUSTUP_HOME" \
            RUSTUP_AUTO_INSTALL=0 \
            ${SEEDDESK_MERGE_TOOLCHAIN_ROOT:+"SEEDDESK_MERGE_TOOLCHAIN_ROOT=$SEEDDESK_MERGE_TOOLCHAIN_ROOT"} \
            RUSTUP_TOOLCHAIN="$RUST_TOOLCHAIN" \
            "$@"
    fi
}

cd /

# Cargo itself runs below the cache view's helper. The account's Cargo cache
# the view links into is the account's own Cargo's to change, and its
# automatic garbage collection removes unpacked sources and archives no command
# of its own used lately: the helper drops links to what is gone before Cargo
# starts, and runs Cargo once more when such a removal during the run broke it
# (scripts/cargo_cache_view.py). An app's Makefile and its nested wrappers each
# have their own view and their own helper.
if [ -n "$APP_DIRECTORY" ]; then
    # The app's own Makefile decides everything from here. It is handed the
    # target directory twice: as the Cargo output directory every plain `cargo`
    # in it lands in, and by name, because that is where the accepted build
    # then reads its release executable from. SEEDDESK_ROOT says where this
    # checkout is, which is where the app's Makefile finds the standard recipe
    # it includes (scripts/app.mk).
    NESTED_CARGO="$ROOT/scripts/cargo.sh"
    if [ -n "$APP_CARGO_JOBS" ]; then
        NESTED_CARGO="$NESTED_CARGO --app-cargo-jobs $APP_CARGO_JOBS"
    fi
    if [ -n "$APP_FORMAT_RECEIPT_FD" ]; then
        NESTED_CARGO="$NESTED_CARGO --app-format-receipt-path /proc/$$/fd/$APP_FORMAT_RECEIPT_FD"
    fi
    if [ -n "$APP_SHARED_TEST_RECEIPT_FD" ]; then
        NESTED_CARGO="$NESTED_CARGO --app-shared-test-receipt-path /proc/$$/fd/$APP_SHARED_TEST_RECEIPT_FD"
    fi
    # Make coordinates nested wrappers, which still need the chat identity
    # for their pool requesters. Each leaf wrapper clears it before Cargo.
    # They also judge their own dependency precheck, so on a gate runner
    # server they need the crate verdicts and approvals its job was sent,
    # exactly as this wrapper's precheck above had them: without them a
    # nested precheck downloads crates.io's dump on the server, and under a
    # gate attempt it digests other approvals than the attempt's authority,
    # which refuses it. No leaf wrapper hands that name on to Cargo.
    run_sanitized \
        /usr/bin/env \
        ${SEEDDESK_MUTATOR_BRANCH:+"SEEDDESK_MUTATOR_BRANCH=$SEEDDESK_MUTATOR_BRANCH"} \
        "CARGO=$NESTED_CARGO --manifest-path $MANIFEST --target-dir $TARGET_DIRECTORY" \
        "SEEDDESK_APP_TARGET_DIR=$TARGET_DIRECTORY" \
        "SEEDDESK_ROOT=$ROOT" \
        "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED=$DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" \
        ${SEEDDESK_CRATE_STANDING_SUPPLIED:+"SEEDDESK_CRATE_STANDING_SUPPLIED=$SEEDDESK_CRATE_STANDING_SUPPLIED"} \
        ${ACCEPTING_KNOWN_ADVISORIES:+"SEEDDESK_ACCEPT_KNOWN_ADVISORIES=$ACCEPTING_KNOWN_ADVISORIES"} \
        ${ACCEPTING_UNREADABLE_AUDITS:+"SEEDDESK_ACCEPT_UNREADABLE_AUDITS=$ACCEPTING_UNREADABLE_AUDITS"} \
        "SEEDDESK_INVOKED_AS=$INVOKED_AS" \
        /usr/bin/make -C "$APP_DIRECTORY" "$@"
elif [ "$CARGO_COMMAND" = build-app-catalog ]; then
    [ "$BUILD_ID_SET" -eq 1 ] && [ "$#" -eq 0 ] || usage
    CATALOG_OUTPUT_DIRECTORY="$TARGET_DIRECTORY/release"
    CATALOG_OUTPUT="$CATALOG_OUTPUT_DIRECTORY/seeddesk-app-catalog"
    CATALOG_TEMPORARY="$CATALOG_OUTPUT.tmp-$$"
    /usr/bin/mkdir -p -- "$CATALOG_OUTPUT_DIRECTORY"
    if ! run_sanitized \
        /usr/bin/env \
        "SEEDDESK_APP_CATALOG_JSON=$APP_CATALOG_DIRECTORY/catalog.json" \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" rustc \
        --edition=2021 \
        --crate-name seeddesk_app_catalog \
        -C opt-level=3 \
        -C debuginfo=1 \
        -C panic=abort \
        -C lto=thin \
        -C codegen-units=1 \
        --remap-path-prefix="$ROOT=/seeddesk" \
        --remap-path-prefix="$TARGET_DIRECTORY=/seeddesk-target" \
        -o "$CATALOG_TEMPORARY" \
        "$ROOT/src/bin/seeddesk-app-catalog.rs"; then
        /usr/bin/rm -f -- "$CATALOG_TEMPORARY"
        exit 1
    fi
    if ! /usr/bin/chmod 0755 "$CATALOG_TEMPORARY" || \
       ! /usr/bin/mv -f -- "$CATALOG_TEMPORARY" "$CATALOG_OUTPUT"; then
        /usr/bin/rm -f -- "$CATALOG_TEMPORARY"
        exit 1
    fi
    stamp_build_id "$CATALOG_OUTPUT" "$BUILD_ID"
elif [ "$CARGO_COMMAND" = version ]; then
    [ "$#" -eq 0 ] || usage
    run_sanitized \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" cargo --version
elif [ "$CARGO_COMMAND" = fmt ]; then
    # Formatting owns no compilation target and produces no dependency cache
    # outputs. Preserve Cargo's exact package/target selection and check flag.
    run_sanitized \
        /usr/bin/python3 -I -B "$ROOT/scripts/rust_formatting.py" cargo-fmt \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" -- \
        --manifest-path "$CARGO_MANIFEST" "$@"
elif [ "$ROOT_MANIFEST" -eq 1 ] && [ "$BUILD_ID_SET" -eq 1 ]; then
    # The identity is not an input to the compiler: no crate or build script
    # reads it, so every crate stays cached across commits, and the executables
    # the build produced have it stamped into them afterwards.
    run_sanitized \
        /usr/bin/python3 -I -B "$CARGO_CACHE_VIEW" --run "$PRIVATE_CARGO_HOME" "$CARGO_LOCKFILE" -- \
        /usr/bin/env \
        "SEEDDESK_BUILD_ID=$BUILD_ID" \
        "SEEDDESK_APP_CATALOG_JSON=$APP_CATALOG_DIRECTORY/catalog.json" \
        ${INCREMENTAL_GUARD:+/usr/bin/python3 -B "$INCREMENTAL_GUARD" --target-directory "$TARGET_DIRECTORY" --profile-directory "$INCREMENTAL_PROFILE_DIRECTORY" --} \
        /usr/bin/python3 -B "$ROOT/scripts/build_cache.py" --root "$CARGO_ROOT" --target "$CARGO_TARGET_DIRECTORY" -- \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" cargo "$CARGO_COMMAND" \
        --manifest-path "$CARGO_MANIFEST" "$@"
    if [ "$CARGO_COMMAND" = build ]; then
        stamp_build_ids "$TARGET_DIRECTORY/$(cargo_profile_directory "$@")" "$BUILD_ID"
    fi
elif [ "$ROOT_MANIFEST" -eq 1 ]; then
    # A test executable Cargo runs here is never stamped, so it learns the
    # checkout's identity from the environment, as it did when the identity
    # was compiled in. No crate reads the variable while compiling.
    run_sanitized \
        /usr/bin/python3 -I -B "$CARGO_CACHE_VIEW" --run "$PRIVATE_CARGO_HOME" "$CARGO_LOCKFILE" -- \
        /usr/bin/env \
        ${CHECKOUT_BUILD_ID:+"SEEDDESK_BUILD_ID=$CHECKOUT_BUILD_ID"} \
        "SEEDDESK_APP_CATALOG_JSON=$APP_CATALOG_DIRECTORY/catalog.json" \
        ${INCREMENTAL_GUARD:+/usr/bin/python3 -B "$INCREMENTAL_GUARD" --target-directory "$TARGET_DIRECTORY" --profile-directory "$INCREMENTAL_PROFILE_DIRECTORY" --} \
        /usr/bin/python3 -B "$ROOT/scripts/build_cache.py" --root "$CARGO_ROOT" --target "$CARGO_TARGET_DIRECTORY" -- \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" cargo "$CARGO_COMMAND" \
        --manifest-path "$CARGO_MANIFEST" "$@"
else
    APP_DEPENDENCY_CACHE_RUNNER=
    if [ "$APP_ROOT_MANIFEST" -eq 1 ] && \
       [ -f "$ROOT/scripts/app_dependency_cache.py" ] && \
       [ ! -L "$ROOT/scripts/app_dependency_cache.py" ]; then
        APP_DEPENDENCY_CACHE_RUNNER="$ROOT/scripts/app_dependency_cache.py"
    fi
    # No crate reads the identity while it compiles: an app's Makefile stamps
    # it into each executable after the build, and the executable reads it
    # from its own image when it runs.
    run_sanitized \
        /usr/bin/python3 -I -B "$CARGO_CACHE_VIEW" --run "$PRIVATE_CARGO_HOME" "$CARGO_LOCKFILE" -- \
        /usr/bin/env \
        "SEEDDESK_APP_BUILD_ID=$APP_BUILD_ID" \
        "SEEDDESK_BUILD_ID=$APP_BUILD_ID" \
        ${APP_SHARED_BUILD_ID:+"SEEDDESK_SHARED_BUILD_ID=$APP_SHARED_BUILD_ID"} \
        ${APP_DEPENDENCY_CACHE_RUNNER:+/usr/bin/python3 "$APP_DEPENDENCY_CACHE_RUNNER" --root "$ROOT" --manifest "$MANIFEST" --target "$TARGET_DIRECTORY" --} \
        ${INCREMENTAL_GUARD:+/usr/bin/python3 -B "$INCREMENTAL_GUARD" --target-directory "$TARGET_DIRECTORY" --profile-directory "$INCREMENTAL_PROFILE_DIRECTORY" --} \
        /usr/bin/python3 -B "$ROOT/scripts/build_cache.py" --root "$CARGO_ROOT" --target "$CARGO_TARGET_DIRECTORY" -- \
        ${RUSTUP_ARGV0:+"$RUSTUP_LAUNCHER" -p -c "$RUSTUP_LAUNCH" "$RUSTUP_ARGV0"} "$RUSTUP" run "$RUST_TOOLCHAIN" cargo "$CARGO_COMMAND" \
        --manifest-path "$CARGO_MANIFEST" "$@"
fi
