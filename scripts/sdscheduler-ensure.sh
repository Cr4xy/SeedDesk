#!/bin/sh
set -eu

# Locate (or build) the SDScheduler executable and ensure the background
# scheduler service is accepting requests for the target repository.
# Prints the resolved SDScheduler executable path on stdout; diagnostics go to stderr.

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
REPO="$ROOT"
PRINT_ONLY=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --repo)
            [ "$#" -ge 2 ] || { echo "--repo requires a directory" >&2; exit 2; }
            REPO=$2
            shift 2
            ;;
        --print-binary)
            PRINT_ONLY=1
            shift
            ;;
        *)
            echo "usage: scripts/sdscheduler-ensure.sh [--repo DIR] [--print-binary]" >&2
            exit 2
            ;;
    esac
done

# Canonical repository root for service scoping when running inside a linked worktree.
GIT_COMMON=$(git -C "$REPO" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
SERVICE_REPO="$REPO"
if [ -n "$GIT_COMMON" ] && [ "$(basename -- "$GIT_COMMON")" = ".git" ]; then
    SERVICE_REPO=$(dirname -- "$GIT_COMMON")
fi

UID_NUM=$(id -u)
NSS_HOME=$(getent passwd "$UID_NUM" 2>/dev/null | cut -d: -f6 || true)
INSTALLED_USER_BIN="${SDSCHEDULER_INSTALLED_USER_BIN-${NSS_HOME:+$NSS_HOME/.local/share/seeddesk/runtime/artifact/sdscheduler}}"
INSTALLED_SYSTEM_BIN="${SDSCHEDULER_INSTALLED_SYSTEM_BIN-/var/lib/seeddesk/artifact/sdscheduler}"

resolve_binary() {
    if [ -n "${SDSCHEDULER_BIN:-}" ] && [ -x "$SDSCHEDULER_BIN" ]; then
        printf '%s\n' "$SDSCHEDULER_BIN"
        return 0
    fi
    # When running from a linked worktree, prefer the canonical repository's release binary
    # or the installed runtime binary over an unlanded worktree build so central daemon
    # supervision stays on landed code.
    if [ "$SERVICE_REPO" != "$ROOT" ]; then
        for candidate in \
            "$SERVICE_REPO/target/release/sdscheduler" \
            "$INSTALLED_USER_BIN" \
            "$INSTALLED_SYSTEM_BIN" \
            "$ROOT/target/release/sdscheduler" \
            "$ROOT/target/sdscheduler-build/SDScheduler" \
            "$ROOT/sdscheduler/build/SDScheduler"; do
            if [ -n "$candidate" ] && [ -f "$candidate" ] && [ -x "$candidate" ]; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
        return 1
    fi
    for candidate in \
        "$ROOT/target/release/sdscheduler" \
        "$ROOT/target/sdscheduler-build/SDScheduler" \
        "$ROOT/sdscheduler/build/SDScheduler" \
        "$INSTALLED_USER_BIN" \
        "$INSTALLED_SYSTEM_BIN"; do
        if [ -n "$candidate" ] && [ -f "$candidate" ] && [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

BUILD_DIR="$ROOT/target/sdscheduler-build"
BOOTSTRAP_BIN="$BUILD_DIR/SDScheduler"
BUILD_LOCK="$ROOT/target/.sdscheduler-ensure-build.lock"
# With `missing`, builds SDScheduler only while no executable resolves. With `refresh`, brings this checkout's own
# bootstrap build up to date with its sources: the build is incremental, so an unchanged checkout compiles nothing,
# and a pulled SDScheduler fix reaches the next launch instead of waiting behind the first build ever made here.
build_sdscheduler() {
    if [ "$1" = missing ] && resolve_binary >/dev/null 2>&1; then
        return 0
    fi
    if [ "$1" = refresh ] && make -q -C "$ROOT/sdscheduler" BUILD_DIR="$BUILD_DIR" "$BOOTSTRAP_BIN" >/dev/null 2>&1; then
        return 0
    fi
    echo "Building SDScheduler so requests can run through the scheduler service." >&2
    JOBS=$(nproc 2>/dev/null || echo 4)
    make -C "$ROOT/sdscheduler" -j"$JOBS" BUILD_DIR="$BUILD_DIR" "$BOOTSTRAP_BIN" >&2
}
locked_build_sdscheduler() {
    mkdir -p "$ROOT/target"
    if command -v flock >/dev/null 2>&1; then
        (
            flock 9
            build_sdscheduler "$1"
        ) 9>>"$BUILD_LOCK"
    else
        build_sdscheduler "$1"
    fi
}

# Only this checkout's own bootstrap build is refreshed: never a linked worktree's, whose service runs landed code,
# and never one SDSCHEDULER_BIN chose.
OWN_BOOTSTRAP=0
if [ -z "${SDSCHEDULER_BIN:-}" ] && [ "$SERVICE_REPO" = "$ROOT" ]; then
    OWN_BOOTSTRAP=1
fi

BIN=$(resolve_binary || true)
if [ -z "$BIN" ]; then
    locked_build_sdscheduler missing
    BIN=$(resolve_binary || true)
    [ -n "$BIN" ] || BIN="$BOOTSTRAP_BIN"
elif [ "$OWN_BOOTSTRAP" = 1 ] && [ "$BIN" = "$BOOTSTRAP_BIN" ]; then
    locked_build_sdscheduler refresh
fi

if [ "$PRINT_ONLY" = 1 ]; then
    printf '%s\n' "$BIN"
    exit 0
fi

# Auto-restart a stale idle daemon only when BIN is the canonical release build,
# an installed runtime binary or this checkout's own refreshed bootstrap build
# (never for an unlanded linked-worktree build).
ALLOW_STALE_RESTART=0
if [ -z "${SDSCHEDULER_BIN:-}" ]; then
    if [ "$BIN" = "$SERVICE_REPO/target/release/sdscheduler" ] || \
       [ "$BIN" = "$INSTALLED_USER_BIN" ] || \
       [ "$BIN" = "$INSTALLED_SYSTEM_BIN" ] || \
       { [ "$OWN_BOOTSTRAP" = 1 ] && [ "$BIN" = "$BOOTSTRAP_BIN" ]; }; then
        ALLOW_STALE_RESTART=1
    fi
fi

# Returns 0 if the running daemon is idle and was launched from a binary other
# than $BIN and other than an installed SeedDesk runtime binary (which Mutator
# Guardian supervises and restarts itself once an install updates it).
running_service_is_stale_and_idle() {
    [ "$ALLOW_STALE_RESTART" = 1 ] || return 1
    STATUS_JSON=$("$BIN" --repo "$SERVICE_REPO" status --json 2>/dev/null) || return 1
    EXPECTED_SHA=$(sha256sum "$BIN" 2>/dev/null | awk '{print $1}') || return 1
    [ -n "$EXPECTED_SHA" ] || return 1
    INSTALLED_USER_SHA=""
    if [ -n "$INSTALLED_USER_BIN" ] && [ -f "$INSTALLED_USER_BIN" ] && [ -x "$INSTALLED_USER_BIN" ]; then
        INSTALLED_USER_SHA=$(sha256sum "$INSTALLED_USER_BIN" 2>/dev/null | awk '{print $1}' || true)
    fi
    INSTALLED_SYSTEM_SHA=""
    if [ -n "$INSTALLED_SYSTEM_BIN" ] && [ -f "$INSTALLED_SYSTEM_BIN" ] && [ -x "$INSTALLED_SYSTEM_BIN" ]; then
        INSTALLED_SYSTEM_SHA=$(sha256sum "$INSTALLED_SYSTEM_BIN" 2>/dev/null | awk '{print $1}' || true)
    fi
    printf '%s' "$STATUS_JSON" | /usr/bin/python3 -I -B -c '
import json, sys
allowed = {sha for sha in sys.argv[1:] if sha}
try:
    data = json.loads(sys.stdin.read())
except Exception:
    raise SystemExit(1)
running = data.get("binary_sha256")
if running and running in allowed:
    raise SystemExit(1)
idle = (
    not data.get("active")
    and not data.get("waiting")
    and not data.get("runs")
    and not data.get("draining")
)
raise SystemExit(0 if idle else 1)
' "$EXPECTED_SHA" "$INSTALLED_USER_SHA" "$INSTALLED_SYSTEM_SHA"
}

if "$BIN" --repo "$SERVICE_REPO" status --json >/dev/null 2>&1; then
    if ! running_service_is_stale_and_idle; then
        printf '%s\n' "$BIN"
        exit 0
    fi
fi

REPO_HASH=$(printf '%s' "$SERVICE_REPO" | sha256sum 2>/dev/null | cut -c1-12 || printf '%s' "$SERVICE_REPO" | cksum | awk '{print $1}')
UNIT_NAME="sdscheduler-${REPO_HASH}.service"
USER_RUNTIME="${SDSCHEDULER_USER_RUNTIME:-/run/user/$(id -u)}"
if [ -d "$USER_RUNTIME" ] && [ -w "$USER_RUNTIME" ]; then
    START_LOCK="$USER_RUNTIME/sdscheduler-ensure-${REPO_HASH}.lock"
else
    START_LOCK="/tmp/sdscheduler-ensure-$(id -u)-${REPO_HASH}.lock"
fi
SOCKET_PATH="${SDSCHEDULER_SOCKET:-$SERVICE_REPO/.git/seeddesk/sdscheduler/socket}"
READY_TIMEOUT="${SDSCHEDULER_ENSURE_READY_TIMEOUT:-5}"

# Another supervisor (such as Mutator Guardian) may win the daemon lock right
# as we attempt to start SDScheduler. Wait on kernel inotify for its socket
# before treating a non-zero launcher exit as a failure.
wait_for_service_ready() {
    if "$BIN" --repo "$SERVICE_REPO" status --json >/dev/null 2>&1; then
        return 0
    fi
    if [ ! -S "$SOCKET_PATH" ]; then
        /usr/bin/python3 -I -B "$ROOT/scripts/wait_until.py" --exists "$SOCKET_PATH" --timeout "$READY_TIMEOUT" >/dev/null 2>&1 || true
    fi
    if "$BIN" --repo "$SERVICE_REPO" status --json >/dev/null 2>&1; then
        return 0
    fi
    /usr/bin/python3 -I -B "$ROOT/scripts/wait_until.py" --changes "$SOCKET_PATH" --timeout "$READY_TIMEOUT" >/dev/null 2>&1 || true
    "$BIN" --repo "$SERVICE_REPO" status --json >/dev/null 2>&1
}

start_service() {
    if "$BIN" --repo "$SERVICE_REPO" status --json >/dev/null 2>&1; then
        if ! running_service_is_stale_and_idle; then
            return 0
        fi
        echo "Draining idle stale SDScheduler to start updated binary $BIN." >&2
        "$BIN" --repo "$SERVICE_REPO" drain >/dev/null 2>&1 || true
        if ! /usr/bin/python3 -I -B "$ROOT/scripts/wait_until.py" --gone "$SOCKET_PATH" --timeout 15 >/dev/null 2>&1; then
            return 0
        fi
    fi

    if [ -S "$USER_RUNTIME/bus" ] && command -v systemd-run >/dev/null 2>&1; then
        if env XDG_RUNTIME_DIR="$USER_RUNTIME" DBUS_SESSION_BUS_ADDRESS="unix:path=$USER_RUNTIME/bus" \
            systemd-run --user --unit="$UNIT_NAME" --collect --quiet \
            --property=Type=notify --property=KillMode=mixed --property=TimeoutStopSec=infinity \
            "$BIN" --service --repo "$SERVICE_REPO" >&2; then
            return 0
        fi
        if wait_for_service_ready; then
            return 0
        fi
    fi

    # Direct fallback when no systemd user manager is reachable: wait on NOTIFY_SOCKET READY=1.
    if FALLBACK_ERR=$(/usr/bin/python3 -I -B - "$BIN" "$SERVICE_REPO" <<'PY' 2>&1
import os, select, socket, subprocess, sys, tempfile
from pathlib import Path

binary, repo = sys.argv[1], sys.argv[2]
state_home = Path(os.environ.get("XDG_STATE_HOME") or (Path.home() / ".local/state"))
log_dir = state_home / "sdscheduler"
log_dir.mkdir(parents=True, exist_ok=True)
log_path = log_dir / "service.log"

with tempfile.TemporaryDirectory(prefix="sdscheduler-notify-") as notify_dir:
    notify_path = os.path.join(notify_dir, "notify.sock")
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        srv.bind(notify_path)
        env = dict(os.environ, NOTIFY_SOCKET=notify_path)
        with open(log_path, "ab") as log_file:
            proc = subprocess.Popen(
                [binary, "--service", "--repo", repo],
                stdin=subprocess.DEVNULL,
                stdout=log_file,
                stderr=log_file,
                env=env,
                start_new_session=True,
            )
        pidfd = os.pidfd_open(proc.pid) if hasattr(os, "pidfd_open") else None
        try:
            watch = [srv] + ([pidfd] if pidfd is not None else [])
            ready = False
            while not ready:
                readable, _, _ = select.select(watch, [], [], 20.0)
                if not readable:
                    raise SystemExit("SDScheduler did not signal readiness within 20 seconds.")
                if srv in readable:
                    data = srv.recv(4096)
                    if b"READY=1" in data:
                        ready = True
                        break
                if pidfd is not None and pidfd in readable:
                    status = proc.poll()
                    raise SystemExit(f"SDScheduler exited before becoming ready (status {status}); see {log_path}")
        finally:
            if pidfd is not None:
                os.close(pidfd)
    finally:
        srv.close()
PY
    ); then
        return 0
    fi
    if wait_for_service_ready; then
        return 0
    fi
    if [ -n "$FALLBACK_ERR" ]; then
        printf '%s\n' "$FALLBACK_ERR" >&2
    fi
    return 1
}

if command -v flock >/dev/null 2>&1; then
    (
        flock 9
        start_service
    ) 9>>"$START_LOCK"
else
    start_service
fi

printf '%s\n' "$BIN"
