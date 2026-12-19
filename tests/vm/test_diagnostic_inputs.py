"""Synthetic transport inputs only; no external source fixtures."""
import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import select
import socket
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import fixture_run

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import atomic_file
import diagnostic_inputs as inputs
import sdscheduler_client as sds


def package(data=b"authored tiny fixture\n"):
    return {"schema": 1, "files": [{"name": "fixture.txt", "source": "external/fixture.txt",
                                     "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(),
                                     "data_base64": base64.b64encode(data).decode()}]}


class DiagnosticInputs(unittest.TestCase):
    def setUp(self):
        # Transport tests model a disk-backed worker independently of where
        # the Python runner's synthetic fixture storage happens to live.
        observation = patch.object(inputs, "filesystem_type", return_value=0xef53)
        observation.start()
        self.addCleanup(observation.stop)

    def test_memory_and_fuse_scratch_are_refused(self):
        for kind in (0x01021994, 0x858458f6, 0x65735546):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as parent, \
                    patch.object(inputs, "filesystem_type", return_value=kind):
                with self.assertRaisesRegex(ValueError, "disk-backed"):
                    with inputs.materialize(package(), parent):
                        self.fail("unsupported scratch was materialized")
                self.assertEqual(list(Path(parent).iterdir()), [])

    def test_materialize_round_trip_and_cleanup_on_error(self):
        with tempfile.TemporaryDirectory() as parent:
            with self.assertRaisesRegex(RuntimeError, "synthetic failure"):
                with inputs.materialize(package(), parent) as (source, scratch):
                    self.assertEqual(inputs.package_from_directory(source), package())
                    self.assertEqual(source.stat().st_mode & 0o777, 0o500)
                    self.assertEqual(scratch.stat().st_mode & 0o777, 0o700)
                    atomic_file.write_text(scratch / "derived", "owned output")
                    raise RuntimeError("synthetic failure")
            self.assertEqual(list(Path(parent).iterdir()), [])

    def test_refuses_hash_size_names_paths_and_aggregate(self):
        for field, value in (("sha256", "0" * 64), ("size_bytes", 1), ("name", "../escape"),
                             ("source", "/host/file"), ("source", "a/../b"),
                             ("source", "a//b"), ("name", "manifest.json"), ("data_base64", "!")):
            with self.subTest(field=field, value=value):
                document = package()
                document["files"][0][field] = value
                with self.assertRaises(ValueError):
                    inputs.validate_package(document)
        document = package()
        document["files"] *= 2
        with self.assertRaises(ValueError):
            inputs.validate_package(document)
        manifest = {"schema": 1, "files": [{key: value for key, value in package()["files"][0].items()
                                           if key != "data_base64"}]}
        manifest["files"][0]["size_bytes"] = inputs.MAX_BYTES + 1
        with self.assertRaises(ValueError):
            inputs.validate_manifest(manifest)

    def test_directory_rejects_symlink_and_hardlink(self):
        with tempfile.TemporaryDirectory() as parent:
            root = Path(parent)
            source = root / "source"
            source.mkdir()
            meta = {key: value for key, value in package()["files"][0].items() if key != "data_base64"}
            atomic_file.write_text(source / "manifest.json", json.dumps({"schema": 1, "files": [meta]}))
            outside = root / "outside"
            atomic_file.write_bytes(outside, b"authored tiny fixture\n")
            target = source / "fixture.txt"
            target.symlink_to(outside)
            with self.assertRaises(OSError):
                inputs.package_from_directory(source)
            target.unlink()
            target.hardlink_to(outside)
            with self.assertRaises(ValueError):
                inputs.package_from_directory(source)

    def test_manifest_digest_is_canonical_and_rejects_unknown_fields(self):
        metadata = {key: value for key, value in package()["files"][0].items() if key != "data_base64"}
        manifest = {"schema": 1, "files": [metadata]}
        self.assertEqual(inputs.manifest_sha256(manifest), hashlib.sha256(json.dumps(
            manifest, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest())
        with self.assertRaises(ValueError):
            inputs.validate_manifest({**manifest, "extra": "refused"})


class _MockSchedulerServer:
    """In-process Unix domain socket mock of SDScheduler for focused input transport tests."""

    def __init__(self, socket_path: Path, *, features: list[str]) -> None:
        self.socket_path = socket_path
        self.features = list(features)
        self.received: list[dict[str, object]] = []
        self._lock = threading.Lock()
        self._listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._listener.bind(os.fspath(socket_path))
        self._listener.listen(16)
        self._listener.setblocking(False)
        self._wake_r, self._wake_w = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()

    def _handle(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(10.0)
            with conn.makefile("rb") as reader:
                raw = reader.readline()
            if not raw:
                return
            msg = json.loads(raw.decode("utf-8"))
            with self._lock:
                self.received.append(msg)
            cmd = msg.get("command")
            if cmd == "status" and "id" not in msg:
                reply = {"done": True, "features": self.features}
            elif cmd == "run":
                reply = {"id": 1, "state": "active", "queue": "main", "priority": [0, 0]}
            elif cmd == "wait":
                reply = {"done": True, "state": "passed"}
            elif cmd == "status" and msg.get("id") == 1:
                reply = {
                    "id": 1,
                    "state": "passed",
                    "jobs": [{"id": "focused", "state": "passed", "exit": 0}],
                }
            else:
                reply = {"error": f"unexpected command: {cmd}"}
            conn.sendall((json.dumps(reply, separators=(",", ":")) + "\n").encode("utf-8"))
        finally:
            conn.close()

    def _serve(self) -> None:
        while True:
            readable, _, _ = select.select([self._listener, self._wake_r], [], [])
            if self._wake_r in readable:
                return
            if self._listener in readable:
                try:
                    conn, _ = self._listener.accept()
                except OSError:
                    continue
                self._handle(conn)

    def close(self) -> None:
        try:
            os.write(self._wake_w, b"x")
        except OSError:
            pass
        self._thread.join(timeout=5.0)
        self._listener.close()
        os.close(self._wake_r)
        os.close(self._wake_w)


class FocusedDiagnosticInputsTransport(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="diag-transport-")
        self.addCleanup(self.directory.cleanup)
        self.base = Path(self.directory.name)
        self.root = self.base / "checkout"
        self.root.mkdir()
        (self.root / "bin").mkdir()
        atomic_file.write_text(self.root / "bin" / "id", "#!/bin/sh\necho 1000\n")
        (self.root / "bin" / "id").chmod(0o755)
        self.calls = self.base / "calls.jsonl"
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        atomic_file.write_text(
            self.root / "scripts" / "sdscheduler_client.py",
            "import json, sys\n"
            f"with open({str(self.calls)!r}, 'a', encoding='utf-8') as out:\n"
            "    out.write(json.dumps(sys.argv[1:]) + '\\n')\n",
        )
        self.inputs_dir = self.base / "inputs"
        self.scratch_dir = self.base / "scratch"
        self.inputs_dir.mkdir(mode=0o700)
        self.scratch_dir.mkdir(mode=0o700)
        self.payload = b"print('measured')\n"
        atomic_file.write_bytes(self.inputs_dir / "measure.py", self.payload)
        self.manifest = {
            "schema": 1,
            "files": [{
                "name": "measure.py",
                "source": "external/measure.py",
                "size_bytes": len(self.payload),
                "sha256": hashlib.sha256(self.payload).hexdigest(),
            }],
        }
        atomic_file.write_text(self.inputs_dir / "manifest.json", json.dumps(self.manifest) + "\n")

    def _run_focused(self, line: str, **extra: str):
        env = {
            "PATH": f"{self.root / 'bin'}:/usr/bin:/bin",
            "HOME": str(self.root),
            "LANG": "C.UTF-8",
            "SEEDDESK_FOCUSED_COMMAND": line,
            **extra,
        }
        return fixture_run(
            ["scripts/focused.sh"],
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=60,
            env=env,
            unadmitted_through=(self.root / "scripts" / "sdscheduler_client.py",),
        )

    def _recorded_calls(self) -> list[list[str]]:
        if not self.calls.exists():
            return []
        return [json.loads(line) for line in self.calls.read_text(encoding="utf-8").splitlines()]

    def _start_server(self, *, features: list[str]) -> _MockSchedulerServer:
        sock_dir = tempfile.TemporaryDirectory(prefix="sds-diag-", dir="/tmp")
        self.addCleanup(sock_dir.cleanup)
        server = _MockSchedulerServer(Path(sock_dir.name) / "sock", features=features)
        self.addCleanup(server.close)
        return server

    def test_focused_sh_and_client_transport_inputs_plain_and_export(self) -> None:
        server = self._start_server(
            features=[sds.EVIDENCE_EXPORTS_FEATURE, sds.RESULT_EXPORTS_FEATURE, sds.DIAGNOSTIC_INPUTS_FEATURE]
        )
        cases = (
            ("plain", 'python3 "$SEEDDESK_DIAGNOSTIC_INPUTS/measure.py"', ""),
            ("export", 'SEEDDESK_FOCUSED_EXPORT=.artifacts/out python3 "$SEEDDESK_DIAGNOSTIC_INPUTS/measure.py"',
             ".artifacts/out"),
        )
        for label, line, expected_export in cases:
            with self.subTest(case=label):
                if self.calls.exists():
                    self.calls.unlink()
                server.received.clear()
                res = self._run_focused(
                    line,
                    SEEDDESK_DIAGNOSTIC_INPUTS=str(self.inputs_dir),
                    SEEDDESK_DIAGNOSTIC_SCRATCH=str(self.scratch_dir),
                )
                self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
                [argv] = self._recorded_calls()
                self.assertIn("--diagnostic-inputs", argv)
                self.assertEqual(argv[argv.index("--diagnostic-inputs") + 1], str(self.inputs_dir))

                # Feed the exact argv emitted by focused.sh into the real sdscheduler_client.main()
                # against our in-process Unix socket mock SDScheduler.
                clean_env = {
                    "PATH": "/usr/bin:/bin",
                    "HOME": str(self.root),
                    "SDSCHEDULER_SOCKET": str(server.socket_path),
                    "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
                }
                stdout_buf, stderr_buf = io.StringIO(), io.StringIO()
                with patch.dict(os.environ, clean_env, clear=True), \
                        contextlib.redirect_stdout(stdout_buf), contextlib.redirect_stderr(stderr_buf):
                    rc = sds.main(argv)
                self.assertEqual(rc, 0, stdout_buf.getvalue() + stderr_buf.getvalue())
                run_msgs = [m for m in server.received if m.get("command") == "run"]
                self.assertEqual(len(run_msgs), 1)
                run_msg = run_msgs[0]
                self.assertIn("diagnostic_inputs", run_msg)
                payloads = inputs.validate_package(run_msg["diagnostic_inputs"])
                self.assertEqual(len(payloads), 1)
                meta, raw = payloads[0]
                self.assertEqual(meta["name"], "measure.py")
                self.assertEqual(raw, self.payload)
                self.assertEqual(hashlib.sha256(raw).hexdigest(), self.manifest["files"][0]["sha256"])
                env_sent = run_msg.get("env") or {}
                self.assertNotIn(inputs.INPUTS_ENV, env_sent)
                self.assertNotIn(inputs.SCRATCH_ENV, env_sent)
                if expected_export:
                    self.assertEqual(run_msg.get("export_results"), [expected_export])
                    self.assertEqual(env_sent.get("SEEDDESK_FOCUSED_EXPORT"), expected_export)
                else:
                    self.assertNotIn("export_results", run_msg)

    def test_client_refuses_older_scheduler_without_diagnostic_inputs_feature(self) -> None:
        server = self._start_server(features=[sds.EVIDENCE_EXPORTS_FEATURE, sds.RESULT_EXPORTS_FEATURE])
        clean_env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(self.root),
            "SDSCHEDULER_SOCKET": str(server.socket_path),
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
        }
        stderr_buf = io.StringIO()
        with patch.dict(os.environ, clean_env, clear=True), contextlib.redirect_stderr(stderr_buf):
            rc = sds.main([
                "run", "--root", str(self.root), "--diagnostic-inputs", str(self.inputs_dir),
                "--", "/bin/sh", "-c", "true",
            ])
        self.assertEqual(rc, 2)
        self.assertIn(sds.DIAGNOSTIC_INPUTS_FEATURE, stderr_buf.getvalue())
        self.assertIn("Restart SeedDesk", stderr_buf.getvalue())
        self.assertEqual([m for m in server.received if m.get("command") == "run"], [])

    def test_focused_sh_and_client_fail_closed_on_missing_or_tampered_inputs(self) -> None:
        # 1. focused.sh refuses incomplete or broken diagnostic env/directories before calling client.
        broken_dir = self.base / "missing-dir"
        empty_inputs = self.base / "no-manifest"
        empty_inputs.mkdir()
        link_inputs = self.base / "link-inputs"
        link_inputs.symlink_to(self.inputs_dir)
        ro_scratch = self.base / "ro-scratch"
        ro_scratch.mkdir(mode=0o500)
        self.addCleanup(lambda: ro_scratch.chmod(0o700))

        bad_envs = (
            ("missing_scratch_env", {"SEEDDESK_DIAGNOSTIC_INPUTS": str(self.inputs_dir)}),
            ("missing_inputs_env", {"SEEDDESK_DIAGNOSTIC_SCRATCH": str(self.scratch_dir)}),
            ("missing_inputs_dir", {"SEEDDESK_DIAGNOSTIC_INPUTS": str(broken_dir),
                                    "SEEDDESK_DIAGNOSTIC_SCRATCH": str(self.scratch_dir)}),
            ("missing_manifest", {"SEEDDESK_DIAGNOSTIC_INPUTS": str(empty_inputs),
                                  "SEEDDESK_DIAGNOSTIC_SCRATCH": str(self.scratch_dir)}),
            ("symlink_inputs_dir", {"SEEDDESK_DIAGNOSTIC_INPUTS": str(link_inputs),
                                    "SEEDDESK_DIAGNOSTIC_SCRATCH": str(self.scratch_dir)}),
            ("unwritable_scratch", {"SEEDDESK_DIAGNOSTIC_INPUTS": str(self.inputs_dir),
                                    "SEEDDESK_DIAGNOSTIC_SCRATCH": str(ro_scratch)}),
        )
        for label, extra in bad_envs:
            with self.subTest(case=label):
                res = self._run_focused("true", **extra)
                self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
                self.assertIn("make focused:", res.stderr)
                self.assertEqual(self._recorded_calls(), [])

        # 2. sdscheduler_client refuses missing or tampered declared file BEFORE touching socket.
        server = self._start_server(features=[sds.DIAGNOSTIC_INPUTS_FEATURE])
        clean_env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(self.root),
            "SDSCHEDULER_SOCKET": str(server.socket_path),
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
        }
        tampered_dir = self.base / "tampered"
        tampered_dir.mkdir()
        atomic_file.write_text(tampered_dir / "manifest.json", json.dumps(self.manifest) + "\n")
        # Missing declared file:
        stderr_buf = io.StringIO()
        with patch.dict(os.environ, clean_env, clear=True), contextlib.redirect_stderr(stderr_buf):
            rc = sds.main(["run", "--root", str(self.root), "--diagnostic-inputs", str(tampered_dir),
                           "--", "/bin/sh", "-c", "true"])
        self.assertEqual(rc, 2)
        self.assertIn("Cannot stage diagnostic inputs", stderr_buf.getvalue())
        self.assertEqual(server.received, [])

        # Same-size tampered declared file:
        atomic_file.write_bytes(tampered_dir / "measure.py", b"X" * len(self.payload))
        stderr_buf = io.StringIO()
        with patch.dict(os.environ, clean_env, clear=True), contextlib.redirect_stderr(stderr_buf):
            rc = sds.main(["run", "--root", str(self.root), "--diagnostic-inputs", str(tampered_dir),
                           "--", "/bin/sh", "-c", "true"])
        self.assertEqual(rc, 2)
        self.assertIn("SHA256", stderr_buf.getvalue())
        self.assertEqual(server.received, [])

        # Inside an already-placed scheduler job, --diagnostic-inputs fails closed:
        stderr_buf = io.StringIO()
        with patch.dict(os.environ, {**clean_env, "SEEDDESK_JOB_ID": "focused"}, clear=True), \
                contextlib.redirect_stderr(stderr_buf):
            rc = sds.main(["run", "--root", str(self.root), "--diagnostic-inputs", str(self.inputs_dir),
                           "--", "/bin/sh", "-c", "true"])
        self.assertEqual(rc, 2)
        self.assertIn("inside an SDScheduler job", stderr_buf.getvalue())

    def test_make_footage_runs_directly_with_valid_inputs_and_fails_closed_if_incomplete(self) -> None:
        atomic_file.write_text(
            self.root / "Makefile",
            "footage:\n\t@printf '%s|%s\\n' \"$$SEEDDESK_DIAGNOSTIC_INPUTS\" \"$$SEEDDESK_FOCUSED_EXPORT\"\n",
        )
        take = ".artifacts/footage/demo/take-1"
        line = f'SEEDDESK_FOCUSED_EXPORT={take} make footage SCRIPT="$SEEDDESK_DIAGNOSTIC_INPUTS/measure.py" OUT={take}'
        ok = self._run_focused(
            line,
            SEEDDESK_DIAGNOSTIC_INPUTS=str(self.inputs_dir),
            SEEDDESK_DIAGNOSTIC_SCRATCH=str(self.scratch_dir),
        )
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertEqual(ok.stdout.strip().splitlines()[-1], f"{self.inputs_dir}|{take}")
        self.assertEqual(self._recorded_calls(), [])

        missing_scratch = self._run_focused(line, SEEDDESK_DIAGNOSTIC_INPUTS=str(self.inputs_dir))
        self.assertEqual(missing_scratch.returncode, 1)
        self.assertIn("incomplete diagnostic inputs environment", missing_scratch.stderr)

    def test_run_adhoc_validates_diagnostic_inputs_package(self) -> None:
        bad = package()
        bad["files"][0]["sha256"] = "0" * 64
        with patch.object(sds, "require_background_work_for_heavy_job"), \
                self.assertRaisesRegex(ValueError, "SHA256"):
            sds.run_adhoc(self.root, "true", diagnostic_inputs=bad)


if __name__ == "__main__":
    unittest.main()
