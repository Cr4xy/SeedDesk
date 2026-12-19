#!/usr/bin/env python3
"""Python client and ad-hoc runner CLI for the integrated SDScheduler service.

Talks newline-delimited JSON directly over SDScheduler's Unix domain socket.
Resolves the socket, state directory and history directory with the exact same
precedence as `sdscheduler/src/config.cpp`. When the service is not yet running
outside an isolated sandbox, starts it through `scripts/sdscheduler-ensure.sh`.
"""

from __future__ import annotations

import argparse
from collections import Counter, deque
from collections.abc import Callable, Iterator, Mapping, Sequence
from dataclasses import dataclass, field
import errno
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import socket
import stat
import struct
import subprocess
import sys
import time
from typing import IO, TYPE_CHECKING

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import diagnostic_inputs as _diagnostic_inputs  # noqa: E402
import unix_socket_address  # noqa: E402

if TYPE_CHECKING:
    from test_failure_diagnostics import FailureLog


SOCKET_ENV = "SDSCHEDULER_SOCKET"
ADMIN_SOCKET_ENV = "SDSCHEDULER_ADMIN_SOCKET"
STATE_DIR_ENV = "SDSCHEDULER_STATE_DIR"
ADMIN_SUBDIRECTORY = "admin"
ADMIN_SOCKET_NAME = "sdscheduler-admin.sock"
QUEUE_ENV = "SEEDDESK_SDSCHEDULER_QUEUE"
# Clients, services and Mutators from before the queues were renamed name a
# queue by this field. See "Renamed queue fields" in
# docs/agents/reference/GATE_RESOURCE_SCHEDULING.md for when it can go.
LEGACY_QUEUE_FIELD = "canal"
PRIORITY_ENV = "SEEDDESK_SDSCHEDULER_PRIORITY"
STANDING_FILE_ENV = "SEEDDESK_SDSCHEDULER_STANDING_FILE"
PLACED_ENV = "SEEDDESK_SDSCHEDULER_PLACED"
CHAT_ID_ENV = "SEEDDESK_SDSCHEDULER_CHAT_ID"
REQUEST_KIND_ENV = "SEEDDESK_SDSCHEDULER_REQUEST_KIND"

MAIN_QUEUE = "main"
SIDE_QUEUE = "side"

#: Service supports bounded, additive `export_evidence_only` (honoring `export_exclude`) and
#: `fetch-artifacts` `max_bytes` regardless of exit status. Older services replace the export dir
#: whole only on pass, so `.artifacts` exports require this feature.
EVIDENCE_EXPORTS_FEATURE = "evidence_exports_v2"
#: The SDScheduler feature by which a run's `export_results` come back whole
#: however the request ends, beside a bounded evidence export of the same
#: request that leaves them out, once their destination has room for them.
RESULT_EXPORTS_FEATURE = "result_exports_v1"
#: The SDScheduler feature by which an ad-hoc `run` accepts explicit read-only
#: diagnostic inputs (`diagnostic_inputs`), stages and SHA-256-verifies them on
#: the chosen local or remote runner, binds them read-only at
#: `/tmp/seeddesk-diagnostic-inputs` with a private disk-backed writable
#: `/tmp/seeddesk-diagnostic-scratch`, exports both env vars, verifies them
#: inside the sandbox before execution, and cleans up afterwards.
DIAGNOSTIC_INPUTS_FEATURE = "diagnostic_inputs_v1"
#: Capability name in `status.features` meaning `run` accepts an optional
#: `history_key` (stored under `adhoc:<key>` in HistoryStore) and `status.runs`
#: reports each running job's `kind` and `history_key`.
ADHOC_HISTORY_FEATURE = "adhoc_history_v1"
#: The most bytes of a failed job's kept VM artifacts fetched into a checkout;
#: the smallest files come first. The service bounds an evidence export alike.
EVIDENCE_FETCH_MAX_BYTES = 1024 * 1024 * 1024
#: What a diagnostic leaves below `.artifacts/` that is no evidence: build
#: outputs, test filesystems, build ledgers and locks. They stay in the
#: diagnostic's workspace when its evidence comes back to the checkout.
DIAGNOSTIC_EVIDENCE_EXCLUDES = (
    ".artifacts/fault-target",
    ".artifacts/app-repository-builds",
    ".artifacts/vm-lab-fixtures",
    ".artifacts/test-filesystems",
    ".artifacts/checkpoints",
    ".artifacts/app-cargo-locks",
    ".artifacts/vm-fixture-locks",
    ".artifacts/test-jobs/diagnosis-build.lock",
    ".artifacts/test-jobs/.diagnosis-build.lock.holders",
)

MAX_PRIORITY_DEPTH = 32
APP_TIER_MUTATOR = 0
TIER_HIGH_PRIORITY = 100
TIER_MERGE_MANAGER = 50
TIER_NORMAL = 0
TIER_APP_REBUILD = -50
# The Release Gate's checks: behind every chat, ahead of the Flake Hunt.
TIER_RELEASE_GATE = -150
TIER_FLAKE_HUNT = -200
UNLISTED_ROW_RANK = -1_000_000_000
#: The lowest priority whose unstarted jobs hold back a Flake Gate's early runs:
#: everything above background work, which is automatic app rebuilds and the
#: Flake Hunt.
EARLY_OCCURRENCES_FLOOR = (APP_TIER_MUTATOR, TIER_APP_REBUILD + 1)

_STANDING_FILE_MAX_BYTES = 8192
_INT64_MIN = -(1 << 63)
_INT64_MAX = (1 << 63) - 1


def row_rank(place: int | None) -> int:
    if place is None:
        return UNLISTED_ROW_RANK
    return -(int(place) + 1)


def format_priority(parts: Sequence[int]) -> str:
    if not parts:
        return "0"
    return ",".join(str(int(part)) for part in parts)


def parse_priority(raw: str | int | Sequence[int] | None) -> list[int] | None:
    if raw is None or isinstance(raw, bool):
        return None
    if isinstance(raw, int):
        if _INT64_MIN <= raw <= _INT64_MAX:
            return [raw]
        return None
    if isinstance(raw, str):
        text = raw.strip()
        if not text:
            return None
        if text.startswith("["):
            if not text.endswith("]"):
                return None
            text = text[1:-1].strip()
            if not text:
                return [0]
        parts: list[int] = []
        for token in text.split(","):
            token = token.strip()
            if not token or len(parts) >= MAX_PRIORITY_DEPTH:
                return None
            try:
                value = int(token)
            except ValueError:
                return None
            if not (_INT64_MIN <= value <= _INT64_MAX):
                return None
            parts.append(value)
        return parts or None
    if isinstance(raw, Sequence):
        if len(raw) > MAX_PRIORITY_DEPTH:
            return None
        if len(raw) == 0:
            return [0]
        values: list[int] = []
        for entry in raw:
            if isinstance(entry, bool) or not isinstance(entry, int):
                return None
            if not (_INT64_MIN <= entry <= _INT64_MAX):
                return None
            values.append(entry)
        return values
    return None


def read_chat_standing(path: Path) -> tuple[str, list[int]] | None:
    try:
        fd = os.open(os.fspath(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    except OSError:
        return None
    try:
        raw = os.read(fd, _STANDING_FILE_MAX_BYTES + 1)
    except OSError:
        return None
    finally:
        os.close(fd)
    if not raw or len(raw) > _STANDING_FILE_MAX_BYTES:
        return None
    try:
        doc = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(doc, dict):
        return None
    queue = doc.get("queue", doc.get(LEGACY_QUEUE_FIELD))
    if not isinstance(queue, str) or not queue.strip() or len(queue.strip()) > 64:
        return None
    priority = parse_priority(doc.get("priority"))
    if priority is None:
        return None
    return queue.strip(), priority


_FAILED_EXIT_RE = re.compile(
    r"^(?:Failed|Could not start)\s+(\S+)\s+\(exit\s+(-?\d+)(?:,\s+([0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)\s+s)?"
)
_FINISHED_RE = re.compile(r"^Finished\s+(\S+)\s+\(exit\s+0,\s+([0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)\s+s\)")
_STARTING_RE = re.compile(r"^(?:Starting|Running)\s+(\S+)\s+on\s+(\S+)")
_BLOCKED_RE = re.compile(r"^Blocked\s+(\S+):\s*(.*)$")


#: The feature a running SDScheduler advertises once it answers job selection,
#: keying and proofs whole (`plan`, pending-mode `submit`, `flake-plan`), keying
#: a trial merge's tree in place of HEAD included.
SELECTION_AUTHORITY_FEATURE = "selection_authority_v2"


class SchedulerError(RuntimeError):
    """SDScheduler refused a command or returned an unexpected response."""


class SchedulerUnavailable(SchedulerError):
    """The SDScheduler socket could not be reached."""


@dataclass
class WaitOutcome:

    request_id: int = 0
    state: str = "unknown"
    verdict: dict = field(default_factory=dict)
    failed_exits: dict[str, int] = field(default_factory=dict)
    job_durations: dict[str, float] = field(default_factory=dict)
    job_runners: dict[str, str] = field(default_factory=dict)
    blocked_reasons: dict[str, str] = field(default_factory=dict)
    lines: list[str] = field(default_factory=list)
    signal_number: int | None = None
    cancelled_by_poll: bool = False


def common_git_dir(root: Path) -> Path | None:
    try:
        completed = subprocess.run(
            ["git", "--no-optional-locks", "-C", os.fspath(root), "rev-parse",
             "--path-format=absolute", "--git-common-dir"],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        return None
    if completed.returncode != 0:
        return None
    text = completed.stdout.strip()
    return Path(text) if text else None


def service_repo_root(root: Path) -> Path:
    common = common_git_dir(root)
    if common is not None and common.name == ".git":
        return common.parent
    return root.resolve()


def _xdg_dir(env: Mapping[str, str], variable: str, fallback_rel: str) -> Path:
    declared = env.get(variable, "")
    if declared and os.path.isabs(declared):
        return Path(declared)
    home = env.get("HOME") or os.fspath(Path.home())
    return Path(home) / fallback_rel


def state_dir(root: Path | None = None, env: Mapping[str, str] | None = None) -> Path:
    """Match `sdscheduler/src/config.cpp`'s stateDir precedence."""
    values = os.environ if env is None else env
    declared = values.get(STATE_DIR_ENV, "")
    if declared:
        return Path(declared).resolve()
    if root is not None:
        common = common_git_dir(root)
        if common is not None:
            return common / "seeddesk" / "sdscheduler"
    return _xdg_dir(values, "XDG_STATE_HOME", ".local/state") / "sdscheduler"


def socket_path(root: Path | None = None, env: Mapping[str, str] | None = None) -> Path:
    """Match `sdscheduler/src/config.cpp`'s socketPath precedence."""
    values = os.environ if env is None else env
    declared = values.get(SOCKET_ENV, "")
    if declared:
        return Path(declared)
    if root is not None:
        common = common_git_dir(root)
        if common is not None:
            return state_dir(root, values) / "socket"
    runtime_dir = values.get("XDG_RUNTIME_DIR", "")
    if runtime_dir and os.path.isabs(runtime_dir):
        return Path(runtime_dir) / "sdscheduler" / "socket"
    return Path(f"/run/user/{os.getuid()}/sdscheduler/socket")


def admin_socket_path(root: Path | None = None, env: Mapping[str, str] | None = None) -> Path:
    """Match `sdscheduler/src/config.cpp`'s host-only adminSocketPath precedence."""
    values = os.environ if env is None else env
    declared = values.get(ADMIN_SOCKET_ENV, "")
    if declared:
        return Path(declared)
    return socket_path(root=root, env=values).parent / ADMIN_SUBDIRECTORY / ADMIN_SOCKET_NAME


def existing_admin_socket(root: Path | None = None, env: Mapping[str, str] | None = None) -> Path | None:
    """Return the host-only admin Unix socket path if it exists (never following symlinks)."""
    import stat

    candidate = admin_socket_path(root=root, env=env)
    try:
        st = os.lstat(os.fspath(candidate))
    except OSError:
        return None
    return candidate if stat.S_ISSOCK(st.st_mode) else None


def inside_scheduler_job(env: Mapping[str, str] | None = None) -> bool:
    values = os.environ if env is None else env
    return bool(values.get("SEEDDESK_JOB_ID") or values.get("SEEDDESK_TEST_WORKER_CPUS"))


def inside_isolated_sandbox(env: Mapping[str, str] | None = None) -> bool:
    values = os.environ if env is None else env
    return bool(
        values.get("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE")
        or values.get("SEEDDESK_ISOLATED_VALIDATION") == "1"
    )


def request_queue(request: Mapping[str, object]) -> object:
    """The queue a service's request summary names; a service before the rename names it by the older field."""
    return request.get("queue", request.get(LEGACY_QUEUE_FIELD))


def with_legacy_queue(message: dict[str, object]) -> dict[str, object]:
    """Name the message's queue under the older field as well, which a service before the rename reads."""
    if "queue" in message:
        message[LEGACY_QUEUE_FIELD] = message["queue"]
    return message


def default_standing(env: Mapping[str, str] | None = None) -> tuple[str, list[int]]:
    values = os.environ if env is None else env
    standing_file = values.get(STANDING_FILE_ENV, "").strip()
    if standing_file:
        fresh = read_chat_standing(Path(standing_file))
        if fresh is not None:
            return fresh
    if values.get("SEEDDESK_GATE_LANDING"):
        queue = values.get(QUEUE_ENV, "").strip() or MAIN_QUEUE
        priority = parse_priority(values.get(PRIORITY_ENV, "").strip()) or [
            APP_TIER_MUTATOR,
            TIER_MERGE_MANAGER,
        ]
        return queue, priority
    queue = values.get(QUEUE_ENV, "").strip() or MAIN_QUEUE
    priority = parse_priority(values.get(PRIORITY_ENV, "").strip()) or [
        APP_TIER_MUTATOR,
        TIER_NORMAL,
    ]
    return queue, priority


#: SDScheduler reads an `assets` entry's `commit` from its checkout, a clone, and never runs Git in a gate's snapshot.
PINNED_ASSET_COMMITS_FEATURE = "pinned_asset_commits_v1"
# A `run` may name a `commit` of its working folder's repository: the job runs that commit, with its Git data.
RUN_COMMIT_FEATURE = "run_commit_v1"


def asset_entries(root: Path, *, include_base: bool = True) -> list[dict]:
    """Translate `SEEDDESK_APP_REPOSITORIES` into SDScheduler's `assets` list. Sends clone path +
    commit when SDScheduler advertises `PINNED_ASSET_COMMITS_FEATURE`; falls back to the gate's
    snapshot path for older services.
    """
    import app_location
    import asset_repository_pins

    try:
        repositories = app_location.host_repositories()
    except app_location.HostInputError:
        return []
    clones: dict[str, Path] | None = None
    entries = []
    for repo in repositories:
        checkout = repo.checkout.resolve()
        entry: dict[str, object] = {
            "name": repo.name,
            "checkout": os.fspath(checkout),
            "base": repo.base if include_base else None,
        }
        if asset_repository_pins.is_snapshot(Path(root).resolve(), checkout):
            if clones is None:
                clones = (asset_repository_pins.pinned_clones(root=Path(root).resolve())
                          if supports_feature(PINNED_ASSET_COMMITS_FEATURE, root=root) else {})
            clone = clones.get(repo.name)
            commit = checkout.name
            if clone is not None and len(commit) in (40, 64) and not commit.strip("0123456789abcdef"):
                entry["checkout"] = os.fspath(Path(clone).resolve())
                entry["commit"] = commit
        entries.append(entry)
    return entries


def _connect_raw(path: Path, timeout: float | None = 30.0) -> socket.socket:
    """Connect to SDScheduler's Unix socket, waiting up to `timeout` (None: forever) for an accept
    slot. Uses blocking mode + `SO_SNDTIMEO` rather than `settimeout()`, because nonblocking
    `connect()` fails immediately with `EAGAIN` on a full accept queue.
    """

    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        if timeout is not None and timeout > 0:
            seconds = int(timeout)
            microseconds = int((timeout - seconds) * 1_000_000)
            if seconds == 0:
                # A zero send timeout means waiting forever.
                microseconds = max(1, microseconds)
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDTIMEO, struct.pack("@ll", seconds, microseconds))
        elif timeout is not None:
            sock.setblocking(False)
        unix_socket_address.connect(sock, path)
        if timeout is not None and timeout > 0:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDTIMEO, struct.pack("@ll", 0, 0))
            sock.settimeout(timeout)
    except OSError as error:
        sock.close()
        if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
            raise SchedulerUnavailable(
                f"Cannot connect to SDScheduler at {path}: its connection queue stayed full for "
                f"{timeout if timeout is not None else 0} seconds ({error})") from error
        raise SchedulerUnavailable(f"Cannot connect to SDScheduler at {path}: {error}") from error
    return sock


def ensure_service(root: Path, env: Mapping[str, str] | None = None) -> Path:
    values = os.environ if env is None else env
    path = socket_path(root, values)
    try:
        sock = _connect_raw(path, timeout=5.0)
        sock.close()
        return path
    except SchedulerUnavailable:
        if inside_isolated_sandbox(values):
            raise
    ensure_script = root / "scripts" / "sdscheduler-ensure.sh"
    if not ensure_script.is_file():
        ensure_script = SCRIPTS / "sdscheduler-ensure.sh"
    if not ensure_script.is_file():
        raise SchedulerUnavailable(
            f"SDScheduler is not listening at {path} and {ensure_script} is absent."
        )
    completed = subprocess.run(
        [os.fspath(ensure_script), "--repo", os.fspath(root)],
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout).strip()
        raise SchedulerUnavailable(f"Could not start SDScheduler: {detail or f'exit {completed.returncode}'}")
    sock = _connect_raw(path, timeout=5.0)
    sock.close()
    return path


def _open_connection(
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
    timeout: float | None = 30.0,
) -> tuple[socket.socket, Path]:
    resolved = sock_path if sock_path is not None else socket_path(root)
    try:
        return _connect_raw(resolved, timeout=timeout), resolved
    except SchedulerUnavailable:
        if not auto_start or root is None or sock_path is not None:
            raise
    resolved = ensure_service(root)
    return _connect_raw(resolved, timeout=timeout), resolved


def _read_json_line(stream) -> dict:
    raw = stream.readline()
    if not raw:
        raise SchedulerUnavailable("SDScheduler closed the connection without replying.")
    try:
        value = json.loads(raw.decode("utf-8", errors="replace"))
    except ValueError as error:
        raise SchedulerError(f"SDScheduler returned malformed JSON: {error}") from error
    if not isinstance(value, dict):
        raise SchedulerError("SDScheduler returned a non-object JSON reply.")
    return value


def send_request(
    payload: dict,
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
    timeout: float | None = 30.0,
) -> dict:
    """Send one JSON command over SDScheduler's Unix socket. Sandboxed chats have no socket access,
    so read-only `BROKERED_COMMANDS` route through the build broker (`ask_through_broker`).
    """
    cmd_name = str(payload.get("command", "request"))
    if sock_path is None and cmd_name in BROKERED_COMMANDS and broker_client() is not None:
        try:
            sock, _resolved = _open_connection(root=root, auto_start=False, timeout=timeout)
        except SchedulerUnavailable:
            return ask_through_broker(payload, timeout=timeout)
    else:
        sock, _resolved = _open_connection(root=root, sock_path=sock_path, auto_start=auto_start, timeout=timeout)
    try:
        encoded = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        sock.sendall(encoded)
        with sock.makefile("rb") as reader:
            reply = _read_json_line(reader)
    except OSError as error:
        raise SchedulerUnavailable(f"SDScheduler {cmd_name} failed: {error}") from error
    finally:
        sock.close()
    if "error" in reply:
        raise SchedulerError(str(reply["error"]))
    return reply


class AttemptReporter:
    """Tracks a gate attempt in SDScheduler (`sdscheduler/src/attempts.hpp`); the open socket acts
    as the attempt's lease so crash leaves it detached. Sends full-state snapshots to recover across
    restarts/re-execs, never raises, and backs off when unsupported.
    """

    CONNECT_TIMEOUT = 5.0
    RETRY_SECONDS = 2.0

    def __init__(self, attempt_id: str, *, root: Path | None, request_kind: str | None = None,
                 chat_id: str | None = None, worktree: str | None = None,
                 started_unix_ms: int | None = None, sock_path: Path | None = None) -> None:
        self.attempt_id = attempt_id
        self._root = root
        self._sock_path = sock_path
        self._identity: dict[str, object] = {"attempt_id": attempt_id}
        if request_kind:
            self._identity["request_kind"] = request_kind
        if chat_id:
            self._identity["chat_id"] = chat_id
        if worktree:
            self._identity["worktree"] = worktree
        if started_unix_ms and started_unix_ms > 0:
            self._identity["started_unix_ms"] = int(started_unix_ms)
        self._report: dict[str, object] = {}
        self._sent: dict[str, object] | None = None
        self._sock: socket.socket | None = None
        self._retry_at = 0.0
        self._unsupported = False

    @property
    def supported(self) -> bool:
        """False once SDScheduler refused to hold attempts at all."""
        return not self._unsupported

    def report(self, *, phase: str | None, request_id: int | None = None, proven_earlier: int = 0,
               judged_failed: int = 0, not_submitted: int = 0, forecast: Mapping[str, int] | None = None,
               eta_unix_ms: int | None = None, repetitions: int | None = None,
               outcome: str | None = None) -> None:
        """Send the gate's whole latest report; an unchanged report is not sent again. A report naming how the
        attempt ended is the gate's last word, so it tries the service at once even right after it failed."""

        report: dict[str, object] = {}
        if phase:
            report["phase"] = phase
        if request_id:
            report["request_id"] = int(request_id)
        if proven_earlier:
            report["proven_earlier"] = int(proven_earlier)
        if judged_failed:
            report["judged_failed"] = int(judged_failed)
        if not_submitted:
            report["not_submitted"] = int(not_submitted)
        if forecast is not None:
            report["forecast"] = {name: int(forecast.get(name, 0) or 0)
                                  for name in ("pending", "running", "passed", "proven", "failed")}
        if eta_unix_ms:
            report["eta_unix_ms"] = int(eta_unix_ms)
        if repetitions:
            report["repetitions"] = int(repetitions)
        if outcome:
            report["outcome"] = outcome
            self._retry_at = 0.0
        self._report = report
        self._deliver()
        if outcome:
            self._settle()

    def _settle(self) -> None:
        """Wait until SDScheduler recorded the last word: it closes the connection only once it took in every report
        and the closing, so whoever asks about the attempt after this gate ended reads how it ended."""

        sock, self._sock = self._sock, None
        if sock is None:
            return
        try:
            sock.shutdown(socket.SHUT_WR)
            sock.settimeout(self.CONNECT_TIMEOUT)
            while sock.recv(4096):
                pass
        except OSError:
            pass
        finally:
            sock.close()

    def close(self) -> None:
        """Release the attempt's connection. Without an outcome reported first, the attempt reads as detached."""

        sock, self._sock = self._sock, None
        if sock is not None:
            try:
                sock.close()
            except OSError:
                pass

    def _deliver(self) -> None:
        if self._unsupported or self._report == self._sent:
            return
        if self._sock is None:
            if time.monotonic() < self._retry_at:
                return
            self._open()
            return
        try:
            self._sock.sendall((json.dumps(self._report, separators=(",", ":")) + "\n").encode("utf-8"))
            self._sent = dict(self._report)
        except OSError:
            self.close()
            self._retry_at = 0.0
            self._open()

    def _open(self) -> None:
        try:
            sock, _resolved = _open_connection(root=self._root, sock_path=self._sock_path, auto_start=False,
                                               timeout=self.CONNECT_TIMEOUT)
        except (SchedulerUnavailable, OSError):
            self._retry_at = time.monotonic() + self.RETRY_SECONDS
            return
        opening = {"command": "attempt", **self._identity, **self._report}
        try:
            sock.sendall((json.dumps(opening, separators=(",", ":")) + "\n").encode("utf-8"))
            # The service answers the opening with one line and then only listens.
            with sock.makefile("rb") as reader:
                reply = _read_json_line(reader)
        except (OSError, SchedulerError):
            sock.close()
            self._retry_at = time.monotonic() + self.RETRY_SECONDS
            return
        if "error" in reply:
            sock.close()
            if "Unknown command" in str(reply["error"]):
                # A scheduler from before attempts: it never holds one, so asking again only costs the gate.
                self._unsupported = True
            else:
                # A service that is stopping refuses every command for a while; the next report asks again.
                self._retry_at = time.monotonic() + self.RETRY_SECONDS
            return
        started = reply.get("started_unix_ms")
        if isinstance(started, int) and started > 0:
            self._identity["started_unix_ms"] = started
        sock.settimeout(self.CONNECT_TIMEOUT)
        self._sock = sock
        self._sent = dict(self._report)


#: The read-only commands a chat's build broker forwards to SDScheduler (`SCHEDULER_QUERY_COMMANDS` in
#: crates/seeddesk-mutator-backend/src/gate/protocol.rs): what the service selects, keys and has recorded.
BROKERED_COMMANDS = frozenset({
    "status", "plan", "flake-plan", "proof-status", "flake-status", "repository-acceptance", "first-build",
})
BROKER_CLIENT_ENV = "SEEDDESK_MUTATOR_BUILD_CLIENT"
BROKER_SOCKET_ENV = "SEEDDESK_MUTATOR_BUILD_SOCKET"
BROKER_QUERY_ARGUMENT = "--seeddesk-mutator-sdscheduler-query-client"


def broker_client(env: Mapping[str, str] | None = None) -> str | None:

    values = os.environ if env is None else env
    client, socket_path = values.get(BROKER_CLIENT_ENV, ""), values.get(BROKER_SOCKET_ENV, "")
    return client if os.path.isabs(client) and os.path.isabs(socket_path) else None


def ask_through_broker(payload: Mapping[str, object], *, timeout: float | None = 30.0) -> dict:

    client = broker_client()
    if client is None:
        raise SchedulerUnavailable("this process reaches no SDScheduler and names no build broker to ask")
    try:
        completed = subprocess.run([client, BROKER_QUERY_ARGUMENT], input=json.dumps(payload),
                                   capture_output=True, text=True, check=False,
                                   timeout=None if timeout is None else timeout + 30)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise SchedulerUnavailable(f"this chat's build broker did not answer: {error}") from error
    lines = [line for line in completed.stdout.splitlines() if line.strip()]
    if completed.returncode != 0 or len(lines) != 1:
        said = (completed.stderr or completed.stdout).strip()[-2000:]
        raise SchedulerUnavailable(f"this chat's build broker could not ask SDScheduler: {said}")
    try:
        reply = json.loads(lines[0])
    except json.JSONDecodeError as error:
        raise SchedulerError(f"this chat's build broker relayed no JSON reply: {error}") from error
    if not isinstance(reply, dict):
        raise SchedulerError("this chat's build broker relayed a reply that is no JSON object")
    if "error" in reply:
        raise SchedulerError(str(reply["error"]))
    return reply


ATTEMPT_ID_ENVS = (
    "SEEDDESK_GATE_ATTEMPT_ID",
    "SEEDDESK_GATE_PROGRESS_ATTEMPT",
    "SEEDDESK_FLAKE_ATTEMPT",
    "SEEDDESK_DIAGNOSTIC_ID",
)


def default_attempt_id() -> str | None:
    for name in ATTEMPT_ID_ENVS:
        raw = os.environ.get(name, "").strip()
        if raw and len(raw) <= 128 and all(0x20 <= ord(ch) <= 0x7E for ch in raw):
            return raw
    return None


def default_chat_id(env: Mapping[str, str] | None = None) -> str | None:
    values = os.environ if env is None else env
    raw = values.get(CHAT_ID_ENV, "").strip()
    if len(raw) == 32 and all(ch in "0123456789abcdef" for ch in raw):
        return raw
    return None


def default_request_kind(env: Mapping[str, str] | None = None) -> str | None:
    values = os.environ if env is None else env
    raw = values.get(REQUEST_KIND_ENV, "").strip()
    if not raw and values.get("SEEDDESK_GATE_LANDING"):
        raw = "merge_manager"
    if raw and len(raw) <= 64 and all(ch.isdigit() or ("a" <= ch <= "z") or ch in "_-." for ch in raw):
        return raw
    return None


BACKGROUND_WORK_STATUS_ENV = "SEEDDESK_BACKGROUND_WORK_STATUS_PATH"
BACKGROUND_WORK_STATUS_NAME = "background-work-status-v1.json"
BACKGROUND_WORK_STATUS_SCHEMA = 1
MAX_BACKGROUND_WORK_STATUS_BYTES = 4096


def background_work_status_path() -> Path | None:
    override = os.environ.get(BACKGROUND_WORK_STATUS_ENV)
    if override:
        return Path(override)
    xdg_runtime = os.environ.get("XDG_RUNTIME_DIR")
    if not xdg_runtime:
        return None
    base = Path(xdg_runtime)
    if not base.is_absolute():
        return None
    return base / "seeddesk" / BACKGROUND_WORK_STATUS_NAME


def require_background_work_for_heavy_job(
    job_description: str,
    status_path: Path | None = None,
) -> None:
    path = status_path if status_path is not None else background_work_status_path()
    if path is None:
        return
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
    try:
        fd = os.open(os.fspath(path), flags)
    except FileNotFoundError:
        return
    except OSError as exc:
        raise SchedulerError(
            f"Cannot start {job_description}: SeedDesk could not verify background work "
            f"protection status ({exc}). Heavy builds and gates are paused until "
            f"background work protection is restored."
        ) from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise SchedulerError(
                f"Cannot start {job_description}: SeedDesk could not verify background work "
                f"protection status ({path} is not a regular file). Heavy builds and gates are "
                f"paused until background work protection is restored."
            )
        if st.st_uid != os.geteuid():
            raise SchedulerError(
                f"Cannot start {job_description}: SeedDesk could not verify background work "
                f"protection status ({path} is owned by uid {st.st_uid}, not {os.geteuid()}). "
                f"Heavy builds and gates are paused until background work protection is restored."
            )
        if st.st_size > MAX_BACKGROUND_WORK_STATUS_BYTES:
            raise SchedulerError(
                f"Cannot start {job_description}: SeedDesk could not verify background work "
                f"protection status ({path} exceeds {MAX_BACKGROUND_WORK_STATUS_BYTES} bytes). "
                f"Heavy builds and gates are paused until background work protection is restored."
            )
        raw = b""
        while len(raw) <= MAX_BACKGROUND_WORK_STATUS_BYTES:
            chunk = os.read(fd, MAX_BACKGROUND_WORK_STATUS_BYTES + 1 - len(raw))
            if not chunk:
                break
            raw += chunk
    finally:
        os.close(fd)
    if len(raw) > MAX_BACKGROUND_WORK_STATUS_BYTES:
        raise SchedulerError(
            f"Cannot start {job_description}: SeedDesk could not verify background work "
            f"protection status ({path} exceeds {MAX_BACKGROUND_WORK_STATUS_BYTES} bytes). "
            f"Heavy builds and gates are paused until background work protection is restored."
        )
    try:
        document = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise SchedulerError(
            f"Cannot start {job_description}: SeedDesk could not verify background work "
            f"protection status (invalid JSON in {path}: {exc}). Heavy builds and gates are "
            f"paused until background work protection is restored."
        ) from exc
    if (
        not isinstance(document, dict)
        or document.get("schema") != BACKGROUND_WORK_STATUS_SCHEMA
        or not isinstance(document.get("available"), bool)
    ):
        raise SchedulerError(
            f"Cannot start {job_description}: SeedDesk could not verify background work "
            f"protection status (unexpected status document in {path}). Heavy builds and gates "
            f"are paused until background work protection is restored."
        )
    if document["available"]:
        return
    reason = document.get("reason")
    if not isinstance(reason, str) or not reason.strip():
        reason = "The background-work control group could not be validated."
    else:
        reason = " ".join(reason.split())
    raise SchedulerError(
        f"Cannot start {job_description}: background work protection is unavailable ({reason}). "
        f"Heavy builds and gates are paused so they cannot starve the desktop. "
        f"Use Retry in the desktop warning notice once background work protection is restored."
    )


def submit(
    worktree: Path,
    *,
    base: str = "",
    jobs: Sequence[str] | None = None,
    job_specs: Sequence[dict] | None = None,
    mode: str | None = None,
    failed: Sequence[str] = (),
    select_all: bool = False,
    dirty: bool = False,
    skip_clean_check: bool = False,
    ignore_proofs: bool = False,
    record_proofs: bool = True,
    only: Sequence[str] = (),
    focus: Sequence[str] = (),
    repeat: int = 1,
    contention_seed: int | None = None,
    extra_env: Mapping[str, str] | None = None,
    assets: Sequence[dict] | None = None,
    queue: str | None = None,
    priority: int | Sequence[int] | None = None,
    replace_key: str | None = None,
    replaceable: bool | None = None,
    attempt_id: str | None = None,
    request_kind: str | None = None,
    chat_id: str | None = None,
    export_paths: Sequence[str] = (),
    export_dir: Path | None = None,
    export_evidence_only: bool = False,
    local_only: bool = False,
    keep_going: bool = True,
    stop_on_failure: bool = False,
    stop_siblings_on_failure: bool = False,
    early_occurrences_over: Sequence[int] | None = None,
    expand_dependencies: bool = True,
    skip_unreadable_apps: bool = False,
    accept_known_advisories: bool = False,
    accept_unreadable_audits: bool = False,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict:
    """Submit a job selection request to SDScheduler.

    `accept_known_advisories` asks for a person's runtime build that continues
    past a known security advisory (ACCEPT_KNOWN_ADVISORIES=1 on make
    run-fast). SDScheduler admits it only for explicit jobs exported to this
    machine that record no proof and belong to no gate attempt, kind or chat.
    `accept_unreadable_audits` (ACCEPT_UNREADABLE_AUDITS=1) is admitted the same
    way, for a crate only an audit set that could not be read might vouch for.

    With `early_occurrences_over`, occurrences of `job_specs` may start before
    the ones their `after_occurrences` name have passed, while no other request
    at or above that priority has an unstarted job. A service that does not
    know the field ignores it and keeps the order.

    Every job of a request with `local_only`, or with `export_paths` not declared
    `export_evidence_only`, runs on this machine: exported build outputs are
    installed or run here, so they are never built on a gate runner server.

    With `mode="pending"` SDScheduler selects the pending jobs itself and its
    reply's `plan` says, as `plan` does, why each queued job is pending, in the
    order it runs them; `failed` names the jobs to run first.
    """
    del expand_dependencies
    require_background_work_for_heavy_job("scheduled test or build job")
    default_queue, default_prio = default_standing()
    effective_prio = default_prio if priority is None else parse_priority(priority)
    if effective_prio is None:
        raise ValueError(f"invalid priority tuple: {priority!r}")
    message: dict[str, object] = {
        "command": "submit",
        "worktree": os.fspath(worktree.resolve()),
        "base": base,
        "assets": list(assets) if assets is not None else [],
        "queue": queue or default_queue,
        "priority": effective_prio,
    }
    effective_attempt = attempt_id if attempt_id is not None else default_attempt_id()
    if effective_attempt:
        message["attempt_id"] = effective_attempt
    effective_kind = request_kind if request_kind is not None else default_request_kind()
    if effective_kind:
        message["request_kind"] = effective_kind
    effective_chat = chat_id if chat_id is not None else default_chat_id()
    if effective_chat:
        message["chat_id"] = effective_chat
    if jobs:
        message["jobs"] = list(jobs)
    if job_specs:
        message["job_specs"] = [dict(spec) for spec in job_specs]
    if mode:
        message["mode"] = mode
    if failed:
        message["failed"] = list(failed)
    if select_all:
        message["all"] = True
    if dirty:
        message["dirty"] = True
    if ignore_proofs:
        message["ignore_proofs"] = True
    if not record_proofs:
        message["record_proofs"] = False
    if stop_on_failure or not keep_going:
        message["stop_on_failure"] = True
    if stop_siblings_on_failure:
        message["stop_siblings_on_failure"] = True
    if early_occurrences_over is not None:
        message["early_occurrences_over"] = list(early_occurrences_over)
    if only:
        message["only"] = list(only)
    if focus:
        message["focus"] = list(focus)
    if repeat > 1:
        message["repeat"] = repeat
    if contention_seed is not None:
        message["contention_seed"] = contention_seed
    if extra_env:
        message["env"] = dict(extra_env)
    if replace_key is not None:
        message["replace_key"] = replace_key
    elif replaceable is not None:
        message["replaceable"] = replaceable
    if export_paths:
        if export_dir is None:
            raise ValueError("export_dir is required when export_paths is set")
        message["export_paths"] = list(export_paths)
        message["export_dir"] = os.fspath(export_dir.resolve())
        if export_evidence_only:
            message["export_evidence_only"] = True
    if local_only:
        message["local_only"] = True
    if skip_unreadable_apps:
        # The app builder's request: an asset repository app whose jobs cannot be read is left out, not refused.
        message["skip_unreadable_apps"] = True
    if accept_known_advisories:
        message["accept_known_advisories"] = True
    if accept_unreadable_audits:
        message["accept_unreadable_audits"] = True
    return send_request(
        with_legacy_queue(message),
        root=root or worktree,
        sock_path=sock_path,
        auto_start=auto_start,
        timeout=120.0,
    )


def run_adhoc(
    workdir: Path,
    exec_cmd: str,
    *,
    kind: str = "check",
    label: str = "adhoc",
    history_key: str | None = None,
    dirty: bool = True,
    local_only: bool = False,
    memory_mib: int | None = None,
    time_limit_seconds: int | None = None,
    cache: str | None = None,
    extra_env: Mapping[str, str] | None = None,
    assets: Sequence[dict] | None = None,
    queue: str | None = None,
    priority: int | Sequence[int] | None = None,
    commit: str | None = None,
    replace_key: str | None = None,
    attempt_id: str | None = None,
    request_kind: str | None = None,
    chat_id: str | None = None,
    export_paths: Sequence[str] = (),
    export_dir: Path | None = None,
    export_evidence_only: bool = False,
    export_exclude: Sequence[str] = (),
    export_results: Sequence[str] = (),
    diagnostic_inputs: Mapping[str, object] | None = None,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict:
    """Submit an ad-hoc `run` command. `export_paths` or `export_results` (`RESULT_EXPORTS_FEATURE`,
    replaced whole in `export_dir`) pin execution to this machine; `export_evidence_only` allows
    remote execution and exports within bounds via `EVIDENCE_EXPORTS_FEATURE`.
    """
    require_background_work_for_heavy_job("ad-hoc build or test job")
    default_queue, default_prio = default_standing()
    effective_prio = default_prio if priority is None else parse_priority(priority)
    if effective_prio is None:
        raise ValueError(f"invalid priority tuple: {priority!r}")
    message: dict[str, object] = {
        "command": "run",
        "workdir": os.fspath(workdir.resolve()),
        "exec": exec_cmd,
        "kind": kind,
        "label": label,
        "dirty": dirty,
        "local_only": local_only,
        "assets": list(assets) if assets is not None else [],
        "queue": queue or default_queue,
        "priority": effective_prio,
    }
    effective_attempt = attempt_id if attempt_id is not None else default_attempt_id()
    if effective_attempt:
        message["attempt_id"] = effective_attempt
    effective_kind = request_kind if request_kind is not None else default_request_kind()
    if effective_kind:
        message["request_kind"] = effective_kind
    effective_chat = chat_id if chat_id is not None else default_chat_id()
    if effective_chat:
        message["chat_id"] = effective_chat
    if memory_mib is not None:
        message["memory_mib"] = memory_mib
    if history_key:
        message["history_key"] = history_key
    if time_limit_seconds is not None:
        message["time_limit_seconds"] = time_limit_seconds
    if cache:
        message["cache"] = cache
    if extra_env:
        message["env"] = dict(extra_env)
    if commit is not None:
        # That commit of `workdir`'s repository, never its working tree.
        message["commit"] = commit
        message["dirty"] = False
    if replace_key is not None:
        message["replace_key"] = replace_key
    if export_paths or export_results:
        if export_dir is None:
            raise ValueError("export_dir is required when export_paths or export_results is set")
        message["export_dir"] = os.fspath(export_dir.resolve())
    if export_paths:
        message["export_paths"] = list(export_paths)
        if export_evidence_only:
            message["export_evidence_only"] = True
            if export_exclude:
                message["export_exclude"] = list(export_exclude)
    if export_results:
        message["export_results"] = list(export_results)
    if diagnostic_inputs is not None:
        payloads = _diagnostic_inputs.validate_package(diagnostic_inputs)
        raw_files = diagnostic_inputs["files"]
        assert isinstance(raw_files, list)
        message["diagnostic_inputs"] = {
            "schema": 1,
            "files": [
                {**meta, "data_base64": item["data_base64"]}
                for item, (meta, _data) in zip(raw_files, payloads)
            ],
        }
    return send_request(
        with_legacy_queue(message),
        root=root or workdir,
        sock_path=sock_path,
        auto_start=auto_start,
        timeout=120.0,
    )


def status(
    req_id: int | None = None,
    *,
    attempt_id: str | None = None,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = False,
) -> dict:
    payload: dict[str, object] = {"command": "status"}
    if req_id is not None:
        payload["id"] = int(req_id)
    elif attempt_id:
        payload["attempt_id"] = attempt_id
    return send_request(payload, root=root, sock_path=sock_path, auto_start=auto_start, timeout=15.0)


def job_stats(
    *,
    since_history_revision: int | None = None,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = False,
) -> dict:
    payload: dict[str, object] = {"command": "job-stats"}
    if since_history_revision is not None and since_history_revision > 0:
        payload["since_history_revision"] = int(since_history_revision)
    return send_request(payload, root=root, sock_path=sock_path, auto_start=auto_start, timeout=15.0)


def job_history(
    job: str,
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = False,
) -> dict:
    return send_request(
        {"command": "history", "job": job},
        root=root,
        sock_path=sock_path,
        auto_start=auto_start,
        timeout=15.0,
    )


def plan(
    worktree: Path,
    *,
    base: str = "",
    assets: Sequence[dict] | None = None,
    select_all: bool = False,
    dirty: bool = False,
    skip_clean_check: bool = False,
    ignore_proofs: bool = False,
    failed: Sequence[str] = (),
    key_jobs: Sequence[str] = (),
    environments: bool = False,
    head_tree: str | None = None,
    asset_trees: Mapping[str, str] | None = None,
    skip_unreadable_apps: bool = False,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict:
    """Query SDScheduler's read-only pending job plan (run order, `failed` first, keys, `reasons`;
    `base=""` for no base). `key_jobs` adds `named_keys`/`named_environments` even for non-pending
    jobs; `head_tree`/`asset_trees` substitute trial trees; `skip_unreadable_apps` omits unreadable
    apps instead of failing.
    """
    payload: dict[str, object] = {
        "command": "plan",
        "worktree": os.fspath(worktree.resolve()),
        "base": base,
        "assets": list(assets) if assets is not None else [],
    }
    if select_all:
        payload["all"] = True
    if dirty:
        payload["dirty"] = True
    if skip_clean_check:
        payload["skip_clean_check"] = True
    if ignore_proofs:
        payload["ignore_proofs"] = True
    if failed:
        payload["failed"] = list(failed)
    if key_jobs:
        payload["key_jobs"] = list(key_jobs)
    if environments:
        payload["environments"] = True
    if head_tree is not None:
        payload["head_tree"] = head_tree
    if asset_trees:
        payload["asset_trees"] = dict(asset_trees)
    if skip_unreadable_apps:
        payload["skip_unreadable_apps"] = True
    return send_request(
        payload,
        root=root or worktree,
        sock_path=sock_path,
        auto_start=auto_start,
        timeout=120.0,
    )


def flake_plan(
    worktree: Path,
    *,
    base: str = "",
    assets: Sequence[dict] | None = None,
    repairs: str | Mapping[str, object] | None = None,
    gate_base: str = "",
    failed: Sequence[str] = (),
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict:
    """Query flake proofs HEAD owes against `base`: entries give `passed` vs `unsettled_runs`
    (numbered after held), with `lint_plan` first. `repairs` passes `SEEDDESK_GATE_REPAIRS` as
    received with `gate_base`; SDScheduler refuses mismatched ranges.
    """
    payload: dict[str, object] = {
        "command": "flake-plan",
        "worktree": os.fspath(worktree.resolve()),
        "base": base,
        "assets": list(assets) if assets is not None else [],
    }
    if repairs is not None:
        payload["repairs"] = repairs if isinstance(repairs, str) else dict(repairs)
        payload["gate_base"] = gate_base
    if failed:
        payload["failed"] = list(failed)
    return send_request(
        payload,
        root=root or worktree,
        sock_path=sock_path,
        auto_start=auto_start,
        timeout=120.0,
    )


def proof_status(
    keys: Sequence[str],
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict[str, bool]:
    """Whether SDScheduler holds each of `keys` as a job proof (a line of its `proofs.txt`)."""

    reply = send_request({"command": "proof-status", "keys": list(keys)}, root=root, sock_path=sock_path,
                         auto_start=auto_start, timeout=60.0)
    proven = reply.get("proven") or {}
    return {key: bool(proven.get(key)) for key in keys}


def flake_status(
    keys: Sequence[str],
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict[str, int]:
    """How many passing Flake Gate runs SDScheduler holds of each of `keys`; five prove one."""

    reply = send_request({"command": "flake-status", "keys": list(keys)}, root=root, sock_path=sock_path,
                         auto_start=auto_start, timeout=60.0)
    passes = reply.get("passes") or {}
    return {key: int(passes.get(key) or 0) for key in keys}


def repository_acceptance(
    seeddesk: str,
    repository: str,
    commit: str,
    apps: Sequence[str],
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> set[str]:

    reply = send_request({"command": "repository-acceptance", "seeddesk": seeddesk, "repository": repository,
                          "commit": commit, "apps": list(apps)}, root=root, sock_path=sock_path,
                         auto_start=auto_start, timeout=30.0)
    accepted = reply.get("accepted_apps") or ()
    return {str(app) for app in accepted if app in apps}


def first_build(
    repository: str,
    commit: str,
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
    auto_start: bool = True,
) -> dict | None:

    reply = send_request({"command": "first-build", "repository": repository, "commit": commit}, root=root,
                         sock_path=sock_path, auto_start=auto_start, timeout=30.0)
    record = reply.get("record")
    return record if reply.get("recorded") and isinstance(record, dict) else None


def supports_feature(
    feature: str,
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> bool:
    try:
        info = status(root=root, sock_path=sock_path, auto_start=True)
    except SchedulerError:
        return False
    features = info.get("features")
    return isinstance(features, list) and feature in features


def ask_admin(
    payload: Mapping[str, object],
    *,
    root: Path | None = None,
    admin_sock_path: Path | None = None,
    timeout: float = 15.0,
) -> dict:
    resolved = admin_sock_path if admin_sock_path is not None else admin_socket_path(root=root)
    return send_request(
        dict(payload),
        root=root,
        sock_path=resolved,
        auto_start=False,
        timeout=timeout,
    )


def accept_repository(
    seeddesk: str,
    repository: str,
    commit: str,
    apps: Sequence[str],
    *,
    root: Path | None = None,
    admin_sock_path: Path | None = None,
) -> dict:
    """Record, through the host-only admin socket, that a gate accepted `apps` of `repository` at `commit` with
    SeedDesk at `seeddesk`: one line per app in SDScheduler's `proofs.txt`."""
    return ask_admin(
        {
            "command": "accept-repository",
            "seeddesk": seeddesk,
            "repository": repository,
            "commit": commit,
            "apps": list(apps),
        },
        root=root,
        admin_sock_path=admin_sock_path,
    )


def record_first_build(
    seeddesk: str,
    repository: str,
    commit: str,
    *,
    root: Path | None = None,
    admin_sock_path: Path | None = None,
) -> dict:
    return ask_admin(
        {
            "command": "record-first-build",
            "seeddesk": seeddesk,
            "repository": repository,
            "commit": commit,
        },
        root=root,
        admin_sock_path=admin_sock_path,
    )


def cancel(
    req_id: int,
    *,
    wait: bool = True,
    root: Path | None = None,
    sock_path: Path | None = None,
    timeout: float = 10.0,
) -> dict:
    payload: dict[str, object] = {"command": "cancel", "id": int(req_id)}
    if not wait:
        payload["wait"] = False
    return send_request(
        payload,
        root=root,
        sock_path=sock_path,
        auto_start=False,
        timeout=timeout,
    )


def stop_jobs(
    req_id: int,
    job_ids: Sequence[str] = (),
    *,
    stop_admission: bool = False,
    kill_running: bool = True,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> dict:
    payload: dict[str, object] = {
        "command": "stop-jobs",
        "id": int(req_id),
        "jobs": list(job_ids),
        "stop_admission": bool(stop_admission),
        "kill_running": bool(kill_running),
    }
    return send_request(
        payload,
        root=root,
        sock_path=sock_path,
        auto_start=False,
        timeout=30.0,
    )


def why_waiting(
    job: str,
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> dict:
    return send_request(
        {"command": "why-waiting", "job": job},
        root=root,
        sock_path=sock_path,
        auto_start=False,
        timeout=15.0,
    )


def prioritize(
    updates: Sequence[dict],
    *,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> dict:
    return send_request(
        {"command": "prioritize", "updates": [with_legacy_queue(dict(update)) for update in updates]},
        root=root,
        sock_path=sock_path,
        auto_start=False,
        timeout=15.0,
    )


def fetch_artifacts(
    req_id: int,
    job: str,
    dest: Path | None = None,
    *,
    max_bytes: int | None = None,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> dict:
    """Fetch a failed job's kept VM artifacts. With `max_bytes` (a service
    advertising `EVIDENCE_EXPORTS_FEATURE`) only the smallest files within it
    come, and the reply names the rest under `omitted`."""
    payload: dict[str, object] = {"command": "fetch-artifacts", "id": int(req_id), "job": job}
    if dest is not None:
        payload["dest"] = os.fspath(dest.resolve())
    if max_bytes is not None:
        payload["max_bytes"] = int(max_bytes)
    return send_request(payload, root=root, sock_path=sock_path, auto_start=False, timeout=900.0)


def _safe_job_name(job: str) -> str:
    return "".join(ch if (ch.isalnum() or ch in "._-") else "_" for ch in job) or "job"


def omitted_artifacts_line(fetched: Mapping[str, object], runner: object) -> str | None:
    omitted = fetched.get("omitted") or []
    if not omitted:
        return None
    names = ", ".join(str(item.get("path")) for item in omitted[:8] if isinstance(item, Mapping))
    more = int(fetched.get("omitted_files") or len(omitted)) - min(len(omitted), 8)
    return (
        f"Left {fetched.get('omitted_files', len(omitted))} larger file(s) of them, "
        f"{fetched.get('omitted_bytes', 0)} bytes, on {runner or 'local'}: {names}"
        + (f" and {more} more" if more > 0 else "")
    )


def fetch_failed_vm_artifacts(
    req_id: int,
    req_status: Mapping[str, object],
    dest_parent: Path,
    *,
    bounded: bool,
    root: Path | None = None,
    say: Callable[[str], None] = lambda line: print(line, flush=True),
) -> list[Path]:
    """Fetch failed jobs' kept VM artifacts into `dest_parent/req-<id>-<job>`, because SDScheduler
    stores them on the runner outside every sandbox. With `bounded=True`, fetches smallest files
    first within `EVIDENCE_FETCH_MAX_BYTES` and logs omitted ones.
    """
    fetched_paths: list[Path] = []
    for entry in req_status.get("jobs") or ():
        if not isinstance(entry, Mapping):
            continue
        if entry.get("state") != "failed" or not entry.get("vm_artifacts") or not entry.get("id"):
            continue
        job = str(entry["id"])
        dest = dest_parent / f"req-{req_id}-{_safe_job_name(job)}"
        if dest.exists():
            continue
        try:
            fetched = fetch_artifacts(
                req_id, job, dest=dest, max_bytes=EVIDENCE_FETCH_MAX_BYTES if bounded else None, root=root
            )
        except (SchedulerError, OSError) as error:
            say(f"Could not fetch the kept VM artifacts of {job}: {error}")
            continue
        fetched_paths.append(dest)
        say(f"Fetched failure artifacts for {job} to {fetched.get('path', dest)}.")
        left = omitted_artifacts_line(fetched, entry.get("runner"))
        if left is not None:
            say(left)
    return fetched_paths


def read_log(
    req_id: int,
    job: str,
    *,
    max_bytes: int = 262144,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> str | None:
    """Read a job's log tail through SDScheduler's IPC socket (works inside sandboxes)."""
    try:
        reply = send_request(
            {"command": "read-log", "id": int(req_id), "job": job, "max_bytes": int(max_bytes)},
            root=root,
            sock_path=sock_path,
            auto_start=False,
            timeout=15.0,
        )
    except SchedulerError:
        return None
    text = reply.get("text")
    return str(text) if isinstance(text, str) and text else None


_REAL_READ_LOG = read_log


def _read_log_tail_reply(
    req_id: int,
    job: str,
    *,
    max_bytes: int = 512 * 1024,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> tuple[str, bool | None]:
    """Return `(text, truncated_or_none)` from `read-log`; delegates to `read_log` if monkeypatched
    by tests, otherwise queries `send_request` directly to preserve the `truncated` flag.
    """
    if read_log is not _REAL_READ_LOG:
        text = read_log(req_id, job, max_bytes=max_bytes, root=root, sock_path=sock_path) or ""
        return text, None
    try:
        reply = send_request(
            {"command": "read-log", "id": int(req_id), "job": job, "max_bytes": int(max_bytes)},
            root=root,
            sock_path=sock_path,
            auto_start=False,
            timeout=15.0,
        )
    except SchedulerError:
        return "", None
    text = reply.get("text")
    if not isinstance(text, str) or not text:
        return "", None
    truncated = reply.get("truncated")
    return text, truncated if isinstance(truncated, bool) else None


#: Checkout directory for failed ad-hoc job logs (gitignored under `.artifacts/`). SDScheduler's own
#: logs sit outside sandboxes, so the client pages them here window by window.
FAILED_JOB_LOG_DIRECTORY = Path(".artifacts") / "failed-job-logs"
#: Where a large passed ad-hoc job's complete log is kept instead of flooding
#: standard output with megabytes of output.
FOCUSED_JOB_LOG_DIRECTORY = Path(".artifacts") / "focused-job-logs"
#: Passed ad-hoc logs up to this size print in full directly; longer ones keep
#: the complete log below `FOCUSED_JOB_LOG_DIRECTORY` and print their end plus path.
PASSED_LOG_INLINE_MAX_BYTES = 512 * 1024
#: Most of one log kept on disk. A longer log keeps its beginning there; every
#: window is still searched for failures, and the printed tail keeps its end.
FAILED_JOB_LOG_MAX_BYTES = 128 * 1024 * 1024
#: Newest logs each kept-log directory retains; older ones go as new ones arrive.
FAILED_JOB_LOGS_KEPT = 8
#: One read's window: the most SDScheduler answers at once.
LOG_WINDOW_BYTES = 512 * 1024
#: Bounds on printed failure excerpts after a failed ad-hoc job. Preserves per-failure limits from
#: `test_failure_diagnostics`, and counts excesses rather than dropping them silently.
FAILED_JOB_MAX_FAILURES = 1000
FAILED_JOB_EXCERPT_BYTES = 2 * 1024 * 1024


def read_log_window(
    req_id: int,
    job: str,
    offset: int,
    *,
    max_bytes: int = LOG_WINDOW_BYTES,
    root: Path | None = None,
    sock_path: Path | None = None,
) -> dict | None:
    """One window of a job's complete log from `offset`, through SDScheduler's
    IPC socket, or `None` when it cannot be read that way: a service without
    `read_log_range`, or a complete log already pruned."""
    try:
        reply = send_request(
            {"command": "read-log", "id": int(req_id), "job": job,
             "offset": int(offset), "max_bytes": int(max_bytes)},
            root=root,
            sock_path=sock_path,
            auto_start=False,
            timeout=30.0,
        )
    except SchedulerError:
        return None
    if not (reply.get("available") is True and isinstance(reply.get("text"), str)
            and isinstance(reply.get("next_offset"), int) and isinstance(reply.get("size"), int)
            and reply["next_offset"] >= offset):
        return None
    return reply


@dataclass
class KeptJobLog:

    path: Path | None
    searched: int
    complete: bool
    total: int | None = None
    reason: str = ""


class MaterializedLog(tuple):

    kept: KeptJobLog

    def __new__(cls, path: Path | None, text: str, kept: KeptJobLog) -> "MaterializedLog":
        self = super().__new__(cls, (path, text))
        self.kept = kept
        return self


def format_kept_log_line(job_label: str, path: Path, kept: KeptJobLog | None = None) -> str:
    if kept is None or (kept.complete and not kept.reason):
        return f"The complete log of {job_label} is {path}."
    if kept.complete:
        total_note = f" of {kept.total} bytes" if kept.total is not None else ""
        return f"The kept log of {job_label} is {path} ({kept.reason}{total_note})."
    reason = f" ({kept.reason})" if kept.reason else ""
    return (
        f"Only the last {kept.searched} bytes of {job_label}'s log were recovered at {path}"
        f"{reason}; earlier output is missing."
    )


def _readable_non_empty_file(path: Path) -> bool:
    try:
        return path.is_file() and path.stat().st_size > 0 and os.access(path, os.R_OK)
    except OSError:
        return False


def _job_log_windows(
    root: Path | None,
    req_id: int | None,
    job: str,
    entry: Mapping[str, object] | None,
    *,
    log_tail_text: str | None = None,
    tail_max_bytes: int = LOG_WINDOW_BYTES,
) -> tuple[Iterator[tuple[bytes, int | None]], bool, str, Path | None]:
    """Stream `(chunk, complete_size_or_none)` with `(complete, reason, readable_local_path)`.
    Fallback order: complete local file -> windowed `read-log` -> truncated local mirror -> tail
    `read-log` -> stored `log_tail`.
    """
    local_raw = entry.get("local_log") if entry is not None else None
    local_truncated = bool(entry.get("local_log_truncated")) if entry is not None else False
    runner = str(entry.get("runner") or "local") if entry is not None else "local"
    direct_raw = (
        (local_raw if not local_truncated else None)
        or (entry.get("log") if entry is not None and runner == "local" else None)
    )
    if direct_raw:
        path = Path(str(direct_raw))
        if _readable_non_empty_file(path):
            size = path.stat().st_size

            def local() -> Iterator[tuple[bytes, int | None]]:
                with path.open("rb") as stream:
                    while chunk := stream.read(LOG_WINDOW_BYTES):
                        yield chunk, size

            return local(), True, "", path

    fallback_tail = log_tail_text or (str(entry.get("log_tail") or "") if entry is not None else "")
    first = read_log_window(req_id, job, 0, root=root) if req_id is not None else None
    if req_id is not None and first is not None and (first["size"] > 0 or not fallback_tail):
        def windows() -> Iterator[tuple[bytes, int | None]]:
            reply = first
            while True:
                yield reply["text"].encode("utf-8", "replace"), reply["size"]
                offset = reply["next_offset"]
                if offset >= reply["size"] or offset == reply["offset"]:
                    return
                reply = read_log_window(req_id, job, offset, root=root)
                if reply is None:
                    raise OSError(f"SDScheduler stopped answering at byte {offset}")

        return windows(), True, "", None

    if local_raw and local_truncated:
        mirror = Path(str(local_raw))
        if _readable_non_empty_file(mirror):
            def truncated_mirror() -> Iterator[tuple[bytes, int | None]]:
                with mirror.open("rb") as stream:
                    while chunk := stream.read(LOG_WINDOW_BYTES):
                        yield chunk, None

            return truncated_mirror(), False, "only SDScheduler's truncated local copy remains", None

    text = ""
    truncated: bool | None = None
    if req_id is not None:
        text, truncated = _read_log_tail_reply(req_id, job, max_bytes=tail_max_bytes, root=root)
    if text:
        # A tail that SDScheduler says was not cut short is the whole log.
        whole = truncated is False
        raw_bytes = text.encode("utf-8", "replace")
        return (
            iter([(raw_bytes, len(raw_bytes) if whole else None)]),
            whole,
            "" if whole else "SDScheduler could not read the complete log",
            None,
        )
    if fallback_tail:
        raw_bytes = fallback_tail.encode("utf-8", "replace")
        return iter([(raw_bytes, None)]), False, "only the failure log tail was available", None
    return iter(()), False, "SDScheduler could not read the complete log", None


def _append_tail(buf: bytearray, chunk: bytes, max_bytes: int) -> None:
    if max_bytes <= 0 or not chunk:
        return
    if len(chunk) >= max_bytes:
        buf[:] = chunk[-max_bytes:]
        return
    buf.extend(chunk)
    overflow = len(buf) - max_bytes
    if overflow > 0:
        del buf[:overflow]


def read_failed_log_text(
    root: Path,
    job_id: str,
    *,
    req_id: int | None = None,
    entry: Mapping[str, object] | None = None,
    log_tail_text: str | None = None,
    dest_dir: Path | None = None,
    max_bytes: int = 262144,
) -> MaterializedLog:
    """Return `MaterializedLog(readable_path_or_none, tail_text)` with `.kept` provenance, keeping
    up to 128 MiB on disk while bounding `tail_text` to `max_bytes`. Still returns recovered text if
    writing to disk fails.
    """
    import shutil
    import atomic_file

    safe_name = _safe_job_name(job_id)
    base_dir = dest_dir if dest_dir is not None else (root / ".artifacts" / "test-jobs" / "runs")
    target_dir = base_dir / safe_name
    target = target_dir / "output.log"

    chunks, complete, reason, readable_local = _job_log_windows(
        root,
        req_id,
        job_id,
        entry,
        log_tail_text=log_tail_text,
        tail_max_bytes=max(max_bytes, LOG_WINDOW_BYTES),
    )

    if readable_local is not None:
        text = ""
        size = 0
        try:
            with readable_local.open("rb") as stream:
                size = stream.seek(0, os.SEEK_END)
                stream.seek(max(0, size - max_bytes))
                text = stream.read().decode("utf-8", errors="replace")
        except OSError:
            text = ""
        if dest_dir is None:
            return MaterializedLog(readable_local, text, KeptJobLog(readable_local, size, True, size, ""))
        try:
            target_dir.mkdir(parents=True, exist_ok=True)
            with readable_local.open("rb") as src, atomic_file.replacing(target, "wb") as dst:
                shutil.copyfileobj(src, dst)
            return MaterializedLog(target, text, KeptJobLog(target, size, True, size, ""))
        except OSError:
            return MaterializedLog(readable_local, text, KeptJobLog(readable_local, size, True, size, ""))

    first_chunk: tuple[bytes, int | None] | None = None
    try:
        for chunk, size in chunks:
            if chunk:
                first_chunk = (chunk, size)
                break
    except OSError as error:
        return MaterializedLog(None, "", KeptJobLog(None, 0, False, None, f"reading it stopped: {error}"))
    if first_chunk is None:
        return MaterializedLog(None, "", KeptJobLog(None, 0, False, 0, reason))

    searched = 0
    total: int | None = None
    tail_buf = bytearray()

    def stream_all(out: IO[bytes] | None) -> None:
        nonlocal searched, total, complete, reason
        unwritten: OSError | None = None

        def accept(chunk: bytes, size: int | None) -> None:
            nonlocal searched, total, unwritten
            if size is not None:
                total = size
            _append_tail(tail_buf, chunk, max_bytes)
            if out is not None and unwritten is None and searched < FAILED_JOB_LOG_MAX_BYTES:
                try:
                    out.write(chunk[:FAILED_JOB_LOG_MAX_BYTES - searched])
                except OSError as error:
                    unwritten = error
            searched += len(chunk)

        accept(*first_chunk)
        try:
            for chunk, size in chunks:
                accept(chunk, size)
        except OSError as error:
            complete, reason = False, f"reading it stopped: {error}"
        if unwritten is not None:
            raise unwritten

    kept: Path | None = target
    try:
        target_dir.mkdir(parents=True, exist_ok=True)
        with atomic_file.replacing(target, "wb") as out:
            stream_all(out)
    except OSError as error:
        kept = None
        reason = reason or f"it could not be kept: {error}"
        if searched == 0:
            stream_all(None)

    if complete:
        total = total if total is not None else searched
        if total > FAILED_JOB_LOG_MAX_BYTES and kept is not None:
            reason = f"only its first {FAILED_JOB_LOG_MAX_BYTES} bytes are kept"
    text = tail_buf.decode("utf-8", errors="replace")
    return MaterializedLog(kept, text, KeptJobLog(kept, searched, complete, total, reason))


def materialize_failed_log(
    root: Path,
    job_id: str,
    *,
    req_id: int | None = None,
    entry: Mapping[str, object] | None = None,
    log_tail_text: str | None = None,
    dest_dir: Path | None = None,
) -> Path | None:
    path, _text = read_failed_log_text(
        root,
        job_id,
        req_id=req_id,
        entry=entry,
        log_tail_text=log_tail_text,
        dest_dir=dest_dir,
    )
    return path


def _failed_job_log_windows(
    root: Path, req_id: int | None, job: str, entry: Mapping[str, object]
) -> tuple[Iterator[tuple[bytes, int | None]], bool, str]:
    chunks, complete, reason, _readable_local = _job_log_windows(root, req_id, job, entry)
    return chunks, complete, reason


def keep_failed_job_log(
    root: Path, req_id: int | None, job: str, entry: Mapping[str, object]
) -> tuple[KeptJobLog, FailureLog]:
    """Keep a failed job's log in the checkout while searching every streamed byte, even past the
    disk cap, so verbose output never hides a failure.
    """
    import atomic_file
    from test_failure_diagnostics import FailureLog

    safe = _safe_job_name(job)
    directory = root / FAILED_JOB_LOG_DIRECTORY
    target = directory / (f"req-{req_id}-{safe}.log" if req_id is not None else f"{safe}.log")
    reader = FailureLog(target, max_failures=FAILED_JOB_MAX_FAILURES)
    chunks, complete, reason = _failed_job_log_windows(root, req_id, job, entry)
    searched = 0
    total: int | None = None

    def search(stream: IO[bytes] | None) -> None:
        # A failed write ends keeping, never searching; it is raised once the
        # whole log was searched, so the partial file is discarded.
        nonlocal searched, total, complete, reason
        unwritten: OSError | None = None
        try:
            for chunk, size in chunks:
                total = size if size is not None else total
                reader.feed(chunk)
                if stream is not None and unwritten is None and searched < FAILED_JOB_LOG_MAX_BYTES:
                    try:
                        stream.write(chunk[:FAILED_JOB_LOG_MAX_BYTES - searched])
                    except OSError as error:
                        unwritten = error
                searched += len(chunk)
        except OSError as error:
            complete, reason = False, f"reading it stopped: {error}"
        reader.finish()
        if unwritten is not None:
            raise unwritten

    kept: Path | None = target
    try:
        directory.mkdir(parents=True, exist_ok=True)
        with atomic_file.replacing(target, "wb") as stream:
            search(stream)
    except OSError as error:
        kept = None
        reason = reason or f"it could not be kept: {error}"
        if searched == 0:
            search(None)
        runner = str(entry.get("runner") or "local")
        reader.path = Path(f"{runner}:{entry.get('log') or job}")
    if complete:
        total = total if total is not None else searched
        if total > FAILED_JOB_LOG_MAX_BYTES and kept is not None:
            reason = f"only its first {FAILED_JOB_LOG_MAX_BYTES} bytes are kept"
    if kept is not None:
        _prune_failed_job_logs(directory, keep=kept)
    return KeptJobLog(kept, searched, complete, total, reason), reader


def _prune_failed_job_logs(directory: Path, *, keep: Path) -> None:
    try:
        logs = [path for path in directory.iterdir() if path.suffix == ".log" and path.is_file()
                and not path.is_symlink()]
        logs.sort(key=lambda path: (path == keep, path.stat().st_mtime_ns, path.name), reverse=True)
    except OSError:
        return
    for old in logs[FAILED_JOB_LOGS_KEPT:]:
        try:
            old.unlink()
        except OSError:
            pass


def print_failed_job_evidence(
    root: Path, req_id: int | None, job: str, entry: Mapping[str, object]
) -> None:
    """Print framed failure excerpts from a failed job's complete log plus the kept-log path line.
    The Mutator build broker lifts these frames into a parked chat's wake, preserving them even when
    ordinary log output is omitted.
    """
    kept, reader = keep_failed_job_log(root, req_id, job, entry)
    blocks = reader.blocks(job, summary_bytes=FAILED_JOB_EXCERPT_BYTES)
    for block in blocks:
        print(block, flush=True)
    where = f" The log is kept at {kept.path}." if kept.path is not None else ""
    failures = len(blocks) - (1 if blocks and blocks[-1].startswith("[") else 0)
    found = (f"Kept {failures} failure excerpt{'s' if failures != 1 else ''} above"
             if failures else "Recognised no test panic, compiler error, failing make step or failing Python test")
    if kept.complete:
        size = kept.total if kept.total is not None else kept.searched
        note = f"; {kept.reason}" if kept.reason else ""
        print(f"{found} in {job}'s complete log ({size} bytes{note}).{where}", flush=True)
    else:
        print(f"{found} in only the last {kept.searched} bytes of {job}'s log ({kept.reason}); "
              f"failures before them are missing.{where}", flush=True)


def follow_wait(
    req_id: int,
    *,
    on_line: Callable[[str], None] | None = None,
    on_event: Callable[[dict], None] | None = None,
    on_poll: Callable[[], bool | str] | None = None,
    root: Path | None = None,
    sock_path: Path | None = None,
    cancel_on_signal: bool = True,
    poll_interval: float = 1.0,
    _reconnect_delays: Sequence[float] = (0.0, 0.05, 0.15, 0.3, 0.6, 1.0),
) -> WaitOutcome:
    """Stream progress for `req_id`: `on_poll` returning `"detach"` closes the stream without
    cancelling `req_id`, while any other truthy value cancels and awaits the cancelled verdict.
    Reconnects `wait -f` and reconciles persisted outcomes so stream drops never hide a verdict.
    """
    sock: socket.socket | None
    sock, resolved = _open_connection(root=root, sock_path=sock_path, auto_start=False, timeout=None)
    sock.setblocking(False)
    outcome = WaitOutcome(request_id=int(req_id), state="unknown", verdict={})
    signalled: list[int] = []
    cancel_sent = False
    seen_started: set[str] = set()
    seen_terminal: set[str] = set()
    reconnect_count = 0
    consecutive_drops = 0
    max_consecutive_drops = 5
    saw_fresh_message = False
    payload = (json.dumps({"command": "wait", "id": int(req_id), "follow": True}, separators=(",", ":")) + "\n").encode("utf-8")

    def send_cancel_once() -> None:
        nonlocal cancel_sent
        if cancel_sent:
            return
        cancel_sent = True
        try:
            cancel(req_id, sock_path=resolved, timeout=5.0)
        except SchedulerError:
            pass

    detached_by_poll = False

    def check_interrupts() -> bool:
        nonlocal detached_by_poll
        if signalled:
            outcome.signal_number = signalled[0]
            send_cancel_once()
        elif on_poll is not None and not cancel_sent and not detached_by_poll:
            poll_result = on_poll()
            if poll_result == "detach":
                detached_by_poll = True
                outcome.cancelled_by_poll = True
                outcome.state = "detached"
                return True
            if poll_result:
                outcome.cancelled_by_poll = True
                send_cancel_once()
        return False

    def send_wait_command(conn: socket.socket) -> None:
        view = memoryview(payload)
        while view:
            _, writable, _ = select.select([], [conn], [], 5.0)
            if not writable:
                raise SchedulerUnavailable("Timed out sending wait command to SDScheduler.")
            sent = conn.send(view)
            if sent <= 0:
                raise SchedulerUnavailable("SDScheduler closed the socket while sending wait command.")
            view = view[sent:]

    def dispatch_message(msg: dict, *, is_reconnect: bool) -> bool:
        nonlocal saw_fresh_message
        if "error" in msg and "event" not in msg:
            raise SchedulerError(str(msg["error"]))
        event = msg.get("event")
        job = str(msg.get("job", "")) if msg.get("job") is not None else ""
        is_replay = bool(msg.get("replay", False))
        is_extra = bool(msg.get("extra", False))
        if is_replay and not is_extra and job:
            if event == "job_started" and (job in seen_started or job in seen_terminal):
                return False
            if event in ("job_finished", "job_blocked") and job in seen_terminal:
                return False
        if (
            is_reconnect
            and not event
            and not msg.get("done")
            and "line" in msg
            and str(msg["line"]).startswith(f"Request {int(req_id)} is ")
        ):
            return False
        if not is_replay and (event or "line" in msg):
            saw_fresh_message = True
        if not is_extra and job:
            if event == "job_started":
                seen_started.add(job)
            elif event in ("job_finished", "job_blocked"):
                seen_terminal.add(job)
        if "line" in msg:
            line = str(msg["line"])
            outcome.lines.append(line)
            m_fail = _FAILED_EXIT_RE.match(line)
            if m_fail:
                outcome.failed_exits[m_fail.group(1)] = int(m_fail.group(2))
            else:
                m_fin = _FINISHED_RE.match(line)
                if m_fin:
                    outcome.job_durations[m_fin.group(1)] = float(m_fin.group(2))
                else:
                    m_start = _STARTING_RE.match(line)
                    if m_start:
                        outcome.job_runners[m_start.group(1)] = m_start.group(2)
                    else:
                        m_block = _BLOCKED_RE.match(line)
                        if m_block:
                            outcome.blocked_reasons[m_block.group(1)] = m_block.group(2)
            if on_line is not None:
                on_line(line)
        if event is not None and on_event is not None:
            on_event(msg)
        return bool(msg.get("done"))

    def synthesize_missed_from_status() -> None:
        try:
            st = status(req_id, sock_path=resolved, auto_start=False)
        except SchedulerError:
            return
        jobs = st.get("jobs")
        if not isinstance(jobs, list):
            return
        order = {"failed": 0, "passed": 1, "blocked": 2, "proven": 3}
        ordered = sorted(
            (entry for entry in jobs if isinstance(entry, dict)),
            key=lambda entry: order.get(str(entry.get("state", "")), 9),
        )
        for entry in ordered:
            eid = str(entry.get("id") or "")
            estate = str(entry.get("state") or "")
            if not eid or eid in seen_terminal:
                continue
            if estate in ("passed", "failed"):
                exit_code = int(entry.get("exit", 0 if estate == "passed" else 1))
                runner = str(entry.get("runner") or "local")
                syn_msg: dict[str, object] = {
                    "event": "job_finished",
                    "job": eid,
                    "state": estate,
                    "exit": exit_code,
                    "runner": runner,
                    "log": str(entry.get("log") or ""),
                    "local_log": str(entry.get("local_log") or ""),
                    "replay": True,
                    "line": (
                        f"Finished {eid} (exit {exit_code})"
                        if estate == "passed"
                        else f"Failed {eid} (exit {exit_code})"
                    ),
                }
                if entry.get("log_tail"):
                    syn_msg["log_tail"] = str(entry["log_tail"])
                for extra_key in (
                    "local_log_truncated",
                    "error",
                    "vm_artifacts",
                    "vm_artifact_files",
                    "failed_checks",
                    "ram_peak_bytes",
                    "cpu_avg",
                    "disk_peak_bytes",
                    "io",
                    "vm_runs",
                    "vm_runs_dropped",
                    "checks",
                ):
                    if extra_key in entry:
                        syn_msg[extra_key] = entry[extra_key]
                dispatch_message(syn_msg, is_reconnect=True)
            elif estate in ("blocked", "proven"):
                settled = estate == "proven"
                dispatch_message(
                    {
                        "event": "job_blocked",
                        "job": eid,
                        "reason": "already settled" if settled else "blocked",
                        "settled": settled,
                        "replay": True,
                        "line": f"Settled {eid}" if settled else f"Blocked {eid}: blocked",
                    },
                    is_reconnect=True,
                )

    wake_r, wake_w = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)

    def drain_wake() -> None:
        try:
            os.read(wake_r, 64)
        except OSError:
            pass

    def reconnect_wait(reason: str) -> socket.socket | None:
        nonlocal reconnect_count
        last_error: Exception | None = None
        for delay in _reconnect_delays:
            if check_interrupts():
                return None
            if delay > 0:
                deadline = time.monotonic() + delay
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        break
                    step = remaining if on_poll is None else min(remaining, poll_interval)
                    try:
                        readable, _, _ = select.select([wake_r], [], [], step)
                        if readable:
                            drain_wake()
                    except InterruptedError:
                        pass
                    if check_interrupts():
                        return None
            try:
                new_sock = _connect_raw(resolved, timeout=None)
                new_sock.setblocking(False)
                try:
                    send_wait_command(new_sock)
                except (OSError, SchedulerUnavailable):
                    new_sock.close()
                    raise
                reconnect_count += 1
                return new_sock
            except (OSError, SchedulerUnavailable) as error:
                last_error = error
        if last_error is not None:
            raise SchedulerUnavailable(f"{reason} (reconnect failed: {last_error})") from last_error
        raise SchedulerUnavailable(reason)

    previous_handlers: dict[int, object] = {}

    def _on_signal(signum: int, _frame) -> None:
        if not signalled:
            signalled.append(signum)
        try:
            os.write(wake_w, b"\0")
        except OSError:
            pass

    if cancel_on_signal:
        try:
            for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                previous_handlers[sig] = signal.signal(sig, _on_signal)
        except ValueError:
            previous_handlers.clear()

    try:
        send_wait_command(sock)

        buf = bytearray()
        while True:
            if check_interrupts():
                return outcome
            assert sock is not None
            try:
                readable, _, _ = select.select([sock, wake_r], [], [], poll_interval)
            except InterruptedError:
                continue

            if wake_r in readable:
                drain_wake()
                if check_interrupts():
                    return outcome
            if sock not in readable:
                continue

            eof = False
            conn_error: OSError | None = None
            drained = 0
            while drained < 2 * 1024 * 1024:
                try:
                    chunk = sock.recv(65536)
                except InterruptedError:
                    continue
                except OSError as error:
                    if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                        break
                    conn_error = error
                    break
                if not chunk:
                    eof = True
                    break
                buf.extend(chunk)
                drained += len(chunk)

            while True:
                nl = buf.find(b"\n")
                if nl < 0:
                    break
                raw_line = bytes(buf[:nl])
                del buf[:nl + 1]
                if not raw_line:
                    continue
                try:
                    msg = json.loads(raw_line.decode("utf-8", errors="replace"))
                except ValueError as error:
                    raise SchedulerError(f"SDScheduler sent malformed JSON on wait stream: {error}") from error
                if not isinstance(msg, dict):
                    continue
                if dispatch_message(msg, is_reconnect=reconnect_count > 0):
                    if reconnect_count > 0:
                        synthesize_missed_from_status()
                    outcome.verdict = msg
                    outcome.state = str(msg.get("state", "unknown"))
                    return outcome

            if eof or conn_error is not None:
                sock.close()
                sock = None
                buf.clear()
                if saw_fresh_message:
                    consecutive_drops = 1
                    saw_fresh_message = False
                else:
                    consecutive_drops += 1
                reason = (
                    f"Lost connection to SDScheduler while waiting: {conn_error}"
                    if conn_error is not None
                    else "SDScheduler closed the wait stream before sending a verdict."
                )
                if consecutive_drops > max_consecutive_drops:
                    raise SchedulerUnavailable(reason) from conn_error
                sock = reconnect_wait(reason)
                if sock is None:
                    return outcome
    finally:
        if sock is not None:
            sock.close()
        for sig, handler in previous_handlers.items():
            try:
                signal.signal(sig, handler)
            except (ValueError, OSError):
                pass
        os.close(wake_r)
        os.close(wake_w)


def _parse_last_passing_csv(path: Path) -> dict[str, object] | None:
    """Extract metrics from the last passing history CSV row, preferring clean rows and falling back
    to dirty rows only if none exist.
    """
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    lines = text.splitlines()
    if not lines:
        return None
    dirty_fallback: dict[str, object] | None = None
    for row in reversed(lines):
        if not row or row.startswith("timestamp") or row.endswith(",#interrupted"):
            continue
        parts = row.split(",")
        if len(parts) not in (7, 8):
            continue
        is_dirty = len(parts) == 8 and parts[7].strip() in ("dirty", "1")
        try:
            exit_status = int(parts[6]) if parts[6] else None
        except ValueError:
            continue
        if exit_status != 0:
            continue
        try:
            duration = float(parts[5]) if parts[5] else None
        except ValueError:
            duration = None
        if duration is None or duration < 0:
            continue
        record: dict[str, object] = {"seconds": duration}
        try:
            if parts[1]:
                cpu_avg = float(parts[1])
                record["cpu_avg"] = cpu_avg
                record["average_cpus"] = cpu_avg
                record["cpu_seconds"] = cpu_avg * duration
        except ValueError:
            pass
        try:
            if parts[2]:
                ram_peak = int(parts[2])
                record["ram_peak_bytes"] = ram_peak
                record["peak"] = ram_peak
        except ValueError:
            pass
        try:
            if parts[4]:
                record["written_bytes"] = int(parts[4])
        except ValueError:
            pass
        if not is_dirty:
            return record
        if dirty_fallback is None:
            dirty_fallback = record
    return dirty_fallback


def read_measurements(root: Path | None = None, env: Mapping[str, str] | None = None) -> dict[str, dict]:
    history_root = state_dir(root, env) / "history"
    if not history_root.is_dir():
        return {}
    measured: dict[str, dict] = {}
    # Prefer local runner history; fall back to remote server history for jobs not yet run locally.
    local_dir = history_root / "local"
    dirs: list[Path] = []
    if local_dir.is_dir():
        dirs.append(local_dir)
    try:
        for entry in sorted(history_root.iterdir()):
            if entry.is_dir() and entry != local_dir:
                dirs.append(entry)
    except OSError:
        pass
    for directory in dirs:
        try:
            entries = sorted(directory.glob("*.csv"))
        except OSError:
            continue
        for csv_path in entries:
            job_id = csv_path.stem
            if job_id in measured:
                continue
            record = _parse_last_passing_csv(csv_path)
            if record is not None:
                measured[job_id] = record
    return measured


def local_worker_capacity(root: Path | None = None, env: Mapping[str, str] | None = None) -> tuple[int, float]:
    cpus = max(1, os.cpu_count() or 1)
    target = 0.8
    try:
        st = status(
            root=root,
            sock_path=socket_path(root, env) if env is not None else None,
            auto_start=False,
        )
        for machine in st.get("machines", ()):
            if machine.get("runner") == "local":
                free = machine.get("free") or {}
                count = free.get("cpuCount")
                if isinstance(count, int) and count > 0:
                    cpus = count
                break
    except SchedulerError:
        pass
    return cpus, target


def read_log_tail(path: Path | str | None, *, max_lines: int = 200, max_bytes: int = 64 * 1024) -> list[str]:
    if not path:
        return []
    try:
        with open(path, "rb") as stream:
            size = stream.seek(0, os.SEEK_END)
            stream.seek(max(0, size - max_bytes))
            lines = stream.read().decode("utf-8", errors="replace").splitlines()
            if size > max_bytes and lines:
                lines = lines[1:]
            return lines[-max_lines:]
    except OSError:
        return []


#: Bounded per-poll window read when streaming progress lines from a running job's log.
STREAM_LOG_WINDOW_BYTES = 256 * 1024
#: Maximum length buffered for one partial progress line across reads.
STREAM_MAX_LINE_BYTES = 16 * 1024
#: Maximum recent emitted progress lines kept for deduplicating exit tails (covers 200-line tails).
STREAM_RECENT_LIMIT = 512
#: Remote runners poll every N follow_wait ticks so live streaming does not hammer SSH.
STREAM_REMOTE_POLL_STRIDE = 5


class _ProgressLogStreamer:
    """Incrementally reads a running job's log through `read_log_window` during
    `follow_wait` and prints only complete lines starting with `prefix`."""

    def __init__(
        self,
        req_id: int,
        job: str,
        prefix: str,
        *,
        emit: Callable[[str], None],
        root: Path | None = None,
        sock_path: Path | None = None,
        window_bytes: int = STREAM_LOG_WINDOW_BYTES,
    ) -> None:
        self.req_id = int(req_id)
        self.job = job
        self.prefix = prefix
        self._emit = emit
        self._root = root
        self._sock_path = sock_path
        self._window_bytes = max(1, int(window_bytes))
        self.offset = 0
        self.started = False
        self.finished = False
        self.runner = "local"
        self._poll_ticks = 0
        self._partial = ""
        self._dropping_line = False
        self.emitted_count = 0
        self.recent_emitted: deque[str] = deque(maxlen=STREAM_RECENT_LIMIT)

    def on_event(self, event: Mapping[str, object]) -> None:
        if event.get("extra"):
            return
        kind = event.get("event")
        job = event.get("job")
        if kind == "job_started":
            if isinstance(job, str) and job:
                self.job = job
            runner = event.get("runner")
            if isinstance(runner, str) and runner:
                self.runner = runner
            self.started = True
        elif kind == "job_finished":
            if isinstance(job, str) and job:
                if self.started and job != self.job:
                    return
                self.job = job
            self.finished = True

    def _accept_partial(self, fragment: str) -> None:
        if not fragment or self._dropping_line:
            return
        candidate = self._partial + fragment
        if len(candidate) < len(self.prefix):
            if self.prefix.startswith(candidate):
                self._partial = candidate
            else:
                self._partial = ""
                self._dropping_line = True
        elif candidate.startswith(self.prefix):
            self._partial = candidate[:STREAM_MAX_LINE_BYTES]
        else:
            self._partial = ""
            self._dropping_line = True

    def _emit_line(self, line: str) -> None:
        if len(line) > STREAM_MAX_LINE_BYTES:
            line = line[:STREAM_MAX_LINE_BYTES]
        self._emit(line)
        self.emitted_count += 1
        self.recent_emitted.append(line)

    def _finish_line(self, tail: str) -> None:
        if not self._dropping_line:
            self._accept_partial(tail)
            if not self._dropping_line and self._partial:
                line = self._partial.rstrip("\r")
                if line.startswith(self.prefix):
                    self._emit_line(line)
        self._partial = ""
        self._dropping_line = False

    def _consume(self, text: str) -> None:
        parts = text.split("\n")
        if len(parts) == 1:
            self._accept_partial(parts[0])
            return
        self._finish_line(parts[0])
        for middle in parts[1:-1]:
            line = middle.rstrip("\r")
            if line.startswith(self.prefix):
                self._emit_line(line)
        self._accept_partial(parts[-1])

    def _read_once(self) -> tuple[bool, bool]:
        reply = read_log_window(
            self.req_id,
            self.job,
            self.offset,
            max_bytes=self._window_bytes,
            root=self._root,
            sock_path=self._sock_path,
        )
        if reply is None:
            return False, False
        next_offset = int(reply["next_offset"])
        size = int(reply["size"])
        text = str(reply["text"])
        progressed = next_offset > self.offset
        if progressed:
            self.offset = next_offset
        if text:
            self._consume(text)
        return True, progressed and next_offset < size

    def poll(self) -> bool:
        if not self.started or self.finished:
            return False
        self._poll_ticks += 1
        if self.runner != "local" and (self._poll_ticks - 1) % STREAM_REMOTE_POLL_STRIDE != 0:
            return False
        self._read_once()
        return False

    def drain(self, *, max_windows: int = 16) -> None:
        """Read remaining trailing log windows after completion when `--print-log` is off."""
        for _ in range(max_windows):
            got_reply, has_more = self._read_once()
            if not got_reply or not has_more:
                break
        if not self._dropping_line and self._partial:
            line = self._partial.rstrip("\r")
            if line.startswith(self.prefix):
                self._emit_line(line)
        self._partial = ""
        self._dropping_line = False

    def filter_full_text(self, text: str) -> str:
        """Remove complete matching lines already emitted live, starting from byte 0."""
        if self.emitted_count <= 0 or not text:
            return text
        to_skip = self.emitted_count
        kept: list[str] = []
        for raw_line in text.splitlines(keepends=True):
            if (
                to_skip > 0
                and raw_line.endswith("\n")
                and raw_line.rstrip("\r\n").startswith(self.prefix)
            ):
                to_skip -= 1
                continue
            kept.append(raw_line)
        return "".join(kept)

    def filter_tail_lines(self, lines: Sequence[str]) -> list[str]:
        """Remove matching lines in a bounded tail that were already emitted live."""
        if self.emitted_count <= 0:
            return list(lines)
        remaining = Counter(self.recent_emitted)
        kept: list[str] = []
        for line in lines:
            normalized = line.rstrip("\r")[:STREAM_MAX_LINE_BYTES]
            if normalized.startswith(self.prefix) and remaining.get(normalized, 0) > 0:
                remaining[normalized] -= 1
                continue
            kept.append(line)
        return kept


def _print_job_log(
    req_status: dict,
    *,
    on_pass_full: bool = True,
    root: Path | None = None,
    streamed_progress: _ProgressLogStreamer | None = None,
) -> None:
    jobs = req_status.get("jobs") or []
    req_id = req_status.get("id")
    for entry in jobs:
        entry_streamed = (
            streamed_progress
            if streamed_progress is not None
            and (not entry.get("id") or str(entry.get("id")) == streamed_progress.job)
            else None
        )
        _print_job_log_tail(
            entry,
            req_id,
            on_pass_full=on_pass_full,
            root=root,
            streamed_progress=entry_streamed,
        )
        if entry.get("state") == "failed" and entry.get("id"):
            print_failed_job_evidence(
                root if root is not None else Path.cwd(),
                req_id if isinstance(req_id, int) else None,
                str(entry["id"]),
                entry,
            )


def _print_passed_job_log(
    entry: Mapping[str, object],
    req_id: int | None,
    *,
    root: Path | None,
    streamed_progress: _ProgressLogStreamer | None = None,
) -> None:
    import atomic_file

    job = str(entry.get("id") or "focused")
    chunks, complete, reason, readable_local = _job_log_windows(
        root,
        req_id,
        job,
        entry,
        tail_max_bytes=LOG_WINDOW_BYTES,
    )
    if readable_local is not None:
        try:
            size = readable_local.stat().st_size
            if size <= PASSED_LOG_INLINE_MAX_BYTES:
                if streamed_progress is not None and streamed_progress.emitted_count > 0:
                    to_skip = streamed_progress.emitted_count
                    with readable_local.open("r", encoding="utf-8", errors="replace") as stream:
                        for raw_line in stream:
                            if (
                                to_skip > 0
                                and raw_line.endswith("\n")
                                and raw_line.rstrip("\r\n").startswith(streamed_progress.prefix)
                            ):
                                to_skip -= 1
                                continue
                            sys.stdout.write(raw_line)
                        sys.stdout.flush()
                else:
                    with readable_local.open("r", encoding="utf-8", errors="replace") as stream:
                        while chunk := stream.read(65536):
                            sys.stdout.write(chunk)
                        sys.stdout.flush()
            else:
                tail = read_log_tail(readable_local, max_lines=200)
                if streamed_progress is not None and streamed_progress.emitted_count > 0:
                    tail = streamed_progress.filter_tail_lines(tail)
                for line in tail:
                    print(line, flush=True)
                print(
                    f"The complete log of {job} ({size} bytes) is at {readable_local}.",
                    flush=True,
                )
            return
        except OSError:
            pass

    leading = bytearray()
    exceeded = False
    searched = 0
    total: int | None = None
    try:
        for chunk, size in chunks:
            if size is not None:
                total = size
            searched += len(chunk)
            leading.extend(chunk)
            if len(leading) > PASSED_LOG_INLINE_MAX_BYTES:
                exceeded = True
                break
    except OSError as error:
        complete, reason = False, f"reading it stopped: {error}"

    if not exceeded:
        if leading:
            text = leading.decode("utf-8", errors="replace")
            if streamed_progress is not None and streamed_progress.emitted_count > 0:
                if complete:
                    text = streamed_progress.filter_full_text(text)
                else:
                    filtered = streamed_progress.filter_tail_lines(text.splitlines())
                    text = "\n".join(filtered) + ("\n" if filtered else "")
            if text:
                sys.stdout.write(text)
                if not text.endswith("\n"):
                    sys.stdout.write("\n")
                sys.stdout.flush()
            if not complete and read_log is _REAL_READ_LOG:
                print(
                    f"Only the last {searched} bytes of {job}'s log were recovered ({reason}); "
                    "earlier output is missing.",
                    flush=True,
                )
        return

    base_root = root if root is not None else Path.cwd()
    directory = base_root / FOCUSED_JOB_LOG_DIRECTORY
    safe = _safe_job_name(job)
    target = directory / (f"req-{req_id}-{safe}.log" if req_id is not None else f"{safe}.log")
    tail_buf = bytearray()
    _append_tail(tail_buf, bytes(leading), 64 * 1024)
    written = 0

    def stream_rest(out: IO[bytes] | None) -> None:
        nonlocal searched, total, complete, reason, written
        unwritten: OSError | None = None

        def write_part(part: bytes) -> None:
            nonlocal written, unwritten
            if out is not None and unwritten is None and written < FAILED_JOB_LOG_MAX_BYTES:
                try:
                    slice_bytes = part[:FAILED_JOB_LOG_MAX_BYTES - written]
                    out.write(slice_bytes)
                    written += len(slice_bytes)
                except OSError as error:
                    unwritten = error

        write_part(bytes(leading))
        try:
            for chunk, size in chunks:
                if size is not None:
                    total = size
                _append_tail(tail_buf, chunk, 64 * 1024)
                write_part(chunk)
                searched += len(chunk)
        except OSError as error:
            complete, reason = False, f"reading it stopped: {error}"
        if unwritten is not None:
            raise unwritten

    kept: Path | None = target
    try:
        directory.mkdir(parents=True, exist_ok=True)
        with atomic_file.replacing(target, "wb") as out:
            stream_rest(out)
    except OSError as error:
        kept = None
        reason = reason or f"it could not be kept: {error}"
        if written == 0:
            stream_rest(None)

    if complete:
        total = total if total is not None else searched
        if total > FAILED_JOB_LOG_MAX_BYTES and kept is not None:
            reason = f"only its first {FAILED_JOB_LOG_MAX_BYTES} bytes are kept"
    if kept is not None:
        _prune_failed_job_logs(directory, keep=kept)

    tail_lines = tail_buf.decode("utf-8", errors="replace").splitlines()
    if searched > 64 * 1024 and tail_lines:
        tail_lines = tail_lines[1:]
    tail_lines = tail_lines[-200:]
    if streamed_progress is not None and streamed_progress.emitted_count > 0:
        tail_lines = streamed_progress.filter_tail_lines(tail_lines)
    for line in tail_lines:
        print(line, flush=True)
    kept_info = KeptJobLog(kept, searched, complete, total, reason)
    if kept is not None:
        print(format_kept_log_line(job, kept, kept_info), flush=True)
    else:
        print(
            f"The complete log of {job} ({searched} bytes) could not be kept ({reason}); "
            "only its last lines are printed above.",
            flush=True,
        )


def _print_job_log_tail(
    entry: Mapping[str, object],
    req_id: object,
    *,
    on_pass_full: bool,
    root: Path | None,
    streamed_progress: _ProgressLogStreamer | None = None,
) -> None:
    is_passed = entry.get("state") == "passed"
    if on_pass_full and is_passed:
        _print_passed_job_log(
            entry,
            req_id if isinstance(req_id, int) else None,
            root=root,
            streamed_progress=streamed_progress,
        )
        return
    log_path = entry.get("local_log") or entry.get("log")
    runner = entry.get("runner", "local")
    path = Path(log_path) if (log_path and (runner == "local" or entry.get("local_log"))) else None
    readable_non_empty = path is not None and _readable_non_empty_file(path)
    if path is not None and readable_non_empty:
        try:
            tail = read_log_tail(path, max_lines=200)
            if streamed_progress is not None and streamed_progress.emitted_count > 0:
                tail = streamed_progress.filter_tail_lines(tail)
            for line in tail:
                print(line, flush=True)
            return
        except OSError:
            pass
    tail_text = ""
    if isinstance(req_id, int) and entry.get("id"):
        tail_text = (
            read_log(
                req_id,
                str(entry["id"]),
                max_bytes=262144,
                root=root,
            )
            or ""
        )
    if not tail_text:
        tail_text = str(entry.get("log_tail") or "")
    if tail_text:
        tail = tail_text.splitlines()[-200:]
        if streamed_progress is not None and streamed_progress.emitted_count > 0:
            tail = streamed_progress.filter_tail_lines(tail)
        for line in tail:
            print(line, flush=True)


def _cli_run(args: argparse.Namespace) -> int:
    command = list(args.command)
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        print("sdscheduler_client.py run requires a command after --", file=sys.stderr)
        return 2

    root = args.root.resolve()
    if args.commit is not None:
        if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", args.commit):
            print("--commit takes a full commit object name", file=sys.stderr)
            return 2
        if args.dirty:
            print("--commit runs that commit alone; it cannot be combined with --dirty", file=sys.stderr)
            return 2
    if inside_scheduler_job() or os.environ.get(PLACED_ENV) == "1":
        if args.commit is not None:
            # Running here would run this checkout, not the commit asked for.
            print("A run of a commit cannot start inside an SDScheduler job.", file=sys.stderr)
            return 2
        if args.diagnostic_inputs is not None:
            print("Diagnostic inputs cannot be staged from inside an SDScheduler job.", file=sys.stderr)
            return 2
        completed = subprocess.run(command, cwd=root, check=False)
        return completed.returncode
    if args.commit is not None and not supports_feature(RUN_COMMIT_FEATURE, root=root):
        print("The running SDScheduler cannot run a given commit, so this command was not submitted. "
              "Restart SeedDesk once the update that can has landed.", file=sys.stderr)
        return 2
    diagnostic_package: dict[str, object] | None = None
    if args.diagnostic_inputs is not None:
        try:
            diagnostic_package = _diagnostic_inputs.package_from_directory(args.diagnostic_inputs)
        except (OSError, ValueError, json.JSONDecodeError) as error:
            print(f"Cannot stage diagnostic inputs from {args.diagnostic_inputs}: {error}", file=sys.stderr)
            return 2
        if not supports_feature(DIAGNOSTIC_INPUTS_FEATURE, root=root):
            print(
                "The running SDScheduler does not support diagnostic input packages "
                f"({DIAGNOSTIC_INPUTS_FEATURE}), so this command was not submitted. "
                "Restart SeedDesk once the update that can has landed.",
                file=sys.stderr,
            )
            return 2

    extra_env: dict[str, str] = {PLACED_ENV: "1"}
    for pair in args.env:
        key, sep, value = pair.partition("=")
        if not sep or not key:
            print(f"Invalid --env entry (expected KEY=VALUE): {pair}", file=sys.stderr)
            return 2
        extra_env[key] = value
    for name in args.pass_env:
        if name in os.environ:
            extra_env[name] = os.environ[name]

    exec_cmd = args.shell_command if args.shell_command is not None else shlex.join(command)
    export_paths: list[str] = list(args.export)
    export_dir = args.export_dir
    export_results: list[str] = list(args.export_result)
    evidence = False
    if export_results:
        # An older service would drop a result with its workspace, or bound it as evidence.
        if not supports_feature(RESULT_EXPORTS_FEATURE, root=root):
            print("The running SDScheduler cannot bring back " + ", ".join(export_results) + " whole, so this "
                  "command was not submitted. Restart SeedDesk once the update that can has landed.",
                  file=sys.stderr)
            return 2
        export_dir = export_dir or root
    if args.export_evidence:
        if export_paths:
            print("--export-evidence brings back .artifacts as evidence; it cannot be combined with --export",
                  file=sys.stderr)
            return 2
        # Only a service with bounded evidence exports gets this request: an
        # older one would replace the checkout's whole `.artifacts`.
        if supports_feature(EVIDENCE_EXPORTS_FEATURE, root=root):
            export_paths, export_dir, evidence = [".artifacts"], export_dir or root, True
        else:
            print("What this command writes below .artifacts/ stays in its SDScheduler workspace: the running "
                  "SDScheduler cannot bring it back yet. Restart SeedDesk once the update that can has landed.",
                  flush=True)
    parsed_priority: list[int] | None = None
    if args.priority is not None:
        parsed_priority = parse_priority(args.priority)
        if parsed_priority is None:
            print(f"Invalid --priority tuple: {args.priority}", file=sys.stderr)
            return 2
    raw_stream_prefix = getattr(args, "stream_progress_prefix", None)
    stream_prefix: str | None = raw_stream_prefix if isinstance(raw_stream_prefix, str) else None
    if stream_prefix is not None and not stream_prefix:
        print("--stream-progress-prefix must not be empty", file=sys.stderr)
        return 2
    try:
        reply = run_adhoc(
            root,
            exec_cmd,
            kind=args.kind,
            label=args.label,
            history_key=args.history_key,
            dirty=not args.clean and args.commit is None,
            local_only=args.local_only,
            memory_mib=args.memory_mib,
            time_limit_seconds=args.time_limit_seconds,
            cache=args.cache,
            extra_env=extra_env,
            # A commit stands alone: this checkout's asset worktrees are not part of it.
            assets=asset_entries(root, include_base=False) if args.commit is None else [],
            queue=args.queue,
            priority=parsed_priority,
            commit=args.commit,
            export_paths=export_paths,
            export_dir=export_dir,
            export_evidence_only=evidence,
            export_exclude=DIAGNOSTIC_EVIDENCE_EXCLUDES if evidence else (),
            export_results=export_results,
            diagnostic_inputs=diagnostic_package,
            root=root,
        )
        req_id = int(reply["id"])
        streamer = (
            _ProgressLogStreamer(
                req_id,
                args.label,
                stream_prefix,
                emit=lambda line: print(line, flush=True),
                root=root,
            )
            if stream_prefix is not None
            else None
        )
        if streamer is not None:
            outcome = follow_wait(
                req_id,
                on_line=lambda line: print(line, flush=True),
                on_event=streamer.on_event,
                on_poll=streamer.poll,
                root=root,
            )
        else:
            outcome = follow_wait(
                req_id,
                on_line=lambda line: print(line, flush=True),
                root=root,
            )
    except SchedulerError as error:
        print(f"SDScheduler error: {error}", file=sys.stderr)
        return 2

    try:
        final_status = status(req_id, root=root, auto_start=False)
    except SchedulerError:
        final_status = {}

    if args.print_log:
        if streamer is not None:
            _print_job_log(final_status, on_pass_full=True, root=root, streamed_progress=streamer)
        else:
            _print_job_log(final_status, on_pass_full=True, root=root)
    elif outcome.state != "passed":
        if streamer is not None:
            _print_job_log(final_status, on_pass_full=False, root=root, streamed_progress=streamer)
        else:
            _print_job_log(final_status, on_pass_full=False, root=root)
    elif streamer is not None:
        streamer.drain()
    if outcome.state != "passed":
        fetch_failed_vm_artifacts(
            req_id, final_status, root / ".artifacts" / "vm-failures",
            bounded=evidence or supports_feature(EVIDENCE_EXPORTS_FEATURE, root=root), root=root,
        )

    if outcome.signal_number is not None:
        return 128 + outcome.signal_number
    if outcome.state == "passed":
        return 0
    if outcome.state == "cancelled":
        return 130
    if outcome.failed_exits:
        code = next(iter(outcome.failed_exits.values()))
        if code == 78:
            return 78
        if code > 0:
            return code
    return 1


#: The standing of `make build` and Restart SeedDesk's runtime build: ahead of
#: every chat, in the main queue.
BUILD_RUNTIME_QUEUE = MAIN_QUEUE
BUILD_RUNTIME_PRIORITY = (APP_TIER_MUTATOR, TIER_HIGH_PRIORITY)


def _cli_build_runtime(args: argparse.Namespace) -> int:
    """Build `build-runtime` for `scripts/canonical-runtime.sh` via `submit` (avoiding SDScheduler
    CLI flags tied to binary age) and export `target/release`. Exit status matches `SDScheduler wait
    -f`: 0 passed, 1 failed, 2 other, 4 unreachable.
    """
    root = args.root.resolve()
    try:
        reply = submit(
            root,
            jobs=["build-runtime"],
            dirty=args.dirty,
            ignore_proofs=True,
            # A build of uncommitted edits belongs to no commit and proves
            # nothing, nor does one continuing past a known security advisory
            # or with a crate only an unreadable audit set might vouch for.
            record_proofs=not args.dirty and not args.accept_known_advisories
            and not args.accept_unreadable_audits,
            accept_known_advisories=args.accept_known_advisories,
            accept_unreadable_audits=args.accept_unreadable_audits,
            queue=BUILD_RUNTIME_QUEUE,
            priority=list(BUILD_RUNTIME_PRIORITY),
            # A runtime build is nobody's gate attempt, chat request or kind.
            attempt_id="",
            request_kind="",
            chat_id="",
            # SDScheduler builds a request exporting build outputs on this
            # machine, never on a gate runner server: they are run and kept here.
            export_paths=["target/release"],
            export_dir=root,
            root=root,
        )
        req_id = int(reply["id"])
    except (SchedulerError, KeyError, TypeError, ValueError) as error:
        print(f"SDScheduler did not accept the build-runtime request: {error}", file=sys.stderr)
        return 4
    print(f"Request {req_id}: {reply.get('jobs', '?')} jobs, {reply.get('state', 'submitted')}", flush=True)
    try:
        outcome = follow_wait(
            req_id,
            on_line=lambda line: print(time.strftime("%H:%M:%S"), line, flush=True),
            root=root,
            cancel_on_signal=False,
        )
    except SchedulerError as error:
        print(f"SDScheduler stopped answering for request {req_id}: {error}", file=sys.stderr)
        return 4
    print(f"Request {req_id} {outcome.state}", flush=True)
    if outcome.state == "passed":
        return 0
    try:
        ended = status(req_id, root=root, auto_start=False)
        _print_job_log(ended, on_pass_full=False, root=root)
        _name_override(ended, accept_known_advisories=args.accept_known_advisories,
                       accept_unreadable_audits=args.accept_unreadable_audits)
    except SchedulerError:
        pass
    return 1 if outcome.state == "failed" else 2


def _name_override(request: Mapping[str, object], *, accept_known_advisories: bool = False,
                   accept_unreadable_audits: bool = False) -> None:
    """Print the override command when a security/audit check blocks a runtime build, since pool
    jobs omit command hints on refusal. Uses `SEEDDESK_INVOKED_AS` (default `make run-fast`) and
    skips flags already passed.
    """
    import dependency_security

    invoked_as = os.environ.get("SEEDDESK_INVOKED_AS") or "make run-fast"
    if invoked_as not in dependency_security.PERSON_COMMANDS:
        return
    remedies = []
    if not accept_known_advisories:
        remedies.append((dependency_security.GATE_ADVISORY_REFUSAL,
                         dependency_security.override_command(invoked_as)))
    if not accept_unreadable_audits:
        remedies.append((dependency_security.GATE_UNREADABLE_AUDIT_REFUSAL,
                         dependency_security.unreadable_audit_command(invoked_as)))
    named: set[str] = set()
    for entry in request.get("jobs") or []:
        log = entry.get("local_log") or entry.get("log")
        if entry.get("state") != "failed" or not log:
            continue
        try:
            lines = read_log_tail(Path(str(log)), max_lines=200)
        except OSError:
            continue
        for marker, command in remedies:
            if command not in named and any(marker in line for line in lines):
                print(f"To build anyway at your own risk, run {command}.", file=sys.stderr, flush=True)
                named.add(command)


def build_parser() -> argparse.ArgumentParser:
    """The command line `main` reads; tests check callers' arguments against it."""
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)

    run_p = sub.add_parser("run", help="run an ad-hoc command through SDScheduler")
    run_p.add_argument("--root", type=Path, default=Path.cwd())
    run_p.add_argument("--kind", default="check", choices=("build", "check", "tests", "vm", "format"))
    run_p.add_argument("--label", default="adhoc")
    run_p.add_argument("--history-key", default=None,
                       help="opt this repeatable ad-hoc workload into SDScheduler history under adhoc:<key>")
    run_p.add_argument("--clean", action="store_true", help="run against committed HEAD only")
    run_p.add_argument("--dirty", action="store_true", help="include uncommitted edits (default)")
    run_p.add_argument("--commit", default=None,
                       help="run this full commit of the root's repository, with its Git data, instead of the "
                            "checkout")
    run_p.add_argument("--local-only", action="store_true")
    run_p.add_argument("--queue", default=None)
    run_p.add_argument("--priority", default=None)
    run_p.add_argument("--memory-mib", type=int, default=None)
    run_p.add_argument("--time-limit-seconds", type=int, default=None,
                       help="stop the run after this many seconds instead of the pool's usual limit")
    run_p.add_argument("--cache", default=None)
    run_p.add_argument("--env", action="append", default=[])
    run_p.add_argument("--pass-env", action="append", default=[])
    run_p.add_argument("--export", action="append", default=[])
    run_p.add_argument("--export-dir", type=Path, default=None)
    run_p.add_argument("--export-evidence", action="store_true",
                       help="bring what the command writes below .artifacts/ back into --root however it ends "
                            "(bounded, evidence only, never build outputs)")
    run_p.add_argument("--export-result", action="append", default=[],
                       help="bring this folder below .artifacts/ back whole into --root (or --export-dir) however "
                            "the command ends, replacing it there and leaving it out of --export-evidence; the "
                            "command then runs on this machine")
    run_p.add_argument("--diagnostic-inputs", type=Path, default=None,
                       help="directory containing manifest.json and read-only diagnostic input files to stage into "
                            "the job sandbox")
    run_p.add_argument("--print-log", action="store_true", help="print the job log after completion")
    run_p.add_argument(
        "--stream-progress-prefix",
        default=None,
        help="while waiting, incrementally read the running job's log and print lines starting with this prefix",
    )
    run_p.add_argument("--shell-command", default=None, help="raw shell command string to execute")
    run_p.add_argument("command", nargs=argparse.REMAINDER)

    status_p = sub.add_parser("status", help="print SDScheduler status JSON")
    status_p.add_argument("--root", type=Path, default=Path.cwd())
    status_p.add_argument("--id", type=int, default=None)

    build_p = sub.add_parser("build-runtime", help="build and export the runtime for scripts/canonical-runtime.sh")
    build_p.add_argument("--root", type=Path, default=Path.cwd())
    build_p.add_argument("--dirty", action="store_true", help="include uncommitted edits and record no proof")
    build_p.add_argument("--accept-known-advisories", action="store_true",
                         help="a person's build continuing past a known security advisory; records no proof")
    build_p.add_argument("--accept-unreadable-audits", action="store_true",
                         help="a person's build accepting a crate only an unreadable audit set might vouch for; "
                              "records no proof")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.subcommand == "run":
        return _cli_run(args)
    if args.subcommand == "build-runtime":
        return _cli_build_runtime(args)
    if args.subcommand == "status":
        try:
            reply = status(args.id, root=args.root.resolve(), auto_start=False)
        except SchedulerError as error:
            print(json.dumps({"error": str(error)}))
            return 1
        print(json.dumps(reply, indent=2))
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
