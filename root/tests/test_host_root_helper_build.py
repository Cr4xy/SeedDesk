"""Root-package compiler provenance; no native compilation or download here."""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from root_test_fixture import ROOT, completed

import atomic_file
import host_privileged_service
import host_spawner
import host_dependency_packages as packages
import root_helper_build as builder
import rust_toolchain
import seeddesk_locations


class ProtectedRootHelperTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name)
        self.owner = SimpleNamespace(pw_uid=os.geteuid(), pw_dir=str(self.home))
        self.protected = self.home / ".local/share/seeddesk/runtime/root-helpers/spawner"
        self.protected.mkdir(parents=True, mode=0o700)
        self.digest = hashlib.sha256(b"sources").hexdigest()
        self.account = mock.patch.object(builder, "account", return_value=self.owner)
        self.account.start()
        self.addCleanup(self.account.stop)
        # Production resolves NSS and refuses UID zero; a sealed fixture may
        # map its account to zero, and uses its own temporary directory.
        self.store = mock.patch.object(builder, "storage", return_value=self.protected)
        self.store.start()
        self.addCleanup(self.store.stop)
        self.calls = []
        # What `toolchain_identity` answers: the compiler and C toolchain this
        # fixture host builds with. A test changes it to update the host.
        self.toolchain = {"rustc": "rustc 1.99.0\ncommit-hash: abc", "profile": "ubuntu-24.04",
                          "packages": {"gcc": "4:13.2.0-7ubuntu1", "libc6-dev": "2.39-0ubuntu8.9"}}
        self.identity = mock.patch.object(builder, "toolchain_identity",
                                          side_effect=lambda root, environment: json.loads(json.dumps(self.toolchain)))
        self.identity.start()
        self.addCleanup(self.identity.stop)

    def run_builder(self, arguments, **kwargs):
        self.calls.append((arguments, kwargs))
        if "toolchain" in arguments:
            compiler = Path(kwargs["env"]["RUSTUP_HOME"]) / "toolchains" / (builder.version(ROOT) + "-" + builder.native_host()) / "bin/rustc"
            compiler.parent.mkdir(parents=True)
            atomic_file.write_bytes(compiler, b"protected compiler")
        else:
            atomic_file.write_bytes(Path(arguments[arguments.index("-o") + 1]), b"trusted compiled helper")

    def _binary(self):
        return builder.binary(ROOT, self.digest, host_spawner.RECIPE, host_spawner.SOURCES[0])

    def _package_bytes(self):
        return builder.package_bytes(ROOT, self.digest, host_spawner.RECIPE, host_spawner.SOURCES[0])

    def build(self):
        with mock.patch.object(builder.subprocess, "run", side_effect=self.run_builder):
            return self._binary()

    def _seed_helper(self, content: bytes, *, digest: str | None = None, dir_mode: int | None = 0o700,
                     mode: int | None = 0o755, toolchain: dict | None = None,
                     receipt_name: str = builder.RECEIPT, with_lock: bool = False):
        digest = self.digest if digest is None else digest
        target = self.protected / digest / "seeddesk-spawner"
        if dir_mode is None:
            target.parent.mkdir()
        else:
            target.parent.mkdir(mode=dir_mode)
        atomic_file.write_bytes(target, content)
        if mode is not None:
            target.chmod(mode)
        receipt_doc = {"source": digest, "binary": hashlib.sha256(content).hexdigest()}
        if receipt_name == builder.RECEIPT:
            receipt_doc["toolchain"] = (
                {"rustc": "pinned compiler identity"} if toolchain is None else toolchain
            )
        receipt = target.parent / receipt_name
        atomic_file.write_text(receipt, json.dumps(receipt_doc))
        if with_lock:
            lock_path = self.protected / "build.lock"
            atomic_file.write_bytes(lock_path, b"")
            lock_path.chmod(0o600)
        return target, receipt

    def test_only_protected_compiler_and_cache_feed_the_host_package(self):
        planted = self.home / ".cache/seeddesk/native-spawner" / self.digest / "seeddesk-spawner"
        planted.parent.mkdir(parents=True)
        atomic_file.write_bytes(planted, b"planted by an agent")
        with mock.patch.dict(os.environ, {"RUSTUP_HOME": "/tmp/untrusted", "CARGO_HOME": "/tmp/untrusted", "RUSTFLAGS": "-Clinker=/tmp/untrusted"}):
            result = self.build()
        self.assertEqual(result.parent, self.protected / self.digest)
        self.assertEqual(result.read_bytes(), b"trusted compiled helper")
        self.assertEqual(len(self.calls), 2)
        for arguments, kwargs in self.calls:
            prefix = rust_toolchain.rustup_command()
            self.assertEqual(arguments[:len(prefix)], prefix)
            self.assertEqual(kwargs["env"]["RUSTUP_HOME"], str(self.protected / "rustup"))
            self.assertEqual(kwargs["env"]["CARGO_HOME"], str(self.protected / "cargo"))
            self.assertNotIn("RUSTFLAGS", kwargs["env"])
        self.assertIn("-Clinker=/usr/bin/cc", self.calls[-1][0])
        self.assertEqual(self.build(), result)
        self.assertEqual(len(self.calls), 2, "an unchanged source must not compile again")
        atomic_file.write_bytes(result, b"cache changed")
        self.build()
        self.assertEqual(len(self.calls), 3)
        self.assertEqual(result.read_bytes(), b"trusted compiled helper")
        atomic_file.write_bytes(result.parent / builder.RECEIPT, b"broken receipt")
        self.build()
        self.assertEqual(len(self.calls), 4)

    def test_compiler_download_is_quiet_and_explains_the_fixed_helper_build(self):
        with contextlib.redirect_stdout(io.StringIO()) as messages:
            self.build()
            self.build()
        lines = messages.getvalue().splitlines()
        self.assertEqual(len(lines), 1, "cached builds announce no download")
        self.assertIn("pinned Rust", lines[0])
        self.assertIn("about 120 MB", lines[0])
        self.assertIn("fixed root helpers", lines[0])
        arguments, settings = self.calls[0]
        expected = rust_toolchain.rustup_command("--quiet", "toolchain", "install")
        self.assertEqual(arguments[:len(expected)], expected)
        self.assertNotIn("TERM", settings["env"])

    def test_root_consumes_only_a_verified_account_build(self):
        result = self.build()
        self.owner.pw_uid = 123456
        # Ownership verification is separate from UID selection in this
        # account fixture; root's path must never reach a compiler invocation.
        builder.toolchain_identity.reset_mock()
        with mock.patch.object(builder.os, "geteuid", return_value=0), mock.patch.object(builder, "verify"), mock.patch.object(builder.subprocess, "run") as compiler:
            self.assertEqual(self._binary(), result)
            atomic_file.write_bytes(result, b"changed")
            with self.assertRaisesRegex(OSError, "desktop account"):
                self._binary()
            compiler.assert_not_called()
        # Root never runs the account's toolchain to ask what it is.
        builder.toolchain_identity.assert_not_called()

    def test_account_packaging_keeps_the_receipt_private_under_umask_002(self):
        original = os.umask(0o002)
        try:
            with mock.patch.object(builder.subprocess, "run", side_effect=self.run_builder):
                for _ in range(2):
                    self.assertEqual(self._package_bytes(), b"trusted compiled helper")
            self.assertEqual((self.protected / self.digest / builder.RECEIPT).stat().st_mode & 0o777, 0o600)
            self.assertEqual(len(self.calls), 2, "a private receipt must allow the next cache hit")
        finally:
            os.umask(original)

    def test_builder_rechecks_a_cache_published_while_waiting_for_the_lock(self):
        target = self.protected / self.digest / "seeddesk-spawner"
        compiler = self.protected / "rustup/toolchains" / (builder.version(ROOT) + "-" + builder.native_host()) / "bin/rustc"
        compiler.parent.mkdir(parents=True)
        atomic_file.write_bytes(compiler, b"protected compiler")
        @contextlib.contextmanager
        def competing_build(*_args, **_kwargs):
            self._seed_helper(b"concurrent trusted build", mode=None, toolchain=self.toolchain)
            yield
        with mock.patch.object(builder.lock_context, "held_flock", competing_build), mock.patch.object(builder.subprocess, "run") as compiler:
            self.assertEqual(self._binary(), target)
            compiler.assert_not_called()

    def test_a_toolchain_change_rebuilds_the_helper_and_its_receipt_names_it(self):
        result = self.build()
        receipt = json.loads((result.parent / builder.RECEIPT).read_text())
        self.assertEqual(receipt, {"source": self.digest, "toolchain": self.toolchain,
                                   "binary": hashlib.sha256(result.read_bytes()).hexdigest()})
        self.assertEqual(len(self.calls), 2)
        for change in (("packages", "gcc", "4:13.2.0-7ubuntu2"), ("packages", "libc6-dev", None),
                       ("rustc", None, "rustc 1.99.0\ncommit-hash: def")):
            with self.subTest(change):
                field, package, value = change
                if package is None:
                    self.toolchain[field] = value
                else:
                    self.toolchain[field][package] = value
                compiled = len(self.calls)
                self.assertEqual(self.build(), result)
                self.assertEqual(len(self.calls), compiled + 1, "a changed toolchain must compile again")
                self.assertEqual(json.loads((result.parent / builder.RECEIPT).read_text())["toolchain"],
                                 self.toolchain)
                self.build()
                self.assertEqual(len(self.calls), compiled + 1, "the same toolchain must not compile again")

    def test_a_build_from_before_the_toolchain_was_recorded_is_never_taken(self):
        self._seed_helper(b"helper of an unknown toolchain", mode=None, receipt_name="built-v1.json")
        with mock.patch.object(builder.os, "geteuid", return_value=0), mock.patch.object(builder, "verify"), \
                self.assertRaisesRegex(OSError, "desktop account"):
            self._binary()
        self.assertEqual(self.build().read_bytes(), b"trusted compiled helper")

    def test_the_toolchain_identity_is_the_pinned_rustc_and_the_c_toolchain_it_links_with(self):
        import host_requirements
        import native_toolchain

        self.identity.stop()
        self.addCleanup(self.identity.start)
        native = {"profile": "arch", "packages": {"gcc": "15.2.1", "binutils": "2.45", "glibc": None}}
        answer = completed("rustc 1.99.0\ncommit-hash: abc\nLLVM version: 21\n")
        environment = {"RUSTUP_HOME": "/protected/rustup"}
        with mock.patch.object(builder.subprocess, "run", return_value=answer) as run, \
                mock.patch.object(native_toolchain, "installed_identity", return_value=native) as installed:
            identity = builder.toolchain_identity(ROOT, environment)
        self.assertEqual(identity, {"rustc": answer.stdout.strip(), **native})
        self.assertEqual(run.call_args.args[0], rust_toolchain.rustup_command("run", builder.version(ROOT), "rustc", "-vV"))
        self.assertEqual(run.call_args.kwargs["env"], environment)
        installed.assert_called_once_with(ROOT, native_toolchain.C_TOOLCHAIN_NEEDS)
        refusals = {
            "a compiler that names no commit": (completed("rustc 1.99.0\n"), None),
            "a failed compiler": (completed("", "no such toolchain", 1), None),
            "an unreadable package database": (answer, host_requirements.RequirementsError("dpkg-query failed")),
        }
        for label, (reply, failure) in refusals.items():
            with self.subTest(label), mock.patch.object(builder.subprocess, "run", return_value=reply), \
                    mock.patch.object(native_toolchain, "installed_identity", return_value=native,
                                      side_effect=failure), self.assertRaises(OSError):
                builder.toolchain_identity(ROOT, environment)

    def test_the_guest_build_is_bound_to_its_toolchain_too(self):
        cache = self.home / "compiler-cache"
        compiled = []

        def compile_guest(arguments, **_kwargs):
            compiled.append(arguments)
            atomic_file.write_bytes(Path(arguments[arguments.index("-o") + 1]),
                                    f"guest helper with {self.toolchain['packages']['gcc']}".encode())

        def guest():
            with mock.patch.dict(os.environ, {"SEEDDESK_COMPILER_CACHE": str(cache)}), \
                    mock.patch.object(builder.subprocess, "run", side_effect=compile_guest):
                return builder.guest_binary(ROOT, self.home / "guest", self.digest,
                                            host_spawner.RECIPE, host_spawner.SOURCES[0])

        first = guest()
        self.assertEqual(guest(), first)
        self.assertEqual(len(compiled), 1)
        receipt = json.loads((first.parent / builder.GUEST_RECEIPT).read_text())
        self.assertEqual(receipt["toolchain"], self.toolchain)
        self.toolchain["packages"]["gcc"] = "4:13.2.0-7ubuntu2"
        self.assertEqual(guest().read_bytes(), b"guest helper with 4:13.2.0-7ubuntu2")
        self.assertEqual(len(compiled), 2)
        # The protected install store is never read or written for a guest.
        self.assertFalse((self.protected / self.digest).exists())

    def test_the_guest_build_uses_the_compiler_store_the_gate_selected(self):
        # A Merge Manager validation names its protected install and shows no
        # account `.rustup`: a validation's full VM job failed with
        # "toolchain '1.99.0-…' is not installed" when rustup took the store
        # from HOME.
        account = self.home / "account"
        stores = {
            "a Merge Manager validation's protected install":
                ({"SEEDDESK_MERGE_TOOLCHAIN_ROOT": str(self.home / "merge-toolchain")},
                 self.home / "merge-toolchain/rustup"),
            "the account's own store": ({}, account / ".rustup"),
        }
        for label, (declared, store) in stores.items():
            compiled = []

            def compile_guest(arguments, **kwargs):
                compiled.append(kwargs["env"])
                atomic_file.write_bytes(Path(arguments[arguments.index("-o") + 1]), b"guest helper")

            builder.toolchain_identity.reset_mock()
            with self.subTest(label), \
                    mock.patch.dict(os.environ, {"SEEDDESK_COMPILER_CACHE": str(self.home / "cache" / label)}), \
                    mock.patch.object(rust_toolchain, "trusted_home", return_value=account), \
                    mock.patch.object(builder.subprocess, "run", side_effect=compile_guest):
                os.environ.pop("SEEDDESK_MERGE_TOOLCHAIN_ROOT", None)
                os.environ.update(declared)
                builder.guest_binary(ROOT, self.home / "guest", self.digest,
                                     host_spawner.RECIPE, host_spawner.SOURCES[0])
                probed = builder.toolchain_identity.call_args.args[1]
                self.assertEqual(len(compiled), 1)
                for environment in (probed, compiled[0]):
                    self.assertEqual(environment["RUSTUP_HOME"], str(store))
                    self.assertEqual(environment["RUSTUP_AUTO_INSTALL"], "0")

    def test_cache_refuses_symlinks_group_writers_and_nonregular_inputs(self):
        result = self.build()
        result.chmod(0o775)
        with self.assertRaisesRegex(OSError, "unsafe root-helper"):
            self.build()
        result.unlink()
        result.symlink_to(self.home / "missing")
        with self.assertRaisesRegex(OSError, "unsafe root-helper"):
            builder.verify(result, self.owner.pw_uid, directory=False)
        result.unlink()
        os.mkfifo(result)
        with self.assertRaisesRegex(OSError, "unsafe root-helper"):
            builder.verify(result, self.owner.pw_uid, directory=False)

    def test_storage_refuses_a_planted_parent_and_applies_private_modes(self):
        self.store.stop()
        layout = seeddesk_locations.RuntimeLocations(self.owner.pw_uid, self.home)
        with mock.patch.object(seeddesk_locations.RuntimeLocations, "for_account", return_value=layout):
            # The infrastructure above the fixture is separately trusted; the
            # test exercises every existing component below its private home.
            original = Path.lstat
            def metadata(path):
                value = original(path)
                if not path.is_relative_to(self.home):
                    return SimpleNamespace(st_mode=value.st_mode, st_uid=self.owner.pw_uid)
                return value
            with mock.patch.object(Path, "lstat", metadata):
                self.assertEqual(builder.storage(self.owner), self.protected)
                self.protected.chmod(0o770)
                with self.assertRaises(OSError):
                    builder.storage(self.owner)
                self.protected.chmod(0o700)
                self.protected.rename(self.protected.with_name("old"))
                self.protected.symlink_to(self.protected.with_name("old"))
                with self.assertRaises(OSError):
                    builder.storage(self.owner)

    def test_guest_fixture_cannot_supply_a_root_install(self):
        claim = packages.Claim("fixture", "install", (), (), native_root=ROOT, guest_spawner=self.home / "guest")
        with mock.patch.object(packages.os, "geteuid", return_value=0):
            with self.assertRaisesRegex(Exception, "guest fixture"):
                packages.payload(claim, host_spawner.EXECUTABLE, "")

    def test_package_uses_the_exact_descriptor_bytes_even_when_the_path_is_replaced(self):
        original = b"verified helper bytes"
        target, _ = self._seed_helper(original, with_lock=True)
        original_inode = target.stat().st_ino
        real_fstat = os.fstat
        def swap_after_metadata(descriptor):
            result = real_fstat(descriptor)
            if result.st_ino != original_inode:
                return result
            replacement = target.with_name("replacement")
            atomic_file.write_bytes(replacement, b"unverified replacement")
            replacement.chmod(0o755)
            os.replace(replacement, target)
            return result
        claim = packages.Claim("fixture", "install", (), (), native_root=ROOT)
        with mock.patch.object(host_spawner, "identity", return_value=self.digest), \
                mock.patch.object(builder.os, "geteuid", return_value=self.owner.pw_uid + 1), \
                mock.patch.object(builder.os, "fstat", side_effect=swap_after_metadata), \
                mock.patch.object(builder.subprocess, "run") as compiler:
            self.assertEqual(packages.payload(claim, host_spawner.EXECUTABLE, ""), original)
            compiler.assert_not_called()
        self.assertEqual(target.read_bytes(), b"unverified replacement")

    def test_binary_descriptor_refuses_links_wrong_owners_modes_and_changed_bytes(self):
        target, receipt = self._seed_helper(b"original")
        for mode in [0o775, 0o757, 0o644]:
            target.chmod(mode)
            with self.assertRaisesRegex(OSError, "binary descriptor"):
                builder.verified_bytes(target, receipt, self.owner.pw_uid, self.digest)
        target.chmod(0o755)
        with self.assertRaisesRegex(OSError, "binary descriptor"):
            builder.verified_bytes(target, receipt, self.owner.pw_uid + 1, self.digest)
        link = target.with_name("hard-link")
        os.link(target, link)
        with self.assertRaisesRegex(OSError, "binary descriptor"):
            builder.verified_bytes(target, receipt, self.owner.pw_uid, self.digest)

        link.unlink()
        atomic_file.write_bytes(target, b"changed")
        target.chmod(0o755)
        with self.assertRaisesRegex(OSError, "receipt"):
            builder.verified_bytes(target, receipt, self.owner.pw_uid, self.digest)
        target.unlink()
        target.symlink_to(receipt)
        with self.assertRaises(OSError):
            builder.verified_bytes(target, receipt, self.owner.pw_uid, self.digest)
        target.unlink()
        os.mkfifo(target)
        with self.assertRaisesRegex(OSError, "binary descriptor"):
            builder.verified_bytes(target, receipt, self.owner.pw_uid, self.digest)

    def test_packaging_holds_the_build_and_reclamation_lock_while_reading(self):
        self._seed_helper(b"complete helper", with_lock=True)
        lock_path = self.protected / "build.lock"
        read = builder.verified_bytes
        def under_lock(*arguments):
            with lock_path.open("r+b") as other:
                self.assertFalse(builder.lock_context.acquire_flock(other.fileno(),
                    mode=builder.lock_context.LockMode.EXCLUSIVE, blocking=False,
                    purpose=builder.lock_context.LockPurpose.DEPENDENCY_COMPILATION))
            return read(*arguments)
        with mock.patch.object(builder.os, "geteuid", return_value=self.owner.pw_uid + 1), \
                mock.patch.object(builder, "verified_bytes", side_effect=under_lock):
            self.assertEqual(self._package_bytes(), b"complete helper")
        with lock_path.open("r+b") as other, builder.lock_context.held_flock(other.fileno(),
                mode=builder.lock_context.LockMode.EXCLUSIVE, blocking=False,
                purpose=builder.lock_context.LockPurpose.DEPENDENCY_COMPILATION) as acquired:
            self.assertTrue(acquired)

    def test_reclamation_keeps_current_and_one_rollback_and_never_follows_links(self):
        entries = [hashlib.sha256(str(index).encode()).hexdigest() for index in range(4)]
        outside = self.home / "outside"
        outside.mkdir()
        atomic_file.write_bytes(outside / "kept", b"personal")
        compilers = self.protected / "rustup/toolchains"
        compilers.mkdir(parents=True)
        for index, digest in enumerate(entries):
            (self.protected / digest).mkdir()
            atomic_file.write_bytes(self.protected / digest / "binary", b"build")
            toolchain = f"1.{index}.0-x86_64-unknown-linux-gnu"
            (compilers / toolchain / "bin").mkdir(parents=True)
            atomic_file.write_bytes(compilers / toolchain / "bin/rustc", b"compiler")
            (self.protected / digest / "alias").symlink_to(outside)
            builder.reclaim(self.protected, digest, toolchain)
        self.assertEqual({path.name for path in self.protected.iterdir() if len(path.name) == 64}, set(entries[-2:]))
        self.assertEqual({path.name for path in compilers.iterdir()}, {"1.2.0-x86_64-unknown-linux-gnu", "1.3.0-x86_64-unknown-linux-gnu"})
        self.assertEqual((outside / "kept").read_bytes(), b"personal")
        # A repeated cache hit must keep the same rollback predecessor.
        builder.reclaim(self.protected, entries[-1], "1.3.0-x86_64-unknown-linux-gnu")
        self.assertTrue((self.protected / entries[-2]).is_dir())

    def test_reclamation_budget_defers_old_entries_and_does_not_refuse_the_build(self):
        current, old = self.digest, "f" * 64
        (self.protected / current).mkdir()
        (self.protected / old / "nested").mkdir(parents=True)
        for index in range(5):
            atomic_file.write_bytes(self.protected / old / "nested" / str(index), b"old")
        toolchain = "1.99.0-x86_64-unknown-linux-gnu"
        with mock.patch.object(builder, "RECLAIM_ENTRIES", 2):
            builder.reclaim(self.protected, current, toolchain)
        self.assertFalse((self.protected / old).exists())
        self.assertTrue((self.protected / (".reclaim-" + old)).is_dir())
        builder.reclaim(self.protected, current, toolchain)
        self.assertFalse((self.protected / old).exists())
        self.assertFalse((self.protected / (".reclaim-" + old)).exists())
        with mock.patch.object(builder, "reclaim", side_effect=OSError("cleanup unavailable")), \
                contextlib.redirect_stderr(io.StringIO()) as messages:
            builder.reclaim_after_build(self.protected, current, toolchain)
        self.assertIn("kept the root-helper build", messages.getvalue())

    def test_reclamation_bounds_each_store_listing(self):
        obsolete = [hashlib.sha256(f"old-{index}".encode()).hexdigest() for index in range(4)]
        for digest in [self.digest, *obsolete]:
            (self.protected / digest).mkdir()
        with mock.patch.object(builder, "RECLAIM_SCAN", 2):
            builder.reclaim(self.protected, self.digest, "1.99.0-x86_64-unknown-linux-gnu")
        self.assertGreaterEqual(sum((self.protected / digest).exists() for digest in obsolete), 2)
        self.assertTrue((self.protected / self.digest).is_dir())
        builder.reclaim(self.protected, self.digest, "1.99.0-x86_64-unknown-linux-gnu")
        self.assertFalse(any((self.protected / digest).exists() for digest in obsolete))

    def test_first_reclamation_preserves_a_preexisting_complete_rollback_build(self):
        previous = "e" * 64
        older = "d" * 64
        prev_tc = {"rustc": "rustc 1.98.0 (previous commit)\nhost: x86_64-unknown-linux-gnu"}
        for digest, timestamp in [(older, 10), (previous, 20)]:
            target, _ = self._seed_helper(b"previous complete build", digest=digest, dir_mode=None, mode=None, toolchain=prev_tc)
            os.utime(target, ns=(timestamp, timestamp))
        compilers = self.protected / "rustup/toolchains"
        for name in ["1.98.0-x86_64-unknown-linux-gnu", "1.99.0-x86_64-unknown-linux-gnu"]:
            (compilers / name).mkdir(parents=True)
        (self.protected / self.digest).mkdir()
        builder.reclaim(self.protected, self.digest, "1.99.0-x86_64-unknown-linux-gnu")
        self.assertTrue((self.protected / previous).is_dir())
        self.assertFalse((self.protected / older).exists())
        self.assertEqual(len(list(compilers.iterdir())), 2)

    def test_crash_between_build_and_retention_leaves_complete_inputs_for_the_next_install(self):
        previous = "e" * 64
        prev_tc = {"rustc": "rustc 1.98.0 (previous commit)\nhost: x86_64-unknown-linux-gnu"}
        target, _ = self._seed_helper(b"previous build", digest=previous, dir_mode=None, toolchain=prev_tc)
        old_compiler = self.protected / "rustup/toolchains/1.98.0-x86_64-unknown-linux-gnu"
        old_compiler.mkdir(parents=True)
        publish = builder.atomic_file.write_text
        def crash_before_retention(path, text):
            if Path(path).name == builder.RETAINED:
                raise RuntimeError("simulated process crash")
            return publish(path, text)
        with mock.patch.object(builder.atomic_file, "write_text", side_effect=crash_before_retention):
            with self.assertRaisesRegex(RuntimeError, "simulated process crash"):
                self.build()
        self.assertFalse((self.protected / builder.RETAINED).exists())
        self.assertEqual(target.read_bytes(), b"previous build")
        self.assertTrue(old_compiler.is_dir())
        self.assertEqual(self.build().read_bytes(), b"trusted compiled helper")
        retained = json.loads((self.protected / builder.RETAINED).read_text())
        self.assertEqual(retained["current"]["source"], self.digest)
        self.assertEqual(retained["previous"]["source"], previous)
        before = len(self.calls)
        with mock.patch.object(builder.subprocess, "run", side_effect=self.run_builder):
            self.assertEqual(self._package_bytes(), b"trusted compiled helper")
        self.assertEqual(len(self.calls), before, "a complete build must survive the crash without recompilation")

    def test_a_crash_during_cleanup_never_reuses_a_half_removed_build(self):
        oldest = self.digest
        self.build()
        self.digest = "e" * 64
        self.build()
        self.digest = "d" * 64
        unlink = builder.os.unlink
        def crash_after_unlink(path, *arguments, **keywords):
            result = unlink(path, *arguments, **keywords)
            if path == "seeddesk-spawner" and "dir_fd" in keywords:
                raise RuntimeError("simulated cleanup crash")
            return result
        with mock.patch.object(builder.os, "unlink", side_effect=crash_after_unlink):
            with self.assertRaisesRegex(RuntimeError, "simulated cleanup crash"):
                self.build()
        self.assertFalse((self.protected / oldest).exists())
        self.assertTrue((self.protected / (".reclaim-" + oldest)).is_dir())
        self.assertFalse((self.protected / oldest / "seeddesk-spawner").exists())
        self.digest = oldest
        before = len(self.calls)
        self.assertEqual(self.build().read_bytes(), b"trusted compiled helper")
        self.assertEqual(len(self.calls), before + 1, "an interrupted cleanup must cause a rebuild")

    def test_a_partly_removed_toolchain_is_installed_again_before_use(self):
        name = "1.98.0-" + builder.native_host()
        old = self.protected / "rustup/toolchains" / name
        (old / "bin").mkdir(parents=True)
        atomic_file.write_bytes(old / "bin/rustc", b"old compiler")
        (old / "lib").mkdir()
        atomic_file.write_bytes(old / "lib/standard-library", b"old library")
        with mock.patch.object(builder, "RECLAIM_ENTRIES", 2):
            builder.reclaim(self.protected, self.digest, "1.99.0-" + builder.native_host())
        self.assertFalse(old.exists())
        self.assertTrue(old.with_name(".reclaim-" + name).is_dir())
        with mock.patch.object(builder, "version", return_value="1.98.0"):
            self.assertEqual(self.build().read_bytes(), b"trusted compiled helper")
        self.assertIn("install", self.calls[0][0])
        self.assertEqual((old / "bin/rustc").read_bytes(), b"protected compiler")

    def test_spawner_sources_match_every_compiled_module_of_main(self):
        import re

        def compiled_modules(entry: Path) -> set[str]:
            found = {entry.relative_to(ROOT).as_posix()}
            queue = [entry]
            mod_decl = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;")
            path_attr = re.compile(r'^\s*#\[path\s*=\s*"([^"]+)"\]')
            while queue:
                current = queue.pop()
                lines = current.read_text(encoding="utf-8").splitlines()
                pending_path = None
                cfg_test = False
                for line in lines:
                    stripped = line.strip()
                    if not stripped or stripped.startswith("//"):
                        continue
                    if stripped.startswith("#[cfg(test)]"):
                        cfg_test = True
                        continue
                    match_path = path_attr.match(line)
                    if match_path is not None:
                        pending_path = match_path.group(1)
                        continue
                    if stripped.startswith("#["):
                        continue
                    match_mod = mod_decl.match(line)
                    if match_mod is not None:
                        if not cfg_test:
                            if pending_path is not None:
                                target = (current.parent / pending_path).resolve()
                            else:
                                name = match_mod.group(1)
                                target = (current.parent / f"{name}.rs").resolve()
                                if not target.is_file():
                                    target = (current.parent / name / "mod.rs").resolve()
                            rel = target.relative_to(ROOT.resolve()).as_posix()
                            if rel not in found:
                                found.add(rel)
                                queue.append(target)
                    pending_path = None
                    cfg_test = False
            return found

        expected = compiled_modules(ROOT / "root/spawner/main.rs")
        for _crate, library in host_spawner.LIBRARIES:
            expected |= compiled_modules(ROOT / library)
        self.assertEqual(set(host_spawner.SOURCES), expected)
        self.assertEqual(len(host_spawner.SOURCES), len(set(host_spawner.SOURCES)))

    def test_the_spawner_links_exactly_the_libraries_its_manifest_names(self):
        import tomllib

        manifest = tomllib.loads((ROOT / "root/spawner/Cargo.toml").read_text(encoding="utf-8"))
        named = set()
        for package, specification in manifest.get("dependencies", {}).items():
            self.assertIsInstance(specification, dict, f"{package} must be a path package")
            self.assertEqual(set(specification), {"path"}, f"{package} must be a path package")
            library = (Path("root/spawner") / specification["path"] / "src/lib.rs").as_posix()
            library = os.path.normpath(library)
            library_manifest = tomllib.loads((ROOT / os.path.dirname(os.path.dirname(library))
                                             / "Cargo.toml").read_text(encoding="utf-8"))
            self.assertEqual(library_manifest["package"]["edition"], "2024",
                             f"{package} compiles with the spawner's recipe")
            self.assertFalse(library_manifest.get("dependencies"),
                             f"{package} may depend on nothing but the standard library")
            named.add((package.replace("-", "_"), library))
        self.assertEqual(set(host_spawner.LIBRARIES), named)

    def test_each_library_is_compiled_first_and_named_to_the_executable(self):
        libraries = (("first_support", "root/first/lib.rs"), ("second_support", "root/second/lib.rs"))
        with mock.patch.object(builder.subprocess, "run", side_effect=self.run_builder):
            target = builder.binary(ROOT, self.digest, host_spawner.RECIPE, host_spawner.SOURCES[0], libraries)
        self.assertEqual(target.read_bytes(), b"trusted compiled helper")
        compilations = [arguments for arguments, _ in self.calls if "rustc" in arguments and "-vV" not in arguments]
        self.assertEqual(len(compilations), 3)
        compiled = []
        for (crate, library), arguments in zip(libraries, compilations):
            self.assertIn("--crate-type=rlib", arguments)
            self.assertIn(f"--crate-name={crate}", arguments)
            self.assertIn(str(ROOT / library), arguments)
            for part in host_spawner.RECIPE:
                self.assertIn(part, arguments)
            compiled.append(arguments[arguments.index("-o") + 1])
        executable = compilations[2]
        self.assertEqual([part for part in executable if part.startswith("--extern=")],
                         [f"--extern={crate}={path}" for (crate, _), path in zip(libraries, compiled)])
        self.assertIn(str(ROOT / host_spawner.SOURCES[0]), executable)
        self.assertFalse(any(Path(path).exists() for path in compiled), "the libraries are private to one build")

    def test_census_shared_library_uses_protected_store_without_pruning_spawner_or_toolchain(self):
        import tomllib

        manifest = tomllib.loads((ROOT / "root/census/Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(manifest["package"]["edition"], "2024")
        self.assertFalse(manifest.get("dependencies"), "census cdylib must depend only on std")

        # Seed a spawner build and toolchain first, then build two census versions and confirm
        # census stores inside protected/census/<digest>/privileged-census.so without pruning spawner.
        spawner_digest = hashlib.sha256(b"spawner-v1").hexdigest()
        spawner_target, _ = self._seed_helper(b"spawner bytes", digest=spawner_digest)
        old_toolchain = self.protected / "rustup/toolchains" / "1.90.0-x86_64-unknown-linux-gnu"
        old_toolchain.mkdir(parents=True)
        atomic_file.write_bytes(old_toolchain / "marker", b"keep-until-spawner-reclaims")

        digests = [hashlib.sha256(f"census-{i}".encode()).hexdigest() for i in range(3)]
        with mock.patch.object(builder.subprocess, "run", side_effect=self.run_builder):
            paths = [
                builder.binary(
                    ROOT, digest, host_privileged_service.CENSUS_RECIPE,
                    host_privileged_service.CENSUS_SOURCES[0],
                    artifact=host_privileged_service.CENSUS_ARTIFACT,
                    subdirectory=host_privileged_service.CENSUS_SUBDIRECTORY,
                )
                for digest in digests
            ]
        self.assertEqual(paths[-1], self.protected / "census" / digests[-1] / "privileged-census.so")
        self.assertEqual(paths[-1].read_bytes(), b"trusted compiled helper")
        # Oldest census build was reclaimed while spawner build and toolchain stayed untouched.
        self.assertFalse((self.protected / "census" / digests[0]).exists())
        self.assertTrue((self.protected / "census" / digests[1]).exists())
        self.assertTrue((self.protected / "census" / digests[2]).exists())
        self.assertTrue(spawner_target.exists())
        self.assertTrue(old_toolchain.exists())

        # Guest census override feeds payload() for account callers and refuses root.
        guest_file = self.home / "guest-census.so"
        atomic_file.write_bytes(guest_file, b"guest census bytes")
        claim = packages.Claim("fixture", "install", (), (), native_root=ROOT, guest_census=guest_file)
        with mock.patch.object(packages.os, "geteuid", return_value=1000):
            self.assertEqual(packages.payload(claim, host_privileged_service.CENSUS_LIBRARY, ""), b"guest census bytes")
        with mock.patch.object(packages.os, "geteuid", return_value=0):
            with self.assertRaises(packages.host_requirements.RequirementsError):
                packages.payload(claim, host_privileged_service.CENSUS_LIBRARY, "")
