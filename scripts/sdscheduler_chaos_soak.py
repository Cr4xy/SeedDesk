#!/usr/bin/env python3
"""
Manual opt-in real-OS chaos soak for SDScheduler (invoked via scripts/sdscheduler-stress.sh --chaos;
never run in automated gates).
Launches isolated daemons outside /tmp (avoiding SeedDesk's session-private /tmp bind mount) to
stress DAG/lock jobs, IPC fuzzing/followers, SIGHUP reloads, SIGKILL orphan recovery, and FD/RSS
growth.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import atomic_file  # noqa: E402
import sdscheduler_client as sds  # noqa: E402


def ipc_call(sock_path: Path, payload: dict, timeout: float = 20.0) -> dict:
    raw = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(timeout)
        s.connect(os.fspath(sock_path))
        s.sendall(raw)
        data = b""
        while b"\n" not in data:
            chunk = s.recv(65536)
            if not chunk:
                break
            data += chunk
    if not data:
        raise RuntimeError(f"Empty IPC reply from {sock_path} for {payload.get('command')}")
    return json.loads(data.decode("utf-8", errors="replace").splitlines()[0])


def proc_stats(pid: int) -> tuple[int, int]:
    """Return (open_fd_count, rss_kib) for a live process."""
    try:
        fds = len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        fds = -1
    rss_kib = -1
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("VmRSS:"):
                rss_kib = int(line.split()[1])
                break
    except (OSError, ValueError, IndexError):
        pass
    return fds, rss_kib


def init_chaos_repo(repo: Path) -> tuple[str, str]:
    repo.mkdir(parents=True, exist_ok=True)
    subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.email", "chaos@example.com"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.name", "Chaos"], check=True)
    # Keep per-request export folders inside the worktree without making concurrent clean submits dirty.
    atomic_file.write_text(repo / ".git" / "info" / "exclude", ".artifacts/\ntarget/\n", encoding="utf-8")

    # Builds a synthetic SeedDesk-shaped repo with a 2-level build DAG, shared Cargo --target-dir
    # workspaceLock jobs (simulating clippy-* lock contention), a slow straggler, an exit-1 failure,
    # and an exit-78 host error.
    defs = {
        "groups": {},
        "hub_files": [],
        "app_job_slots": {},
        "jobs": [
            {
                "id": "build-a",
                "kind": "build",
                "skip_hashing": True,
                "command": "mkdir -p target/chaos && printf 'built-a\\n' > target/chaos/a.out.new && mv -- target/chaos/a.out.new target/chaos/a.out",
                "description": "Leaf build A",
            },
            {
                "id": "build-b",
                "kind": "build",
                "skip_hashing": True,
                "command": "mkdir -p target/chaos && printf 'built-b\\n' > target/chaos/b.out.new && mv -- target/chaos/b.out.new target/chaos/b.out",
                "description": "Leaf build B",
            },
            {
                "id": "build-bundle",
                "kind": "build",
                "skip_hashing": True,
                "depends_on": ["build-a", "build-b"],
                "command": "test -f target/chaos/a.out && test -f target/chaos/b.out && printf 'bundled\\n' > target/chaos/bundle.out.new && mv -- target/chaos/bundle.out.new target/chaos/bundle.out",
                "description": "Aggregate bundle build",
            },
            {
                "id": "tests-fast-pass",
                "kind": "tests",
                "depends_on": ["build-bundle"],
                "command": (
                    "test -f target/chaos/bundle.out && mkdir -p \"$SEEDDESK_GATE_PROGRESS_DIRECTORY\" && "
                    "printf '{\"event\":\"start\",\"key\":\"chaos::fast\",\"check\":\"chaos::fast\"}\\n{\"event\":\"finish\",\"key\":\"chaos::fast\",\"outcome\":\"passed\"}\\n' "
                    ">> \"$SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl\" && echo chaos-fast-ok"  # atomic-write: exempt append-only progress event log
                ),
                "description": "Fast test consuming bundle",
            },
            {
                "id": "tests-straggler",
                "kind": "tests",
                "depends_on": ["build-a"],
                "command": (
                    "test -f target/chaos/a.out && mkdir -p \"$SEEDDESK_GATE_PROGRESS_DIRECTORY\" && "
                    "printf '{\"event\":\"start\",\"kind\":\"test\",\"key\":\"chaos::slow\",\"check\":\"chaos::slow\"}\\n' >> \"$SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl\" && "  # atomic-write: exempt append-only progress event log
                    "sleep 1.5 && "  # sleep: exempt manual opt-in real-time chaos soak simulates slow straggler
                    "printf '{\"event\":\"finish\",\"key\":\"chaos::slow\",\"outcome\":\"passed\"}\\n' >> \"$SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl\" && "  # atomic-write: exempt append-only progress event log
                    "echo chaos-slow-ok"
                ),
                "description": "Slow straggler test",
            },
            {
                "id": "tests-always-fail",
                "kind": "tests",
                "command": "echo 'CHAOS_SENTINEL_FAILURE_LINE' >&2 && exit 1",
                "description": "Deterministic failing test for log-delivery checks",
            },
            {
                "id": "check-host-78",
                "kind": "check",
                "command": "echo 'SeedDesk host unusable: simulated kvm check' >&2 && exit 78",
                "description": "Exit 78 host-unusable check",
            },
            {
                "id": "check-lock-1",
                "kind": "check",
                "command": "true && ./scripts/cargo.sh --target-dir \"$PWD/target/seeddesk-checked-tests/root-clippy\" clippy --release -p fake-1",
                "description": "Shared target-dir lock check 1",
            },
            {
                "id": "check-lock-2",
                "kind": "check",
                "command": "true && ./scripts/cargo.sh --target-dir \"$PWD/target/seeddesk-checked-tests/root-clippy\" clippy --release -p fake-2",
                "description": "Shared target-dir lock check 2",
            },
            {
                "id": "check-quick",
                "kind": "check",
                "command": "echo quick-ok",
                "description": "Quick independent check",
            },
            {
                "id": "tests-zero-checks",
                "kind": "tests",
                "command": "echo no-events-emitted",
                "description": "Zero-test guard check (exits 0 with no events.jsonl)",
            },
            {
                "id": "build-export",
                "kind": "build",
                "skip_hashing": True,
                "command": (
                    "mkdir -p target/export-demo && "
                    "printf 'exported-ok\\n' > target/export-demo/artifact.txt.new && "
                    "mv -- target/export-demo/artifact.txt.new target/export-demo/artifact.txt"
                ),
                "description": "Build producing an exported artifact",
            },
            {
                "id": "check-dirty-verify",
                "kind": "check",
                "command": (
                    "test -f dirty_dir/changed.txt && grep -q DIRTY_PAYLOAD dirty_dir/changed.txt && "
                    "test ! -e deleted_me.txt && test -d morph_path && test -f morph_path/inside.txt && "
                    "test -f big_list/subdir_padding_0123456789abcdef/file_0000.txt && "
                    "test -f big_list/subdir_padding_0123456789abcdef/file_1499.txt && echo dirty-ok"
                ),
                "description": "Verifies dirty overlay edits, deletes, file->dir morph, and >70 KiB untracked paths",
            },
            {
                "id": "tests-trap-term",
                "kind": "tests",
                "command": (
                    "trap '' TERM; "
                    "mkdir -p \"$SEEDDESK_GATE_PROGRESS_DIRECTORY\" && "
                    "printf '{\"event\":\"start\",\"kind\":\"test\",\"key\":\"chaos::trap\",\"check\":\"chaos::trap\"}\\n' "
                    ">> \"$SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl\" && "  # atomic-write: exempt append-only progress event log
                    "sleep 60"  # sleep: exempt manual opt-in real-OS chaos soak tests TimeoutStopSec SIGKILL escalation on SIGTERM-ignoring jobs
                ),
                "description": "SIGTERM-ignoring test job cancelled mid-flight to verify bounded TimeoutStopSec escalation",
            },
        ],
    }
    scripts_dir = repo / "scripts"
    scripts_dir.mkdir(parents=True, exist_ok=True)
    # Stub scripts/cargo.sh that asserts mutual exclusion on target/seeddesk-checked-tests/root-clippy.
    cargo_stub = scripts_dir / "cargo.sh"
    atomic_file.write_text(
        cargo_stub,
        "#!/bin/sh\n"
        "set -eu\n"
        "LOCK_DIR=\"$PWD/target/seeddesk-checked-tests/root-clippy\"\n"
        "mkdir -p \"$LOCK_DIR\"\n"
        "MARKER=\"$LOCK_DIR/.chaos-active\"\n"
        "if ! mkdir \"$MARKER\" 2>/dev/null; then\n"
        "  echo 'WORKSPACE_LOCK_COLLISION_DETECTED' >&2\n"
        "  exit 42\n"
        "fi\n"
        "trap 'rmdir \"$MARKER\" 2>/dev/null || true' EXIT\n"
        # sleep: exempt manual opt-in real-time chaos soak holds Cargo lock briefly to catch concurrent overlap
        "sleep 0.4\n"
        "echo 'cargo-stub-ok'\n",
        encoding="utf-8",
    )
    cargo_stub.chmod(0o755)
    atomic_file.write_text(repo / "TestJobDefinitions.json", json.dumps(defs, indent=2) + "\n", encoding="utf-8")
    tjm = {
        "TestJobDefinitions.json": {"jobs": ["check-quick"]},
        "src.txt": {
            "jobs": [
                "build-a", "build-b", "build-bundle", "tests-fast-pass", "tests-straggler",
                "check-lock-1", "check-lock-2", "check-quick", "build-export", "check-dirty-verify",
                "tests-trap-term",
            ]
        },
        "deleted_me.txt": {"jobs": ["check-dirty-verify"]},
        "morph_path": {"jobs": ["check-dirty-verify"]},
        "scripts": {"jobs": ["check-lock-1", "check-lock-2"]},
    }
    atomic_file.write_text(repo / "tjm.json", json.dumps(tjm, indent=2) + "\n", encoding="utf-8")
    atomic_file.write_text(scripts_dir / "tjm.json", json.dumps({"cargo.sh": {"jobs": ["check-lock-1"]}}, indent=2) + "\n", encoding="utf-8")
    atomic_file.write_text(repo / "src.txt", "v1\n", encoding="utf-8")
    atomic_file.write_text(repo / "deleted_me.txt", "delete-me\n", encoding="utf-8")
    atomic_file.write_text(repo / "morph_path", "originally-a-file\n", encoding="utf-8")
    (repo / "tests" / "vm").mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(repo / "tests" / "vm" / ".gitkeep", "", encoding="utf-8")
    (repo / "apps").mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(repo / "apps" / ".gitkeep", "", encoding="utf-8")
    subprocess.run(["git", "-C", str(repo), "add", "-A"], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "v1"], check=True)
    base = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
    atomic_file.write_text(repo / "src.txt", "v2\n", encoding="utf-8")
    subprocess.run(["git", "-C", str(repo), "add", "src.txt"], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "v2"], check=True)
    head = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
    return base, head


def init_dirty_clone(src_repo: Path, dirty_repo: Path) -> None:
    """Create a disposable dirty clone with edits, deletes, file->dir morph, and >75 KiB of untracked paths."""
    subprocess.run(["git", "clone", "-q", str(src_repo), str(dirty_repo)], check=True)
    (dirty_repo / "dirty_dir").mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(dirty_repo / "dirty_dir" / "changed.txt", "DIRTY_PAYLOAD\n", encoding="utf-8")
    (dirty_repo / "deleted_me.txt").unlink()
    (dirty_repo / "morph_path").unlink()
    (dirty_repo / "morph_path").mkdir()
    atomic_file.write_text(dirty_repo / "morph_path" / "inside.txt", "morphed-into-dir\n", encoding="utf-8")
    pad_dir = dirty_repo / "big_list" / "subdir_padding_0123456789abcdef"
    pad_dir.mkdir(parents=True, exist_ok=True)
    for i in range(1500):
        (pad_dir / f"file_{i:04d}.txt").write_text("x\n", encoding="utf-8")  # atomic-write: exempt disposable chaos fixture


def fuzz_raw_ipc(sock_path: Path) -> None:
    payloads = [
        b"",
        b"\n",
        b"{not-valid-json\n",
        b'{"command":"status","id":"\xff\xfe"}\n',
        b'{"command":"prioritize","updates":"oops"}\n',
        b'{"command":"stop-jobs","id":999999,"jobs":[123,null]}\n',
        b'{"command":"status"',
    ]
    for raw in payloads:
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(60.0)
                s.connect(os.fspath(sock_path))
                if raw:
                    s.sendall(raw)
                s.shutdown(socket.SHUT_WR)
                try:
                    _ = s.recv(4096)
                except OSError:
                    pass
        except OSError:
            pass
    st = ipc_call(sock_path, {"command": "status"}, timeout=60.0)
    if st.get("error"):
        raise RuntimeError(f"Daemon failed status right after raw IPC fuzz: {st}")


def spawn_follower(
    sock_path: Path,
    req_id: int,
    drop_early: bool,
    errors: list[str],
    errors_lock: threading.Lock,
) -> threading.Thread:
    """Attach a real `wait -f` stream follower; either read to terminal `done:true` or drop mid-stream."""

    def _run() -> None:
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(60.0)
                s.connect(os.fspath(sock_path))
                req = {"command": "wait", "id": req_id, "follow": True}
                s.sendall((json.dumps(req, separators=(",", ":")) + "\n").encode("utf-8"))
                buf = b""
                lines_seen = 0
                got_done = False
                while True:
                    chunk = s.recv(65536)
                    if not chunk:
                        break
                    buf += chunk
                    while b"\n" in buf:
                        raw_line, buf = buf.split(b"\n", 1)
                        if not raw_line:
                            continue
                        obj = json.loads(raw_line.decode("utf-8"))
                        lines_seen += 1
                        if obj.get("done"):
                            got_done = True
                            break
                        if drop_early and lines_seen >= 2:
                            return
                    if got_done:
                        break
                if not drop_early and not got_done:
                    with errors_lock:
                        errors.append(f"wait -f for req {req_id} reached EOF without done:true (lines={lines_seen})")
        except Exception as exc:
            if not drop_early:
                with errors_lock:
                    errors.append(f"wait -f for req {req_id} failed: {exc}")

    t = threading.Thread(target=_run, daemon=True)
    t.start()
    return t


def write_config(path: Path, state_dir: Path, ws_dir: Path, max_active: int) -> None:
    cfg = {
        "schema": 1,
        "state_dir": str(state_dir),
        "max_active_requests": max_active,
        "run_time_limit_seconds": 120,
        "local": {
            "disks": [str(ws_dir)],
            "cpu_target_percent": 80,
        },
        "servers": [],
    }
    atomic_file.write_text(path, json.dumps(cfg, indent=2) + "\n", encoding="utf-8")


def wait_daemon_ready(sock: Path, timeout: float = 20.0) -> dict:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            st = ipc_call(sock, {"command": "status"}, timeout=2.0)
            if not st.get("error"):
                return st
        except Exception:
            pass
        time.sleep(0.15)  # sleep: exempt manual opt-in chaos soak polling daemon socket readiness
    raise RuntimeError(f"SDScheduler daemon failed to become ready at {sock}")


def verify_bwrap_sandboxed_read_log(sock: Path, req_id: int, job_id: str, hide_dir: Path, expected_needle: str) -> None:
    """Run a real bwrap child whose mount namespace hides `hide_dir` behind an empty tmpfs and
    proves the client still retrieves failure diagnostics via status + read-log over Unix IPC."""
    if not Path("/usr/bin/bwrap").exists():
        return
    script = (
        "import json, os, socket, sys\n"
        "sock, req_id, job_id, hide_dir, needle = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5]\n"
        "assert not any(os.scandir(hide_dir)), f'expected {hide_dir} to be hidden by tmpfs'\n"
        "def rpc(obj):\n"
        "    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:\n"
        "        s.settimeout(10.0)\n"
        "        s.connect(sock)\n"
        "        s.sendall((json.dumps(obj) + '\\n').encode())\n"
        "        buf = b''\n"
        "        while b'\\n' not in buf:\n"
        "            c = s.recv(65536)\n"
        "            if not c: break\n"
        "            buf += c\n"
        "    return json.loads(buf.decode().splitlines()[0])\n"
        "st = rpc({'command': 'status', 'id': req_id})\n"
        "entry = next(j for j in st['jobs'] if j['id'] == job_id)\n"
        "assert entry['state'] == 'failed', (entry, st.get('reason'))\n"
        "assert not os.path.exists(entry.get('log', '')), 'host log should be invisible in bwrap!'\n"
        "assert needle in entry.get('log_tail', ''), f'missing needle in log_tail: {entry}'\n"
        "rl = rpc({'command': 'read-log', 'id': req_id, 'job': job_id})\n"
        "assert not rl.get('error') and needle in rl.get('text', ''), f'read-log failed: {rl}'\n"
    )
    res = subprocess.run(
        [
            "/usr/bin/bwrap",
            "--ro-bind", "/", "/",
            "--dev", "/dev",
            "--proc", "/proc",
            "--tmpfs", str(hide_dir),
            "--bind", str(sock.parent), str(sock.parent),
            sys.executable, "-I", "-B", "-c", script,
            str(sock), str(req_id), job_id, str(hide_dir), expected_needle,
        ],
        capture_output=True,
        text=True,
        timeout=20,
    )
    if res.returncode != 0:
        raise RuntimeError(f"Real bwrap sandboxed read-log check failed (rc={res.returncode}): {res.stderr or res.stdout}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Manual real-OS chaos soak for SDScheduler.")
    parser.add_argument("--binary", required=True, help="Path to SDScheduler binary")
    parser.add_argument("--duration", type=int, default=60, help="Soak duration in seconds (e.g. 3600 for 1h)")
    parser.add_argument("--seed", type=int, default=1337, help="PRNG seed for reproducible chaos")
    parser.add_argument("--work-base", required=True, help="Temp parent dir OUTSIDE /tmp")
    args = parser.parse_args()

    binary = Path(args.binary).resolve()
    work_base = Path(args.work_base).resolve()
    work_base.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)

    tmp = Path(tempfile.mkdtemp(prefix="sds-chaos-", dir=str(work_base)))
    repo = tmp / "repo"
    dirty_repo = tmp / "dirty-repo"
    export_base = repo / ".artifacts" / "chaos-exports"
    shared_ws = tmp / "shared-workspaces"
    state_a = tmp / "state-a"
    state_b = tmp / "state-b"
    cfg_a = tmp / "config-a.json"
    cfg_b = tmp / "config-b.json"
    uid = os.getuid()
    tag = tmp.name[-8:]
    sock_a = Path(f"/run/user/{uid}/sds-chaos-a-{tag}.sock")
    sock_b = Path(f"/run/user/{uid}/sds-chaos-b-{tag}.sock")
    log_a = tmp / "daemon-a.log"
    log_b = tmp / "daemon-b.log"

    proc_a: subprocess.Popen | None = None
    proc_b: subprocess.Popen | None = None

    print(f"=== SDScheduler Real-OS Chaos Soak (duration={args.duration}s, seed={args.seed}) ===", flush=True)
    print(f"Sandbox dir: {tmp}", flush=True)

    try:
        base, _head = init_chaos_repo(repo)
        init_dirty_clone(repo, dirty_repo)
        export_base.mkdir(parents=True, exist_ok=True)
        shared_ws.mkdir(parents=True, exist_ok=True)
        state_a.mkdir(parents=True, exist_ok=True)
        state_b.mkdir(parents=True, exist_ok=True)
        write_config(cfg_a, state_a, shared_ws, max_active=2)
        write_config(cfg_b, state_b, shared_ws, max_active=2)

        # SDScheduler plans only repositories it trusts: this soak names its own repository and its second clone.
        daemon_env = {**os.environ, "SDSCHEDULER_TRUSTED_GIT_DIRS_FOR_TESTS": f"{repo / '.git'}:{dirty_repo / '.git'}"}
        log_a_handle = log_a.open("w", encoding="utf-8")  # atomic-write: exempt live append-only daemon log
        proc_a = subprocess.Popen(
            [str(binary), "--service", "--config", str(cfg_a), "--socket", str(sock_a)],
            stdout=log_a_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            env=daemon_env,
        )
        wait_daemon_ready(sock_a)
        init_fds, init_rss = proc_stats(proc_a.pid)
        print(f"Daemon A ready (pid={proc_a.pid}, fds={init_fds}, rss={init_rss} KiB)", flush=True)

        t0 = time.monotonic()
        deadline = t0 + args.duration
        in_flight: dict[int, dict] = {}
        follower_threads: list[threading.Thread] = []
        follower_errors: list[str] = []
        follower_lock = threading.Lock()
        stats = {
            "submitted": 0, "passed": 0, "failed": 0, "cancelled": 0,
            "bwrap_checks": 0, "reloads": 0, "instance_b_crashes": 0,
            "stop_jobs": 0, "prioritizes": 0, "dirty_ok": 0, "export_ok": 0,
            "zero_guard_ok": 0, "dollar_ok": 0, "ipc_fuzz_bursts": 0,
            "followers_full": 0, "followers_dropped": 0, "orphans_swept": 0,
            "term_trap_cancels": 0,
        }
        next_report = t0 + 10.0
        next_reload = t0 + 12.0
        next_crash_b = t0 + 18.0
        next_ipc_fuzz = t0 + 8.0
        next_term_trap = t0 + 6.0
        max_active_toggle = 2

        while time.monotonic() < deadline:
            if proc_a.poll() is not None:
                tail = log_a.read_text(encoding="utf-8", errors="replace")[-4000:]
                raise RuntimeError(f"Daemon A exited unexpectedly (rc={proc_a.returncode})!\n{tail}")
            with follower_lock:
                if follower_errors:
                    raise RuntimeError(f"Follower stream violation: {follower_errors[0]}")
            follower_threads = [t for t in follower_threads if t.is_alive()]

            while len(in_flight) < 4:
                kind = rng.choice([
                    "dag_and_lock", "job_specs", "fail_log", "host_78",
                    "adhoc_dollar", "dirty_overlay", "zero_test_fail", "export_paths",
                ])
                extra_meta: dict = {}
                if kind == "dag_and_lock":
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["tests-fast-pass", "tests-straggler", "check-lock-1", "check-lock-2", "check-quick"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, rng.choice(
                            [sds.TIER_NORMAL, sds.TIER_FLAKE_HUNT, sds.TIER_HIGH_PRIORITY, sds.TIER_APP_REBUILD])],
                        "queue": rng.choice(["main", "chat-1", "flake-hunt"]),
                    }
                    expect = "passed"
                elif kind == "job_specs":
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "job_specs": [
                            {"job": "tests-fast-pass", "occurrence": "tests-fast-pass#r1", "pass": 1},
                            {
                                "job": "tests-fast-pass", "occurrence": "tests-fast-pass#r2",
                                "pass": 2, "after_occurrences": ["tests-fast-pass#r1"],
                            },
                            {"job": "check-quick", "occurrence": "check-quick#r1", "pass": 1},
                        ],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                        "queue": "flake-gate",
                    }
                    expect = "passed"
                elif kind == "fail_log":
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["tests-always-fail", "check-quick"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                        "queue": "main",
                    }
                    expect = "failed"
                elif kind == "host_78":
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["check-host-78"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_FLAKE_HUNT],
                        "queue": "flake-hunt",
                    }
                    expect = "failed_78"
                elif kind == "dirty_overlay":
                    msg = {
                        "command": "submit",
                        "worktree": str(dirty_repo),
                        "base": base,
                        "jobs": ["check-dirty-verify"],
                        "dirty": True,
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                        "queue": "dirty",
                    }
                    expect = "passed"
                elif kind == "zero_test_fail":
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["tests-zero-checks"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                        "queue": "main",
                    }
                    expect = "failed_zero"
                elif kind == "export_paths":
                    export_dir = export_base / f"exp-{stats['submitted']}"
                    export_dir.mkdir(parents=True, exist_ok=True)
                    extra_meta["export_dir"] = export_dir
                    msg = {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["build-export"],
                        "export_paths": ["target/export-demo/artifact.txt"],
                        "export_dir": str(export_dir),
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                        "queue": "export",
                    }
                    expect = "passed"
                else:
                    msg = {
                        "command": "run",
                        "workdir": str(repo),
                        "exec": (
                            "LIT='a$b$$c'; test \"$LIT\" = 'a$b$$c' && "
                            "printf '%s\\n' '${HOME}' | grep -Fx '${HOME}' && echo adhoc-dollar-ok"
                        ),
                        "kind": "check",
                        "label": f"chaos-{stats['submitted']}",
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_NORMAL],
                    }
                    expect = "passed"

                rep = ipc_call(sock_a, msg)
                if rep.get("error"):
                    raise RuntimeError(f"Submit failed unexpectedly for {kind}: {rep}")
                rid = int(rep["id"])
                in_flight[rid] = {
                    "kind": kind,
                    "expect": expect,
                    "submitted_at": time.monotonic(),
                    "mutated": False,
                    **extra_meta,
                }
                stats["submitted"] += 1
                if rng.random() < 0.50:
                    drop_early = rng.random() < 0.40
                    follower_threads.append(
                        spawn_follower(sock_a, rid, drop_early, follower_errors, follower_lock)
                    )
                    if drop_early:
                        stats["followers_dropped"] += 1
                    else:
                        stats["followers_full"] += 1

            if in_flight and rng.random() < 0.35:
                rid = rng.choice(list(in_flight))
                action = rng.choice(["prioritize", "stop_jobs", "cancel"])
                if action == "prioritize":
                    rep = ipc_call(sock_a, {"command": "prioritize", "top": rid})
                    if rep.get("error"):
                        raise RuntimeError(f"prioritize top failed for req {rid}: {rep}")
                    stats["prioritizes"] += 1
                elif action == "stop_jobs" and in_flight[rid]["kind"] == "dag_and_lock":
                    rep = ipc_call(
                        sock_a,
                        {"command": "stop-jobs", "id": rid, "stop_admission": True, "kill_running": False},
                    )
                    if rep.get("error") and "not active" not in str(rep.get("error")):
                        raise RuntimeError(f"stop-jobs failed for req {rid}: {rep}")
                    in_flight[rid]["mutated"] = True
                    stats["stop_jobs"] += 1
                elif action == "cancel" and rng.random() < 0.25:
                    rep = ipc_call(sock_a, {"command": "cancel", "id": rid})
                    if rep.get("error") and "already ended" not in str(rep.get("error")):
                        raise RuntimeError(f"cancel failed for req {rid}: {rep}")
                    if not rep.get("error"):
                        in_flight[rid]["mutated"] = True

            now = time.monotonic()
            if now >= next_ipc_fuzz:
                fuzz_raw_ipc(sock_a)
                stats["ipc_fuzz_bursts"] += 1
                next_ipc_fuzz = now + 8.0

            # 2c. Periodic cancel of a SIGTERM-ignoring job (alternating immediate startup race vs live mid-run
            #     `trap '' TERM` inside bwrap+systemd) to prove bounded TimeoutStopSec + stop-retry escalation.
            if now >= next_term_trap:
                trap_rep = ipc_call(
                    sock_a,
                    {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["tests-trap-term"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                        "priority": [sds.APP_TIER_MUTATOR, sds.TIER_HIGH_PRIORITY],
                        "queue": "trap-cancel",
                    },
                )
                if trap_rep.get("error"):
                    raise RuntimeError(f"Submit failed for tests-trap-term: {trap_rep}")
                trap_rid = int(trap_rep["id"])
                stats["submitted"] += 1
                live_phase = (stats["term_trap_cancels"] % 2 == 1)
                if live_phase:
                    time.sleep(0.45)  # sleep: exempt manual opt-in chaos soak waits for bwrap+trap '' TERM to enter sleep
                elif rng.random() < 0.5:
                    time.sleep(0.03)  # sleep: exempt manual opt-in chaos soak hits systemd-run unit-registration race window
                t_cancel0 = time.monotonic()
                cancel_rep = ipc_call(sock_a, {"command": "cancel", "id": trap_rid}, timeout=15.0)
                cancel_sec = time.monotonic() - t_cancel0
                if cancel_rep.get("error") or cancel_rep.get("state") != "cancelled":
                    raise RuntimeError(f"Unexpected cancel verdict for tests-trap-term req {trap_rid}: {cancel_rep}")
                if cancel_sec >= 12.0:
                    raise RuntimeError(
                        f"SIGTERM-ignoring cancel took {cancel_sec:.2f}s (expected < 12s via TimeoutStopSec=5s)"
                    )
                stats["cancelled"] += 1
                stats["term_trap_cancels"] += 1
                next_term_trap = time.monotonic() + 18.0

            # 3. Periodic live config reload (atomic rename triggers inotify ConfigWatcher + explicit reload IPC).
            if now >= next_reload:
                max_active_toggle = 3 if max_active_toggle == 2 else 2
                write_config(cfg_a, state_a, shared_ws, max_active=max_active_toggle)
                if stats["reloads"] % 2 == 1:
                    rep = ipc_call(sock_a, {"command": "reload"})
                    if rep.get("error"):
                        raise RuntimeError(f"Live config reload failed: {rep}")
                stats["reloads"] += 1
                next_reload = now + 15.0

            # 4. Periodic competing second SDScheduler instance B sharing `shared_ws` -> runs a job -> SIGKILL crash
            #    -> restarts and sweeps only its own orphan, without touching Daemon A's active workspaces.
            if now >= next_crash_b:
                before_b_dirs = {p.name for p in shared_ws.iterdir() if p.is_dir()}
                daemon_a_owner: str | None = None
                for p in shared_ws.iterdir():
                    of = p / "data" / ".sds-owner"
                    if of.exists():
                        try:
                            daemon_a_owner = of.read_text(encoding="utf-8", errors="replace").strip()
                            break
                        except OSError:
                            pass
                log_b_handle = log_b.open("a", encoding="utf-8")  # atomic-write: exempt live append-only daemon log
                proc_b = subprocess.Popen(
                    [str(binary), "--service", "--config", str(cfg_b), "--socket", str(sock_b)],
                    stdout=log_b_handle,
                    stderr=subprocess.STDOUT,
                    start_new_session=True,
                    env=daemon_env,
                )
                wait_daemon_ready(sock_b)
                rep_b = ipc_call(
                    sock_b,
                    {
                        "command": "submit",
                        "worktree": str(repo),
                        "base": base,
                        "jobs": ["tests-straggler"],
                        "ignore_proofs": True,
                        "record_proofs": False,
                        "replaceable": False,
                    },
                )
                if rep_b.get("error"):
                    raise RuntimeError(f"Daemon B submit failed: {rep_b}")
                time.sleep(0.6)  # sleep: exempt manual opt-in chaos soak waits briefly before mid-job SIGKILL
                os.kill(proc_b.pid, signal.SIGKILL)
                proc_b.wait(timeout=10)
                log_b_handle.close()
                proc_b = None
                b_orphans: list[Path] = []
                for p in shared_ws.iterdir():
                    if p.is_dir() and p.name not in before_b_dirs and (p / "data").exists():
                        owner_file = p / "data" / ".sds-owner"
                        if owner_file.exists():
                            try:
                                tag_val = owner_file.read_text(encoding="utf-8", errors="replace").strip()
                            except OSError:
                                continue
                            if daemon_a_owner is None or tag_val != daemon_a_owner:
                                b_orphans.append(p)
                for sf in (sock_b, Path(f"{sock_b}.lock")):
                    sf.unlink(missing_ok=True)
                log_b_handle = log_b.open("a", encoding="utf-8")  # atomic-write: exempt live append-only daemon log
                proc_b = subprocess.Popen(
                    [str(binary), "--service", "--config", str(cfg_b), "--socket", str(sock_b)],
                    stdout=log_b_handle,
                    stderr=subprocess.STDOUT,
                    start_new_session=True,
                    env=daemon_env,
                )
                wait_daemon_ready(sock_b)
                ipc_call(sock_b, {"command": "drain"})
                proc_b.wait(timeout=20)
                log_b_handle.close()
                proc_b = None
                for orphan in b_orphans:
                    if (orphan / "data").exists():
                        raise RuntimeError(f"Daemon B restart failed to sweep its own orphan workspace {orphan}/data")
                    stats["orphans_swept"] += 1
                stats["instance_b_crashes"] += 1
                next_crash_b = time.monotonic() + 25.0

            for rid in list(in_flight):
                st = ipc_call(sock_a, {"command": "status", "id": rid})
                if st.get("error"):
                    raise RuntimeError(f"status failed for req {rid}: {st}")
                state = st.get("state")
                age = time.monotonic() - in_flight[rid]["submitted_at"]
                if age > 90.0:
                    raise RuntimeError(f"HANG DETECTED: req {rid} ({in_flight[rid]['kind']}) stuck in {state} for {age:.1f}s: {st}")
                if state not in ("passed", "failed", "cancelled", "replaced"):
                    continue
                info = in_flight.pop(rid)
                # Check for workspaceLock collision marker (exit 42 in our cargo.sh stub)
                for je in st.get("jobs") or ():
                    if je.get("exit") == 42 or "WORKSPACE_LOCK_COLLISION_DETECTED" in str(je.get("log_tail", "")):
                        raise RuntimeError(f"WORKSPACE LOCK COLLISION in req {rid}: {je}")
                if state == "passed":
                    stats["passed"] += 1
                    if info["expect"] in ("failed", "failed_78", "failed_zero") and not info["mutated"]:
                        raise RuntimeError(f"Expected {info['expect']} for req {rid} but got passed: {st}")
                    if info["kind"] == "dirty_overlay":
                        stats["dirty_ok"] += 1
                    elif info["kind"] == "adhoc_dollar":
                        stats["dollar_ok"] += 1
                    elif info["kind"] == "export_paths":
                        exp_file = Path(info["export_dir"]) / "target" / "export-demo" / "artifact.txt"
                        if not exp_file.exists() or exp_file.read_text(encoding="utf-8").strip() != "exported-ok":
                            raise RuntimeError(f"export_paths failed to materialize {exp_file}: {st}")
                        shutil.rmtree(info["export_dir"], ignore_errors=True)
                        stats["export_ok"] += 1
                elif state == "failed":
                    stats["failed"] += 1
                    if info["expect"] == "passed" and not info["mutated"]:
                        raise RuntimeError(f"UNEXPECTED FAILURE in req {rid} ({info['kind']}): {st}")
                    if info["kind"] == "fail_log" and not info["mutated"]:
                        verify_bwrap_sandboxed_read_log(
                            sock_a, rid, "tests-always-fail", shared_ws, "CHAOS_SENTINEL_FAILURE_LINE"
                        )
                        stats["bwrap_checks"] += 1
                    if info["kind"] == "host_78" and not info["mutated"]:
                        entry = next(j for j in st["jobs"] if j["id"] == "check-host-78")
                        if entry.get("exit") != 78:
                            raise RuntimeError(f"Expected exact exit=78 for check-host-78, got {entry}")
                    if info["kind"] == "zero_test_fail" and not info["mutated"]:
                        entry = next(j for j in st["jobs"] if j["id"] == "tests-zero-checks")
                        if not entry.get("error"):
                            raise RuntimeError(f"Zero-test guard failure missing error message: {entry}")
                        stats["zero_guard_ok"] += 1
                else:
                    stats["cancelled"] += 1

            if time.monotonic() >= next_report:
                fds, rss = proc_stats(proc_a.pid)
                elapsed = int(time.monotonic() - t0)
                print(
                    f"[T+{elapsed:4d}s] sub={stats['submitted']} pass={stats['passed']} "
                    f"fail={stats['failed']} cancel={stats['cancelled']} trap={stats['term_trap_cancels']} "
                    f"dirty={stats['dirty_ok']} exp={stats['export_ok']} zero={stats['zero_guard_ok']} "
                    f"dollar={stats['dollar_ok']} bwrap={stats['bwrap_checks']} fuzz={stats['ipc_fuzz_bursts']} "
                    f"crashB={stats['instance_b_crashes']} | fds={fds} rss={rss} KiB",
                    flush=True,
                )
                if fds > 0 and init_fds > 0 and fds > init_fds + 128:
                    raise RuntimeError(f"FD LEAK suspected on Daemon A: init={init_fds}, now={fds}")
                if rss > 0 and init_rss > 0 and rss > max(init_rss * 8, 512 * 1024):
                    raise RuntimeError(f"RSS LEAK suspected on Daemon A: init={init_rss} KiB, now={rss} KiB")
                next_report = time.monotonic() + 10.0

            time.sleep(0.15)  # sleep: exempt manual opt-in chaos soak polling daemon socket readiness

        drain_deadline = time.monotonic() + 60.0
        while in_flight and time.monotonic() < drain_deadline:
            for rid in list(in_flight):
                st = ipc_call(sock_a, {"command": "status", "id": rid})
                if st.get("state") in ("passed", "failed", "cancelled", "replaced"):
                    in_flight.pop(rid, None)
            if in_flight:
                time.sleep(0.2)  # sleep: exempt manual opt-in chaos soak polling drain completion
        if in_flight:
            raise RuntimeError(f"Requests failed to drain cleanly: {in_flight}")
        for t in follower_threads:
            t.join(timeout=15.0)
        with follower_lock:
            if follower_errors:
                raise RuntimeError(f"Follower stream violation at drain: {follower_errors[0]}")

        end_fds, end_rss = proc_stats(proc_a.pid)
        print(
            f"\nReal-OS Chaos Soak COMPLETE ({args.duration}s): {json.dumps(stats)} | "
            f"daemonA fds {init_fds}->{end_fds}, rss {init_rss}->{end_rss} KiB | 0 violations",
            flush=True,
        )
        return 0
    except Exception:
        for label, lp in (("daemon-a.log", log_a), ("daemon-b.log", log_b)):
            if lp.exists():
                try:
                    tail = "\n".join(lp.read_text(encoding="utf-8", errors="replace").splitlines()[-80:])
                    print(f"\n--- {label} (last 80 lines) ---\n{tail}\n--- end {label} ---", file=sys.stderr, flush=True)
                except OSError:
                    pass
        raise
    finally:
        for proc, sock in ((proc_b, sock_b), (proc_a, sock_a)):
            if proc is not None and proc.poll() is None:
                try:
                    ipc_call(sock, {"command": "drain"}, timeout=10.0)
                    proc.wait(timeout=20)
                except Exception:
                    try:
                        os.killpg(proc.pid, signal.SIGTERM)
                        proc.wait(timeout=10)
                    except Exception:
                        pass
        for sf in (sock_a, Path(f"{sock_a}.lock"), sock_b, Path(f"{sock_b}.lock")):
            sf.unlink(missing_ok=True)
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
