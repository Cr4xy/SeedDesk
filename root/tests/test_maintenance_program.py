from contextlib import ExitStack, contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import atomic_file
import maintenance_program
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "setup"))
import artifact_transfer


class MaintenanceBuildOutputTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.compiled = self.root / "cargo-output"
        self.destination = self.root / "maintenance-output"
        self.payload = b"\x7fELFcompiled maintenance fixture"
        atomic_file.write_bytes(self.compiled, self.payload)
        self.compiled.chmod(0o755)

    @contextmanager
    def _build_env(self, compile_output, *, selector=None):
        owner = types.SimpleNamespace(pw_dir=str(self.root), pw_uid=os.geteuid())
        program = types.SimpleNamespace(id="maintenance", manifest="host/fixture/Cargo.toml", binary="seeddeskctl-root")
        compiler = self.root / "rustup/toolchains/1.99.0-fixture-host/bin/rustc"
        compiler.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(compiler, b"compiler fixture")
        lock = self.root / "build.lock"
        atomic_file.write_bytes(lock, b"")
        lock.chmod(0o600)
        with ExitStack() as stack:
            if selector is not None:
                stack.enter_context(patch.object(maintenance_program.rust_toolchain, "select", return_value=selector))
            stack.enter_context(patch.object(maintenance_program.root_helper_build, "account", return_value=owner))
            stack.enter_context(patch.object(maintenance_program.root_helper_build, "storage", return_value=self.root))
            stack.enter_context(patch.object(maintenance_program.root_helper_build, "version", return_value="1.99.0"))
            stack.enter_context(patch.object(maintenance_program.root_helper_build, "native_host", return_value="fixture-host"))
            stack.enter_context(patch.object(maintenance_program.root_helper_build, "toolchain_identity", return_value={"rustc": "fixture"}))
            stack.enter_context(patch.object(maintenance_program.native_programs, "load", return_value=[program]))
            stack.enter_context(patch.object(maintenance_program.subprocess, "run", side_effect=compile_output))
            yield compiler

    def _write_cargo_output(self) -> Path:
        output = self.root / "maintenance/target/release/seeddeskctl-root"
        output.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(output, self.payload)
        output.chmod(0o755)
        return output

    def test_cargo_hard_link_is_detached_before_the_strict_transfer(self):
        alias = self.root / "cargo-deps-output"
        os.link(self.compiled, alias)
        self.assertEqual(self.compiled.stat().st_nlink, 2)
        for mask in (0o002, 0o077):
            with self.subTest(umask=mask):
                previous = os.umask(mask)
                try:
                    data = maintenance_program.publish_compiled(self.compiled, self.destination, os.geteuid())
                finally:
                    os.umask(previous)
                self.assertEqual(data, self.payload)
                self.assertEqual(self.destination.stat().st_nlink, 1)
                self.assertNotEqual(self.destination.stat().st_ino, self.compiled.stat().st_ino)
                self.assertEqual(self.destination.stat().st_mode & 0o777, 0o555)
                channel = io.BytesIO()
                artifact_transfer.send_file(self.destination, "seeddeskctl-root", channel)
                self.assertTrue(channel.getvalue().endswith(self.payload))
        self.assertEqual(alias.read_bytes(), self.payload)
        self.assertEqual(self.compiled.stat().st_mode & 0o777, 0o755)

    def test_unsafe_compiler_outputs_preserve_the_published_copy(self):
        atomic_file.write_bytes(self.destination, b"keep previous")
        linked = self.root / "linked-output"
        linked.symlink_to(self.compiled)
        for source, uid, mode in [(linked, os.geteuid(), 0o755), (self.compiled, os.geteuid() + 1, 0o755),
                                  (self.compiled, os.geteuid(), 0o777), (self.compiled, os.geteuid(), 0o644)]:
            with self.subTest(source=source, uid=uid, mode=mode):
                self.compiled.chmod(mode)
                with self.assertRaises(OSError):
                    maintenance_program.publish_compiled(source, self.destination, uid)
                self.assertEqual(self.destination.read_bytes(), b"keep previous")

    def test_a_multi_call_selector_puts_the_pinned_compiler_first_for_cargo(self):
        # Fedora's rustup-init, run as rustup, installs no rustc proxy, so the
        # maintenance build's cargo finds the pinned compiler only through PATH.
        selector = maintenance_program.rust_toolchain.Selector
        for chosen, expected_prefix in ((selector("/usr/bin/rustup"), ""),
                                        (selector("/usr/bin/rustup-init", "rustup", "/usr/bin/bash"), "compiler")):
            paths = []
            def compile_output(command, **options):
                if command[0] == "/usr/bin/python3":
                    return
                paths.append(options["env"]["PATH"])
                self._write_cargo_output()
            with self.subTest(selector=chosen), self._build_env(compile_output, selector=chosen) as compiler:
                maintenance_program.build(self.root)
                expected = f"{compiler.parent}:/usr/bin:/bin" if expected_prefix else "/usr/bin:/bin"
                self.assertEqual(paths, [expected])

    def test_only_the_persons_choice_lets_the_dependency_check_accept_a_known_advisory(self):
        # Root setup names the command the person ran in SEEDDESK_INVOKED_AS
        # (root_setup_account.py); the root precheck takes it as an argument.
        for accepting, invoked in ((False, None), (True, "sudo make run")):
            prechecks = []
            def compile_output(command, **options):
                if command[0] == "/usr/bin/python3":
                    prechecks.append(command)
                    self.assertNotIn("ACCEPT_KNOWN_ADVISORIES", " ".join(options["env"]))
                    return
                self._write_cargo_output()
            with self.subTest(accepting=accepting), self._build_env(compile_output), patch.dict(os.environ):
                os.environ.pop("SEEDDESK_INVOKED_AS", None)
                if invoked:
                    os.environ["SEEDDESK_INVOKED_AS"] = invoked
                maintenance_program.build(self.root, accept_known_advisories=accepting)
                self.assertEqual(len(prechecks), 1)
                self.assertEqual("--accept-known-advisories" in prechecks[0], accepting)
                if invoked:
                    self.assertEqual(prechecks[0][-2:], ["--invoked-as", invoked])
                else:
                    self.assertNotIn("--invoked-as", prechecks[0])

    def test_build_publishes_and_receipts_the_detached_output(self):
        calls = []
        def compile_output(command, **options):
            calls.append(command)
            if command[0] == "/usr/bin/python3":
                self.assertIn("dependency_security.py", command[3])
                return
            self.assertEqual(len(calls), 2)
            self.assertEqual(options["umask"], 0o077)
            output = self._write_cargo_output()
            os.link(output, output.with_name("cargo-linked-output"))
        with self._build_env(compile_output):
            output = maintenance_program.build(self.root)
        self.assertEqual(output, self.root / "maintenance/seeddeskctl-root")
        self.assertEqual(output.stat().st_nlink, 1)
        self.assertEqual(output.read_bytes(), self.payload)
        receipt = output.parent / "built-v1.json"
        self.assertEqual(json.loads(receipt.read_text()), {
            "program": "maintenance", "binary": hashlib.sha256(self.payload).hexdigest(),
            "toolchain": {"rustc": "fixture"}})
        self.assertEqual(receipt.stat().st_mode & 0o777, 0o600)
