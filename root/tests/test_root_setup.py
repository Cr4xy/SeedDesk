"""The isolated sudo recipes against recording account/host boundaries."""

from contextlib import ExitStack, contextmanager, nullcontext
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import types
from types import SimpleNamespace
import unittest
from unittest import mock
from unittest.mock import Mock, call, patch

from root_test_fixture import ROOT, completed, load_module, patch_work_status

import atomic_file

CHECKOUT = Path("/home/fixture-account/SeedDesk")
_original_path = sys.path[:]
_tooling_lock_context = load_module("root_setup_tooling_locks", ROOT / "root/scripts/lock_context.py")
sys.modules.pop("lock_context", None)
sys.path.insert(0, str(ROOT / "root/setup"))
import entry
import publication
setup = load_module("root_setup_main", ROOT / "root/setup/main.py", register=False)
sys.path[:] = _original_path
sys.modules["lock_context"] = _tooling_lock_context
device_groups = setup.device_groups




class DeviceGroupSetupTests(unittest.TestCase):
    """Root setup's durable audio/render membership and its v1 record."""

    def setUp(self):
        self.record = {"version": 1, "entries": []}
        self.memberships = {"audio"}
        self.published = []
        self.commands = []
        self.failure = False
        self.local_membership = device_groups.local_membership
        self.addCleanup(mock.patch.stopall)
        mock.patch.object(device_groups, "local_membership").start()
        mock.patch.object(device_groups, "load", side_effect=lambda path: json.loads(json.dumps(self.record))).start()
        def save(path, record):
            device_groups.validate(record)
            self.record = json.loads(json.dumps(record))
            self.published.append(json.loads(json.dumps(record)))
        mock.patch.object(device_groups, "save", side_effect=save).start()
        mock.patch.object(device_groups.pwd, "getpwnam", return_value=SimpleNamespace(pw_uid=1000, pw_gid=1000)).start()
        mock.patch.object(device_groups.grp, "getgrnam", side_effect=lambda name: SimpleNamespace(gr_gid={"audio": 29, "render": 107}[name])).start()
        mock.patch.object(device_groups, "missing", side_effect=lambda user: tuple(g for g in device_groups.GROUPS if g not in self.memberships)).start()
        def run(args, **kwargs):
            self.commands.append(args)
            # The durable uncertainty marker must precede the account write.
            if self.record["entries"]:
                self.assertEqual(self.record["entries"][-1]["state"], "pending")
            if self.failure:
                raise subprocess.CalledProcessError(1, args)
            self.memberships.add(args[-1])
        mock.patch.object(device_groups.subprocess, "run", side_effect=run).start()
        mock.patch.object(device_groups.Path, "read_text", return_value="fixture-boot\n").start()
        mock.patch("sys.stdout", new_callable=io.StringIO).start()

    def test_preexisting_membership_is_never_claimed_and_repeat_setup_is_read_only(self):
        self.assertTrue(device_groups.setup("fixture"))
        self.assertEqual(self.commands, [[device_groups.GPASSWD, "--add", "fixture", "--", "render"]])
        self.assertEqual([e["group"] for e in self.record["entries"]], ["render"])
        self.assertEqual([r["entries"][0]["state"] for r in self.published], ["pending", "complete"])
        self.assertTrue(device_groups.setup("fixture"))
        self.assertEqual(len(self.commands), 1)
        self.assertEqual(len(self.published), 2)

    def test_existing_groups_without_a_same_boot_record_need_no_reboot(self):
        self.memberships.add("render")
        self.assertFalse(device_groups.setup("fixture"))
        self.assertEqual(self.commands, [])
        self.assertEqual(self.published, [])

    def test_same_boot_additions_require_reboot_even_without_another_group_change(self):
        self.memberships.add("render")
        for state in ("pending", "complete"):
            self.record["entries"] = [dict(user="fixture", uid=1000, group="render", gid=107,
                                           state=state, boot_id="fixture-boot")]
            self.assertTrue(device_groups.setup("fixture"))
        self.assertEqual(self.commands, [])
        self.assertEqual(self.published, [])

    def test_interrupted_addition_is_not_reclassified_when_membership_exists(self):
        self.record["entries"] = [dict(user="fixture", uid=1000, group="render", gid=107, state="pending", boot_id="old-boot")]
        self.memberships.add("render")
        # Membership from an earlier boot needs no further reboot.
        self.assertFalse(device_groups.setup("fixture"))
        self.assertEqual(self.record["entries"][0]["state"], "pending")
        self.assertEqual(self.commands, [])
        self.assertEqual(self.published, [])

    def test_failed_account_write_leaves_only_uncertain_provenance(self):
        self.failure = True
        with self.assertRaises(subprocess.CalledProcessError):
            device_groups.setup("fixture")
        self.assertEqual(self.record["entries"][0]["state"], "pending")
        self.assertNotIn("render", self.memberships)

    def test_absent_interrupted_membership_can_be_added_with_fresh_provenance(self):
        self.record["entries"] = [dict(user="fixture", uid=1000, group="render", gid=107, state="pending", boot_id="old-boot")]
        device_groups.setup("fixture")
        self.assertEqual(len(self.record["entries"]), 1)
        self.assertEqual(self.record["entries"][0]["state"], "complete")
        self.assertEqual(self.record["entries"][0]["boot_id"], "fixture-boot")

    def test_damaged_record_is_kept_and_additions_are_not_claimed(self):
        with mock.patch.object(device_groups, "load", side_effect=ValueError("damaged")):
            device_groups.setup("fixture")
        self.assertIn("render", self.memberships)
        self.assertEqual(self.published, [])
        self.assertEqual(self.record["entries"], [])

    def test_record_write_failures_do_not_block_access_or_create_removal_proof(self):
        for when in ("pending", "complete"):
            self.record = {"version": 1, "entries": []}
            self.memberships = {"audio"}
            original = device_groups.save
            def save(path, record):
                if record["entries"][-1]["state"] == when:
                    raise OSError("read-only record directory")
                original(path, record)
            with mock.patch.object(device_groups, "save", side_effect=save):
                device_groups.setup("fixture")
            self.assertIn("render", self.memberships)
            self.assertTrue(not self.record["entries"] or self.record["entries"][0]["state"] == "pending")

    def test_missing_groups_and_directory_membership_name_working_repairs(self):
        with mock.patch.object(device_groups.grp, "getgrnam", side_effect=KeyError("render")):
            with self.assertRaisesRegex(ValueError, "sudo groupadd --system render"):
                device_groups.host_group("render")
        local_passwd = "fixture:x:1000:1000:Fixture:/home/fixture:/bin/sh\n"
        for passwd, groups in (("", "render:x:107:\n"), (local_passwd, ""),
                               (local_passwd, "render:x:999:\n")):
            with mock.patch.object(device_groups.Path, "read_text", side_effect=[passwd, groups]):
                with self.assertRaisesRegex(ValueError, "directory.*id -G fixture.*reboot"):
                    self.local_membership("fixture", 1000, "render", 107)
        with mock.patch.object(device_groups.Path, "read_text", side_effect=[local_passwd, "render:x:107:\n"]):
            self.local_membership("fixture", 1000, "render", 107)

    def test_unknown_provenance_and_duplicate_identity_are_refused(self):
        with self.assertRaises(ValueError):
            device_groups.validate({"version": 2, "entries": []})
        entry = dict(user="fixture", uid=1000, group="render", gid=107, state="complete", boot_id="boot")
        with self.assertRaises(ValueError):
            device_groups.validate({"version": 1, "entries": [entry, entry]})
        with self.assertRaises(ValueError):
            device_groups.validate({"version": 1, "entries": [dict(entry, state="created")]})

class RootSetupTests(unittest.TestCase):
    @staticmethod
    def _account(name="fixture-account", uid=1000, **extra):
        return types.SimpleNamespace(pw_name=name, pw_uid=uid, **extra)

    @staticmethod
    def _options(**overrides):
        defaults = dict(fast=True, apply_hardware_fixes=False, install_only=False, report_reboot=True, root=CHECKOUT)
        defaults.update(overrides)
        return types.SimpleNamespace(**defaults)

    _UNSET = object()

    @classmethod
    def _patch(cls, stack, target, attr, value=_UNSET, *, side_effect=_UNSET):
        if side_effect is not cls._UNSET:
            return stack.enter_context(patch.object(target, attr, side_effect=side_effect))
        if value is not cls._UNSET:
            return stack.enter_context(patch.object(target, attr, return_value=value))
        return stack.enter_context(patch.object(target, attr))

    @classmethod
    def _enter_locks(cls, stack, *, operation_lock_side_effect=_UNSET):
        cls._patch(stack, setup, "operation_lock", nullcontext(Mock()), side_effect=operation_lock_side_effect)
        stack.enter_context(patch.object(setup.lock_context, "held_flock", return_value=nullcontext()))
        stack.enter_context(patch.object(setup.lock_context, "publish_exclusive_context"))

    @contextmanager
    def _launch_mode_patches(self, *, exists=True, lexists=_UNSET, fixed_result=_UNSET, fixed_side_effect=_UNSET):
        with ExitStack() as stack:
            stack.enter_context(patch.object(setup.fresh, "exists", return_value=exists))
            stack.enter_context(patch.object(setup.publication, "directory", return_value=999))
            stack.enter_context(patch.object(setup.os, "close"))
            if lexists is not self._UNSET:
                stack.enter_context(patch.object(setup.os.path, "lexists", return_value=lexists))
            fixed = self._patch(stack, setup, "fixed", fixed_result, side_effect=fixed_side_effect)
            yield stack, fixed

    @contextmanager
    def _setup_run_harness(
        self,
        root: Path,
        *,
        launch_mode="account",
        launch_mode_side_effect=_UNSET,
        request=_UNSET,
        request_side_effect=_UNSET,
        apply_prepared=(False, ""),
        apply_prepared_side_effect=_UNSET,
        fixed=_UNSET,
        fixed_side_effect=_UNSET,
        profiles=("dpkg", []),
        anchor_writes=True,
        pending_path=None,
        checkout_records=None,
        write_side_effect=_UNSET,
        remove_side_effect=_UNSET,
        noop_remove: bool = False,
        patch_fresh_exists=False,
        with_locks=True,
    ):
        original_write, original_remove, original_exists = publication.write, publication.remove, setup.fresh.exists
        uid = os.geteuid()
        def_write = lambda p, d, m: original_write((root / str(p).lstrip("/")) if anchor_writes else p, d, m, owner=uid, anchor=root)
        def_remove = lambda p: original_remove((root / str(p).lstrip("/")) if anchor_writes else p, owner=uid, anchor=root)
        with ExitStack() as stack:
            if pending_path is not None:
                stack.enter_context(patch.object(setup, "SETUP_PENDING", str(pending_path)))
            if checkout_records is not None:
                stack.enter_context(patch.object(setup, "CHECKOUT_RECORDS", str(checkout_records)))
            self._patch(stack, setup, "launch_mode", launch_mode, side_effect=launch_mode_side_effect)
            if patch_fresh_exists:
                stack.enter_context(patch.object(setup.fresh, "exists", side_effect=lambda a: original_exists(a, root=root, owner=uid)))
            write_mock = stack.enter_context(patch.object(
                setup.publication, "write", side_effect=def_write if write_side_effect is self._UNSET else write_side_effect
            ))
            if noop_remove:
                remove_mock = stack.enter_context(patch.object(setup.publication, "remove"))
            else:
                remove_mock = stack.enter_context(patch.object(
                    setup.publication, "remove", side_effect=def_remove if remove_side_effect is self._UNSET else remove_side_effect
                ))
            req_mock = self._patch(stack, setup, "request", request, side_effect=request_side_effect)
            stack.enter_context(patch.object(setup.profiles, "load", return_value=profiles))
            ap_mock = self._patch(stack, setup, "apply_prepared", apply_prepared, side_effect=apply_prepared_side_effect)
            fixed_default = types.SimpleNamespace(returncode=0) if fixed is self._UNSET else fixed
            fixed_mock = self._patch(stack, setup, "fixed", fixed_default, side_effect=fixed_side_effect)
            if with_locks:
                self._enter_locks(stack)
            stdout = stack.enter_context(patch("sys.stdout", io.StringIO()))
            stderr = stack.enter_context(patch("sys.stderr", io.StringIO()))
            yield SimpleNamespace(stack=stack, fixed=fixed_mock, request=req_mock, apply_prepared=ap_mock,
                                  write=write_mock, remove=remove_mock, stdout=stdout, stderr=stderr)

    @contextmanager
    def _apply_prepared_harness(
        self,
        temporary: str,
        *,
        backend: str = "dpkg",
        profiles=None,
        request=_UNSET,
        request_side_effect=_UNSET,
        receive=(),
        receive_side_effect=_UNSET,
        publish_executable_side_effect=_UNSET,
        fixed=_UNSET,
        fixed_side_effect=_UNSET,
        verify_owned_payload_side_effect=_UNSET,
        patch_verify_payload: bool = False,
        install_directory_side_effect=_UNSET,
        operation_lock_side_effect=_UNSET,
        groups_return=False,
        with_maintenance: bool = True,
        patch_launch_mode: bool = True,
        with_packages: bool = True,
        with_transaction: bool = True,
        with_stderr: bool = False,
    ):
        with ExitStack() as stack:
            req_default = {"targets": []} if request is self._UNSET else request
            self._patch(stack, setup, "request", req_default, side_effect=request_side_effect)
            self._patch(stack, setup.artifact_transfer, "receive", receive, side_effect=receive_side_effect)
            stack.enter_context(patch.object(setup.tempfile, "TemporaryDirectory", return_value=nullcontext(temporary)))
            pub_mock = None
            if with_maintenance:
                pub_mock = self._patch(stack, setup.publication, "publish_executable", side_effect=publish_executable_side_effect)
                stack.enter_context(patch.object(setup.publication, "write"))
                stack.enter_context(patch.object(setup, "maintenance_digest", return_value="digest"))
                if patch_launch_mode:
                    stack.enter_context(patch.object(setup, "launch_mode", return_value="account"))
                fixed_default = completed() if fixed is self._UNSET else fixed
                self._patch(stack, setup, "fixed", fixed_default, side_effect=fixed_side_effect)
            self._enter_locks(stack, operation_lock_side_effect=operation_lock_side_effect)
            groups_mock = None
            if with_packages:
                stack.enter_context(patch.object(setup.providers, "apply"))
                stack.enter_context(patch.object(setup.profiles, "load", return_value=(backend, []) if profiles is None else profiles))
                be = setup.package_transactions.BACKENDS[backend]
                stack.enter_context(patch.object(be, "bootstrap_native", return_value=False))
                self._patch(stack, be, "install_directory", side_effect=install_directory_side_effect)
                if patch_verify_payload or verify_owned_payload_side_effect is not self._UNSET:
                    self._patch(stack, setup, "verify_owned_payload", side_effect=verify_owned_payload_side_effect)
                if with_transaction:
                    stack.enter_context(patch.object(setup.dependency_provenance, "transaction", return_value=nullcontext()))
                groups_mock = stack.enter_context(patch.object(setup.device_groups, "setup", return_value=groups_return))
            stderr = stack.enter_context(patch("sys.stderr", io.StringIO())) if with_stderr else None
            yield SimpleNamespace(stack=stack, publish=pub_mock, groups=groups_mock, stderr=stderr)

    @contextmanager
    def _operation_lock_env(self, *, installed_account=None):
        provenance = setup.dependency_provenance
        with tempfile.TemporaryDirectory() as temporary, \
                patch.object(provenance, "installed_account", return_value=installed_account), \
                patch.object(provenance.os, "fstat", side_effect=self.root_parent_stat):
            yield provenance, Path(temporary)

    def test_initial_launch_closes_setup_channel_and_releases_lock_before_account_run(self):
        import root_setup_account as worker
        import socket
        events = []
        descriptors = []
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            left, right = socket.socketpair()
            try:
                arguments = ["account-setup", "--root", str(root), "--channel", str(left.detach()), "--fast"]
                def bootstrap(_root, channel):
                    descriptors.append(int(arguments[4]))
                def release(fd):
                    descriptors.append(fd)
                    events.append("released")
                def run(command, **fields):
                    self.assertNotEqual(os.geteuid(), 0)
                    self.assertNotIn("SEEDDESK_CANONICAL_OPERATION_LOCK_HELD", os.environ)
                    self.assertEqual(command, [str(root / "scripts/run.sh"), "--fast"])
                    # The launch names the person's command in its refusals.
                    self.assertEqual(os.environ["SEEDDESK_INVOKED_AS"], "sudo make run-fast")
                    self.assertEqual(fields["cwd"], root)
                    self.assertTrue(fields["close_fds"])
                    self.assertEqual(events, ["released"])
                    for fd in descriptors:
                        with self.assertRaises(OSError):
                            os.fstat(fd)
                    events.append("account-launch")
                    return subprocess.CompletedProcess(command, 17)
                with patch.object(sys, "argv", arguments), \
                        patch.object(worker.subprocess, "check_output", return_value=str(root / "common")), \
                        patch.object(worker, "bootstrap", side_effect=bootstrap), \
                        patch.object(worker, "serve", return_value=True) as serve, \
                        patch.object(worker.account_locks, "acquire_flock", return_value=True), \
                        patch.object(worker.account_locks, "publish_exclusive_context"), \
                        patch.object(worker.account_locks, "release_flock", side_effect=release), \
                        patch.object(worker.subprocess, "run", side_effect=run), \
                        patch.dict(os.environ):
                    self.assertEqual(worker.main(), 17)
                self.assertEqual(events, ["released", "account-launch"])
                # sudo make run-fast installs the development claim as sudo make run does.
                self.assertEqual(serve.call_args.args[1], "development")
            finally:
                left.close()
                right.close()
        with patch.object(worker.os, "geteuid", return_value=0), \
                patch.object(worker.subprocess, "run", side_effect=AssertionError("no root launcher")), \
                self.assertRaisesRegex(ValueError, "never run as root"):
            worker.launch_account(Path("unused"), True)

    def test_missing_record_guidance_is_shared_by_status_console_and_setup(self):
        import root_work_status
        console = load_module("missing_record_console", ROOT / "root/package/console/console-login", register=False)
        with patch.object(root_work_status, "installed_query", return_value=completed(b"missing\n", b"")):
            self.assertFalse(root_work_status.account_selected())
        for reply in (b"legacy\n", b"legacy-rollback\n"):
            with self.subTest(reply=reply), \
                    patch.object(root_work_status, "installed_query", return_value=completed(reply, b"")), \
                    self.assertRaisesRegex(ValueError, "could not verify") as unverified:
                root_work_status.account_selected()
            self.assertIn(root_work_status.MODE_REPAIR, str(unverified.exception))
        with patch_work_status(root_work_status, selected=False, installed_query=completed(b"", b"")):
            answer = root_work_status.status(Path("unused"), "install")
        self.assertTrue(answer.due)
        self.assertFalse(answer.selected)
        self.assertEqual(answer.reason, console.MISSING_RECORD_GUIDANCE)
        with patch.object(console.subprocess, "run", return_value=completed(b"missing\n", b"")), \
                self.assertRaises(ValueError) as refused:
            console.account_mode()
        self.assertEqual(str(refused.exception), answer.reason)
        with self._launch_mode_patches(exists=False, fixed_side_effect=AssertionError("no reader needed for verified absence")):
            self.assertEqual(setup.launch_mode(), "missing")

    def test_freshness_counts_any_launch_record_leaf_and_refuses_unprotected_ancestry(self):
        fresh = setup.fresh
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.assertFalse(fresh.exists(fresh.MODE, root=root, owner=os.geteuid()))
            leaf = root / fresh.MODE.lstrip("/")
            leaf.parent.mkdir(parents=True)
            self.assertFalse(fresh.exists(fresh.MODE, root=root, owner=os.geteuid()))
            # A dangling link is still a record, never absence.
            leaf.symlink_to(root / "absent")
            self.assertTrue(fresh.exists(fresh.MODE, root=root, owner=os.geteuid()))
            leaf.unlink()
            private = root / "var/lib/seeddesk"
            private.chmod(0o777)
            with self.assertRaisesRegex(ValueError, "ancestry"):
                fresh.exists(fresh.MODE, root=root, owner=os.geteuid())
            private.chmod(0o755)
            (root / "var/lib").rename(root / "saved")
            (root / "var/lib").symlink_to(root / "saved")
            with self.assertRaises(OSError):
                fresh.exists(fresh.MODE, root=root, owner=os.geteuid())

    def test_camera_folders_are_made_as_the_account_and_existing_ones_are_left_alone(self):
        import root_setup_account as worker
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            # A fresh account may not even have ~/.config or ~/.local/share.
            # Every folder made takes its exact mode, even under a shell's
            # group-writable file mask; the private placeholders come first, so
            # the homes made for them are private too.
            previous = os.umask(0o002)
            try:
                self.assertTrue(worker.prepare_camera_folders(home))
            finally:
                os.umask(previous)
            for relative, mode in worker.CAMERA_FOLDERS:
                folder = home / relative
                self.assertTrue(folder.is_dir(), relative)
                self.assertEqual(list(folder.iterdir()), [], relative)
                self.assertEqual(stat.S_IMODE(folder.stat().st_mode), mode, relative)
            for made in (".config", ".local", ".local/share"):
                self.assertEqual(stat.S_IMODE((home / made).stat().st_mode), 0o700, made)
            self.assertEqual(stat.S_IMODE((home / ".local/share/flatpak").stat().st_mode), 0o755)
            self.assertEqual({relative for relative, _ in worker.CAMERA_FOLDERS},
                             {".config/wireplumber", ".local/share/wireplumber", ".config/pipewire",
                              ".local/share/flatpak/db", ".local/share/icons"})

        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            # The person's own media policy stays, with its contents and mode:
            # Camera's check goes on refusing it as an override.
            override = home / ".config/wireplumber/wireplumber.conf.d"
            override.mkdir(parents=True)
            atomic_file.write_bytes(override / "51-mine.conf", b"mine")
            (home / ".config/wireplumber").chmod(0o755)
            before = (home / ".config/wireplumber").stat()
            # Something that is not a folder blocks one path; the rest are still made.
            (home / ".local/share").mkdir(parents=True)
            atomic_file.write_bytes(home / ".local/share/icons", b"")
            stderr = io.StringIO()
            with patch("sys.stderr", stderr):
                self.assertFalse(worker.prepare_camera_folders(home))
            self.assertIn(str(home / ".local/share/icons"), stderr.getvalue())
            self.assertIn("log out and log back in one more time", stderr.getvalue())
            after = (home / ".config/wireplumber").stat()
            self.assertEqual((after.st_ino, after.st_mtime_ns, stat.S_IMODE(after.st_mode)),
                             (before.st_ino, before.st_mtime_ns, 0o755))
            self.assertEqual((override / "51-mine.conf").read_bytes(), b"mine")
            self.assertTrue((home / ".local/share/icons").is_file())
            for relative in (".local/share/wireplumber", ".config/pipewire", ".local/share/flatpak/db"):
                self.assertTrue((home / relative).is_dir(), relative)

        with patch.object(worker.os, "geteuid", return_value=0), \
                patch.object(worker.os, "makedirs", side_effect=AssertionError("no folder as root")), \
                self.assertRaisesRegex(ValueError, "never by root"):
            worker.prepare_camera_folders(Path("unused"))

    def test_finish_makes_camera_folders_only_when_root_asks(self):
        import root_setup_account as worker
        for requested in (True, False):
            with self.subTest(requested=requested):
                replies = []
                requests = iter([dict(operation="finish", launch=True, camera_folders=requested)])
                fake_channel = types.ModuleType("channel")
                fake_channel.read = lambda _channel: next(requests)
                fake_channel.write = lambda _channel, reply: replies.append(reply)
                with patch.dict(sys.modules, {"channel": fake_channel}), \
                        patch.object(worker, "prepare_camera_folders") as prepare:
                    self.assertTrue(worker.serve(Path("unused"), "development",
                                                 SimpleNamespace(install_only=False), None))
                self.assertEqual(prepare.call_count, int(requested))
                self.assertEqual(replies, [{}])

    def test_existing_account_setup_leaves_camera_folders_to_the_check(self):
        # A running session of an account already set up may be using the
        # camera; making a folder now would cost it Camera until its next login.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            events = []
            def request(_channel, operation, **fields):
                events.append((operation, fields))
                return dict(due=True, package_due=False) if operation == "status" else {}
            with self._setup_run_harness(
                root, launch_mode="account", request_side_effect=request,
                apply_prepared=(False, ""), noop_remove=True,
            ):
                self.assertEqual(setup.run(None, self._account("fixture", os.geteuid()), self._options(), root), 0)
            self.assertEqual(events[-1], ("finish", {"launch": False, "camera_folders": False}))

    def test_fresh_publication_handoff_and_post_publication_failure_recover_as_account(self):
        for install_only, fail_handoff in [(True, False), (False, False), (False, True)]:
            with self.subTest(install_only=install_only, fail_handoff=fail_handoff), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                mode = root / setup.fresh.MODE.lstrip("/")
                pending = root / setup.SETUP_PENDING.lstrip("/")
                events = []
                account = self._account("fixture", os.geteuid())
                options = self._options(install_only=install_only)
                original_write, original_remove = publication.write, publication.remove
                def write(path, data, mode_bits):
                    events.append(("write", path, data))
                    return original_write(root / str(path).lstrip("/"), data, mode_bits, owner=os.geteuid(), anchor=root)
                def remove(path):
                    events.append(("remove", path))
                    return original_remove(root / str(path).lstrip("/"), owner=os.geteuid(), anchor=root)
                def request(_channel, operation, **fields):
                    events.append((operation, fields))
                    if operation == "finish" and fields.get("launch") and fail_handoff:
                        raise ValueError("fixture account handoff interrupted")
                    if operation == "status":
                        selected = mode.exists()
                        return dict(due=not selected, policy_due=not selected, selected=selected, package_due=False)
                    return {}
                with self._setup_run_harness(
                    root, launch_mode_side_effect=lambda: "account" if mode.exists() else "missing",
                    request_side_effect=request, apply_prepared_side_effect=lambda *a, **k: events.append(("prepared", k)) or (False, ""),
                    write_side_effect=write, remove_side_effect=remove, patch_fresh_exists=True,
                ) as h:
                    if fail_handoff:
                        with self.assertRaisesRegex(ValueError, "handoff interrupted"):
                            setup.run(None, account, options, root)
                    else:
                        self.assertEqual(setup.run(None, account, options, root), 0)
                    self.assertFalse(pending.exists())
                    self.assertEqual(h.fixed.call_args_list,
                                     [call(setup.SPAWNER, ["--publish-unlock-policy"], uid=os.geteuid()),
                                      call(setup.SPAWNER, ["--reconcile-background-work"], check=False)])
                    if install_only:
                        self.assertFalse(mode.exists())
                        self.assertEqual(events[-1], ("finish", {"launch": False, "camera_folders": False}))
                        options.install_only = False
                        self.assertEqual(setup.run(None, account, options, root), 0)
                    self.assertEqual(mode.read_bytes(), b"account-v1\n")
                    self.assertEqual(stat.S_IMODE(mode.stat().st_mode), 0o644)
                    self.assertEqual(mode.stat().st_uid, os.geteuid())
                    # The fixed console opener hands this checkout to the session.
                    record = root / setup.CHECKOUT_RECORDS.lstrip("/") / str(os.geteuid())
                    self.assertEqual(record.read_bytes(), str(CHECKOUT).encode() + b"\n")
                    self.assertEqual(stat.S_IMODE(record.stat().st_mode), 0o644)
                    self.assertLess(next(i for i, event in enumerate(events) if event[:2] == ("write", f"{setup.CHECKOUT_RECORDS}/{os.geteuid()}")),
                                    next(i for i, event in enumerate(events) if event[:2] == ("write", setup.fresh.MODE)))
                    self.assertEqual(sum(event[:2] == ("write", setup.fresh.MODE) for event in events), 1)
                    self.assertLess(next(i for i, event in enumerate(events) if event[0] == "prepared"),
                                    next(i for i, event in enumerate(events) if event[:2] == ("write", setup.fresh.MODE)))
                    self.assertLess(next(i for i, event in enumerate(events) if event[:2] == ("remove", setup.SETUP_PENDING)),
                                    next(i for i, event in enumerate(events) if event[:2] == ("write", setup.fresh.MODE)))
                    inode = mode.stat().st_ino
                    self.assertEqual(setup.run(None, account, options, root), 3)
                    self.assertEqual(mode.stat().st_ino, inode)
                    self.assertIn("SeedDesk's root-owned part is current. Run make run-fast without sudo.", h.stderr.getvalue())
                    # The ordinary account path needs no root work after publication,
                    # including a crash before the account handoff completed.
                    import root_work_status
                    def published(path, **_limits):
                        leaf = root / str(path).lstrip("/")
                        return leaf.read_bytes() if leaf.exists() else None
                    with patch_work_status(root_work_status, protected_side_effect=published, patch_selected=False,
                                           installed_query=completed(b"account-v1\n", b""),
                                           maintenance_ready=True, spawner_versions=("same", "same")):
                        self.assertFalse(root_work_status.status(root, "install").due)

    def test_a_launch_record_appearing_while_setup_runs_refuses_publication(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            mode = root / setup.fresh.MODE.lstrip("/")
            pending = root / setup.SETUP_PENDING.lstrip("/")
            account = self._account("fixture", os.geteuid())
            options = self._options()
            original_write = publication.write
            writes = []
            def write(path, data, bits):
                writes.append(path)
                return original_write(root / str(path).lstrip("/"), data, bits, owner=os.geteuid(), anchor=root)
            def prepared(*_args, **_fields):
                # Another setup publishes the record while this one installs.
                mode.parent.mkdir(parents=True, exist_ok=True)
                atomic_file.write_bytes(mode, b"account-v1\n")
                return False, ""
            with self._setup_run_harness(
                root, launch_mode="missing",
                request_side_effect=lambda _c, operation, **_f: dict(due=True, package_due=False) if operation == "status" else {},
                apply_prepared_side_effect=prepared, write_side_effect=write,
                remove_side_effect=AssertionError("no publication"), patch_fresh_exists=True,
            ) as h:
                with self.assertRaisesRegex(ValueError, "launch record appeared while setup ran"):
                    setup.run(None, account, options, root)
                self.assertEqual(mode.read_bytes(), b"account-v1\n")
                self.assertNotIn(setup.fresh.MODE, writes)
                self.assertEqual(h.request.call_args_list[-1].args[1], "finish")
                self.assertIn(b"launch record appeared", pending.read_bytes())

    def test_fresh_setup_that_added_groups_stops_for_the_reboot_instead_of_launching(self):
        for report_reboot, expected in ((True, 10), (False, 0)):
            with self.subTest(report_reboot=report_reboot), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                mode = root / setup.fresh.MODE.lstrip("/")
                events = []
                account = self._account("fixture", os.geteuid())
                options = self._options(report_reboot=report_reboot)
                def request(_channel, operation, **fields):
                    events.append((operation, fields))
                    if operation == "status":
                        selected = mode.exists()
                        return dict(due=not selected, policy_due=not selected, selected=selected, package_due=False)
                    return {}
                with self._setup_run_harness(
                    root, launch_mode_side_effect=lambda: "account" if mode.exists() else "missing",
                    request_side_effect=request, apply_prepared=(True, ""), noop_remove=True, patch_fresh_exists=True,
                ) as h:
                    self.assertEqual(setup.run(None, account, options, root), expected)
                    # The account is set up; the next launch after the reboot is the plain one.
                    # The login after that reboot is the first with the media policy, so
                    # Camera's folders are made now, while nothing running can lose Camera.
                    self.assertEqual(mode.read_bytes(), b"account-v1\n")
                    self.assertEqual(events[-1], ("finish", {"launch": False, "camera_folders": True}))
                    self.assertIn("SeedDesk only needs one reboot. Reboot, then run make run-fast without sudo.", h.stdout.getvalue())

    def test_account_mode_with_no_root_work_due_returns_without_maintenance_or_writes(self):
        with patch.object(setup, "launch_mode", return_value="account"), \
                patch.object(setup, "request", return_value=dict(due=False)), \
                patch.object(setup, "fixed") as query, \
                patch.object(setup.publication, "write", side_effect=AssertionError("no extra sudo work")), \
                patch("sys.stderr", io.StringIO()):
            self.assertEqual(setup.run(None, None, types.SimpleNamespace(fast=True), Path("unused")), 3)
        query.assert_not_called()

    def test_runtime_transfer_enforces_total_and_count_bounds_and_cleans_partial_files(self):
        import artifact_transfer
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary) / "source"
            atomic_file.write_bytes(source, b"x")
            stream = io.BytesIO()
            for name in ("seeddesk", "seeddeskctl"):
                artifact_transfer.send_file(source, name, stream)
            artifact_transfer.finish(stream)
            for bounds in (dict(max_files=1, max_bytes=2), dict(max_files=2, max_bytes=1)):
                with self.subTest(bounds=bounds), tempfile.TemporaryDirectory() as target:
                    stream.seek(0)
                    with self.assertRaises(ValueError):
                        artifact_transfer.receive(stream, Path(target), ("seeddesk", "seeddeskctl"), owner=os.geteuid(), **bounds)
                    self.assertEqual(list(Path(target).iterdir()), [])

    def test_setup_distinguishes_missing_reader_from_damaged_record(self):
        with self._launch_mode_patches(fixed_result=completed(b"", b"reader command unsupported", 1)) as (_stack, query):
            with patch.object(setup.os.path, "lexists", return_value=False):
                self.assertEqual(setup.launch_mode(), "reader-missing")
                query.assert_not_called()
            with patch.object(setup.os.path, "lexists", side_effect=[True, False]):
                self.assertEqual(setup.launch_mode(), "missing")
            with patch.object(setup.os.path, "lexists", return_value=True), \
                    self.assertRaisesRegex(ValueError, "broker-launch-mode-v1"):
                setup.launch_mode()


    def test_old_reader_failure_allows_package_update_without_claiming_record_damage(self):
        refusal = ValueError("old reader command unsupported")
        options = types.SimpleNamespace(fast=True, apply_hardware_fixes=False, install_only=False)
        with patch.object(setup, "launch_mode", side_effect=refusal), \
                patch.object(setup, "request", return_value=dict(due=True, package_due=True)), \
                patch.object(setup.publication, "write"), \
                patch.object(setup, "run_steps", return_value=0) as update:
            self.assertEqual(setup.run(None, None, options, Path("unused")), 0)
            update.assert_called_once()
        for install_only in (False, True):
            options.install_only = install_only
            for status in (dict(due=False), dict(due=True, check_failed=True),
                           dict(due=True, package_due=True, check_failed=True)):
                with self.subTest(install_only=install_only, status=status), \
                        patch.object(setup, "launch_mode", side_effect=refusal), \
                        patch.object(setup, "request", return_value=status) as request, \
                        patch.object(setup, "run_steps", side_effect=AssertionError("unverified setup must not start")), \
                        patch.object(setup.publication, "write", side_effect=AssertionError("no root publication")), \
                        self.assertRaisesRegex(ValueError, "old reader command unsupported"):
                    setup.run(None, None, options, Path("unused"))
                self.assertEqual([call.args[1] for call in request.call_args_list], ["status", "finish"])

    def test_due_package_refreshes_an_old_reader_but_never_overrides_a_native_record_refusal(self):
        native = b"SeedDesk's host launch record could not be verified: host launch record is unprotected."
        cases = [(completed(b"", native, 1), True),
                 (completed(b"", b"old component has no broker-launch-mode command", 2), False),
                 (completed(b"", b"broken older reader", 1), False)]
        for response, damaged in cases:
            with self.subTest(response=response), self._launch_mode_patches(lexists=True, fixed_result=response) as (stack, query):
                request = stack.enter_context(patch.object(setup, "request", return_value=dict(due=True, package_due=True, check_failed=False)))
                write = stack.enter_context(patch.object(setup.publication, "write"))
                update = stack.enter_context(patch.object(setup, "run_steps", return_value=0))
                options = types.SimpleNamespace(fast=True, apply_hardware_fixes=False, install_only=False)
                if damaged:
                    with self.assertRaisesRegex(setup.LaunchRecordRefused, "host launch record is unprotected") as refusal:
                        setup.run(None, None, options, Path("unused"))
                    self.assertIn(native.decode(), str(refusal.exception))
                    self.assertIn(setup.MODE_REPAIR, str(refusal.exception))
                    update.assert_not_called()
                    write.assert_not_called()
                    self.assertEqual([call.args[1] for call in request.call_args_list], ["status", "finish"])
                else:
                    self.assertEqual(setup.run(None, None, options, Path("unused")), 0)
                    update.assert_called_once()
                    self.assertEqual(write.call_args.args[0], setup.SETUP_PENDING)
                query.assert_called_once_with(setup.SPAWNER, ["--broker-launch-mode"], capture=True, check=False)


    def test_mode_errors_keep_reader_detail_and_require_manual_record_repair(self):
        import root_work_status
        failure = completed(b"", b"old component has no broker-launch-mode command", 2)
        with patch.object(root_work_status, "installed_query", return_value=failure), \
                self.assertRaises(ValueError) as refused:
            root_work_status.account_selected()
        message = root_work_status.error_reason(refused.exception)
        self.assertIn("old component has no broker-launch-mode command", message)
        self.assertIn("inspect and repair /var/lib/seeddesk/broker-launch-mode-v1 manually", message)
        self.assertNotIn("sudo make run-fast", message)
        self.assertNotIn("malformed", message)
        self.assertNotIn("Logins continue", message)
        with self._launch_mode_patches(lexists=True, fixed_result=failure), self.assertRaises(ValueError) as setup_refused:
            setup.launch_mode()
        self.assertEqual(setup.MODE_REPAIR, root_work_status.MODE_REPAIR)
        for answer in (message, str(setup_refused.exception)):
            self.assertIn("old component has no broker-launch-mode command", answer)
            for clause in ("root-owned, singly-linked regular file", "mode 0644", "protected root-owned parents",
                           "exactly 'account-v1' followed by one newline", "or be missing on a new installation",
                           "The administrator determines the host's state; setup never guesses"):
                self.assertIn(clause, answer)
            self.assertNotIn("legacy", answer)
        # An answer outside account-v1 and missing is an unverified record.
        rollback = completed(b"legacy-rollback\n", b"")
        with patch.object(root_work_status, "installed_query", return_value=rollback), \
                self.assertRaises(ValueError) as rollback_refused:
            root_work_status.account_selected()
        reason = root_work_status.error_reason(rollback_refused.exception)
        self.assertIn(root_work_status.MODE_REPAIR, reason)
        self.assertNotIn("Logins continue", reason)
        self.assertNotIn("sudo make run-fast", reason)

    def test_native_reader_guidance_is_preserved_once_by_setup_and_status(self):
        import root_work_status
        refusal = b"SeedDesk's host launch record could not be verified: unsafe file. " + setup.MODE_REPAIR.encode()
        result = completed(b"", refusal, 1)
        with patch.object(root_work_status, "installed_query", return_value=result), \
                self.assertRaises(ValueError) as status_refused:
            root_work_status.account_selected()
        with self._launch_mode_patches(lexists=True, fixed_result=result), self.assertRaises(ValueError) as setup_refused:
            setup.launch_mode()
        for message in (str(status_refused.exception), str(setup_refused.exception)):
            self.assertIn("unsafe file", message)
            self.assertEqual(message.count(setup.MODE_REPAIR), 1)
            self.assertTrue(message.endswith(setup.MODE_REPAIR))


    def test_cleanup_keeps_incomplete_forks_unknown_records_and_unprotected_entries(self):
        variants = [dict(version=1, state="starting", pid=12345, ticks=123456),
                    dict(version=2, state="controller", pid=12345, ticks=123456), {}, None, "symlink", "writable"]
        for record in variants:
            with self.subTest(record=record), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                outside = root / "retained-data"
                atomic_file.write_bytes(outside, b"keep")
                stage = root / (entry.STAGE_PREFIX + "abcdefgh")
                stage.mkdir(mode=0o700)
                if record is not None:
                    value = dict(version=1, state="preparing", pid=12345, ticks=123456) if isinstance(record, str) else record
                    atomic_file.write_bytes(stage / entry.LIFETIME, json.dumps(value).encode())
                    (stage / entry.LIFETIME).chmod(0o600)
                if record == "symlink":
                    (stage / "source.py").symlink_to(outside)
                elif record == "writable":
                    stage.chmod(0o777)
                with patch.object(entry, "process_ticks", side_effect=FileNotFoundError):
                    entry.reclaim_stages(root, owner=os.geteuid())
                self.assertTrue(stage.exists())
                self.assertEqual(outside.read_bytes(), b"keep")

    def test_cleanup_reclaims_recycled_pid_and_preserves_unanswered_process_observation(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stage = root / (entry.STAGE_PREFIX + "abcdefgh")
            stage.mkdir(mode=0o700)
            entry.stage_lifetime(stage, "preparing", owner=os.geteuid())
            self.assertEqual(stat.S_IMODE((stage / entry.LIFETIME).stat().st_mode), 0o600)
            with patch.object(entry, "process_ticks", side_effect=PermissionError):
                entry.reclaim_stages(root, owner=os.geteuid())
                self.assertTrue(stage.exists())
            ticks = entry.process_ticks(os.getpid(), owner=os.geteuid())
            with patch.object(entry, "process_ticks", return_value=ticks + 1):
                entry.reclaim_stages(root, owner=os.geteuid())
                self.assertFalse(stage.exists())

    def test_cleanup_refuses_foreign_owners_linked_evidence_and_symlink_stage(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stage = root / (entry.STAGE_PREFIX + "abcdefgh")
            stage.mkdir(mode=0o700)
            entry.stage_lifetime(stage, "preparing", owner=os.geteuid())
            descriptor = os.open(stage, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            try:
                real = os.fstat
                def foreign(fd):
                    info = real(fd)
                    return types.SimpleNamespace(st_mode=info.st_mode, st_uid=os.geteuid() + 1,
                                                 st_nlink=info.st_nlink, st_size=info.st_size)
                with patch.object(entry.os, "fstat", side_effect=foreign):
                    self.assertFalse(entry.stopped_stage(descriptor, owner=os.geteuid()))
                os.link(stage / entry.LIFETIME, root / "evidence-alias")
                self.assertFalse(entry.stopped_stage(descriptor, owner=os.geteuid()))
            finally:
                os.close(descriptor)
            # A matching-looking runtime path is not proof of an owned stage.
            alias = root / (entry.STAGE_PREFIX + "ijklmnop")
            alias.symlink_to(stage, target_is_directory=True)
            with patch.object(entry, "process_ticks", side_effect=FileNotFoundError):
                entry.reclaim_stages(root, owner=os.geteuid())
            self.assertTrue(stage.exists())
            self.assertTrue(alias.is_symlink())

    def test_stage_inventory_and_cleanup_pass_keep_their_bounds(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for number in range(129):
                stage = root / (entry.STAGE_PREFIX + f"{number:08d}")
                stage.mkdir(mode=0o700)
                entry.stage_lifetime(stage, "preparing", owner=os.geteuid())
            with patch.object(entry, "process_ticks", side_effect=FileNotFoundError):
                entry.reclaim_stages(root, owner=os.geteuid())
            self.assertEqual(len(list(root.iterdir())), 1)
            stage = next(root.iterdir())
            descriptor = os.open(stage, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            try:
                with patch.object(entry, "bounded_stage_names", side_effect=ValueError("too many files")), \
                        self.assertRaisesRegex(ValueError, "too many files"):
                    entry.remove_stage_contents(descriptor, owner=os.geteuid())
                self.assertTrue((stage / entry.LIFETIME).exists())
                atomic_file.write_bytes(stage / "extra.py", b"source")
                with self.assertRaisesRegex(ValueError, "entry bound"):
                    entry.bounded_stage_names(descriptor, 1)
            finally:
                os.close(descriptor)

    def setUp(self):
        # Account source assemblers can import standalone installed modules;
        # keep their path setup and root-only import names inside each fixture.
        self.addCleanup(lambda: sys.path.__setitem__(slice(None), _original_path))
        self.addCleanup(lambda: sys.modules.__setitem__("lock_context", _tooling_lock_context))
        # Recording setup fixtures never inspect this machine's AppArmor state.
        self.userns_profile_loaded = setup.userns_profile_loaded
        userns = patch.object(setup, "userns_profile_loaded", return_value=True)
        userns.start()
        self.addCleanup(userns.stop)
        for name, value in (
            ("needs_archive_repair", False),
            ("begin_setup_mutation", None),
            ("reconcile_phase_b", None),
            ("stage_candidate", None),
            ("discard_staged", None),
            ("commit_staged", None),
        ):
            patcher = patch.object(setup.root_states, name, return_value=value)
            patcher.start()
            self.addCleanup(patcher.stop)

    @staticmethod
    def root_parent_stat(descriptor):
        # Model only the fixed root directory's ownership. Lock inode metadata
        # remains real, including the non-root test account's ownership.
        info = os.stat(descriptor)
        if stat.S_ISDIR(info.st_mode):
            return types.SimpleNamespace(st_mode=info.st_mode, st_uid=0)
        return info

    def test_operation_lock_accepts_account_created_file_without_creating_or_chmoding_it(self):
        provenance = setup.dependency_provenance
        self.assertNotEqual(os.geteuid(), 0)
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "operation.lock"
            atomic_file.write_bytes(path, b"content-free previous acquisition")
            path.chmod(0o600)
            self.assertEqual(path.stat().st_uid, os.geteuid())
            real_open = os.open
            with patch.object(provenance, "installed_account", return_value=None), \
                    patch.object(provenance.os, "fstat", side_effect=self.root_parent_stat), \
                    patch.object(provenance.os, "open", wraps=real_open) as opened, \
                    patch.object(provenance.os, "fchown", side_effect=AssertionError("owner kept")), \
                    patch.object(provenance.os, "fchmod", side_effect=AssertionError("existing inode kept")):
                with provenance.open_operation_lock(path, setup_uid=os.geteuid()) as lock:
                    self.assertEqual(os.stat(lock.fileno()).st_uid, os.geteuid())
                file_flags = opened.call_args_list[-1].args[1]
                self.assertFalse(file_flags & os.O_CREAT)
                for flag in (os.O_NOFOLLOW, os.O_NONBLOCK, os.O_CLOEXEC):
                    self.assertTrue(file_flags & flag)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            with patch.object(provenance, "installed_account", return_value=None), \
                    self.assertRaisesRegex(ValueError, "directory is not root-owned"):
                provenance.open_operation_lock(path, setup_uid=os.geteuid())

    def test_operation_lock_creates_exclusively_and_rejects_links_and_fifo(self):
        with self._operation_lock_env() as (provenance, directory):
            path = directory / "operation.lock"
            with provenance.open_operation_lock(path, setup_uid=os.geteuid()) as lock:
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
                self.assertEqual(os.stat(lock.fileno()).st_uid, os.geteuid())
            alias = directory / "hard-link"
            os.link(path, alias)
            with self.assertRaisesRegex(ValueError, "one link"):
                provenance.open_operation_lock(path, setup_uid=os.geteuid())
            alias.unlink()
            alias.symlink_to(path)
            with self.assertRaises(OSError):
                provenance.open_operation_lock(alias, setup_uid=os.geteuid())
            fifo = directory / "fifo"
            os.mkfifo(fifo)
            with self.assertRaisesRegex(ValueError, "regular file"):
                provenance.open_operation_lock(fifo, setup_uid=os.geteuid())

    def test_operation_lock_makes_a_shared_inode_private_in_place_while_it_is_held(self):
        import fcntl
        with self._operation_lock_env() as (provenance, directory):
            path = directory / "operation.lock"
            # An earlier version's world-writable inode, held by a running operation.
            atomic_file.write_bytes(path, b"published acquisition")
            path.chmod(0o666)
            before = path.stat()
            with open(path, "rb") as holder:
                fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
                with provenance.open_operation_lock(path, setup_uid=os.geteuid()) as lock:
                    after = os.stat(lock.fileno())
                    self.assertEqual((after.st_dev, after.st_ino, after.st_uid, stat.S_IMODE(after.st_mode)),
                                     (before.st_dev, before.st_ino, before.st_uid, 0o600))
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertEqual(path.read_bytes(), b"published acquisition")

    def test_operation_lock_refuses_another_accounts_inode_unchanged(self):
        with self._operation_lock_env() as (provenance, directory):
            path = directory / "operation.lock"
            atomic_file.write_bytes(path, b"forged acquisition")
            path.chmod(0o666)
            before = path.stat()
            # Neither root nor the desktop account owns the test's file here.
            with self.assertRaisesRegex(ValueError, f"belongs to another account \\(UID {os.geteuid()}\\)"):
                provenance.open_operation_lock(path, setup_uid=os.geteuid() + 1)
            after = path.stat()
            self.assertEqual((after.st_ino, after.st_uid, after.st_mode), (before.st_ino, before.st_uid, before.st_mode))
            self.assertEqual(path.read_bytes(), b"forged acquisition")

    def test_lock_handover_gives_setups_account_the_lock_from_root_or_the_previous_account(self):
        provenance = setup.dependency_provenance
        self.assertIsNone(provenance.lock_handover(1000, 1000, 1000))
        self.assertEqual(provenance.lock_handover(0, 1000, 1000), 1000)
        # Fresh host: no installed account yet.
        self.assertEqual(provenance.lock_handover(0, 1000, None), 1000)
        self.assertIsNone(provenance.lock_handover(1000, 1000, None))
        # Setup installing for another account takes it from the previous one.
        self.assertEqual(provenance.lock_handover(1000, 1001, 1000), 1001)
        # Without an account only root's own lock is usable.
        self.assertIsNone(provenance.lock_handover(0, None, None))
        for owner, account, installed in ((1, 1000, 1000), (1001, 1000, 1000), (2**32 - 1, 1000, None),
                                          (1002, 1001, 1000), (1000, None, 1000)):
            with self.assertRaisesRegex(ValueError, rf"another account \(UID {owner}\).*{provenance.OPERATION_LOCK}"):
                provenance.lock_handover(owner, account, installed)

    def test_installed_account_reads_only_a_protected_record_and_is_absent_on_a_fresh_host(self):
        provenance = setup.dependency_provenance
        uid = os.geteuid()
        with tempfile.TemporaryDirectory() as temporary:
            anchor = Path(temporary)
            anchor.chmod(0o755)
            record = anchor / "usr/lib/seeddesk/spawner/account-v1"
            protected = dict(anchor=anchor, owner=uid)
            # Fresh host: neither the package's directory nor its record exists.
            self.assertIsNone(provenance.installed_account(record, **protected))
            record.parent.mkdir(parents=True, mode=0o755)
            self.assertIsNone(provenance.installed_account(record, **protected))
            atomic_file.write_bytes(record, b"1\ndesktop\n4321\n")
            record.chmod(0o644)
            self.assertEqual(provenance.installed_account(record, **protected), 4321)
            for damaged in (b"1\ndesktop\n0\n", b"2\ndesktop\n4321\n", b"1\n\n4321\n", b"1\ndesktop\n4321",
                            b"1\ndesktop\n-1\n", b"1\ndesktop\n4321\nextra\n", b"1\ndesktop\n4294967296\n"):
                atomic_file.write_bytes(record, damaged)
                record.chmod(0o644)
                with self.assertRaisesRegex(ValueError, "damaged"):
                    provenance.installed_account(record, **protected)
            atomic_file.write_bytes(record, b"1\ndesktop\n4321\n")
            record.chmod(0o666)
            with self.assertRaisesRegex(ValueError, "not a protected"):
                provenance.installed_account(record, **protected)
            record.unlink()
            record.symlink_to(anchor / "elsewhere")
            with self.assertRaises(OSError):
                provenance.installed_account(record, **protected)
            record.unlink()
            record.parent.chmod(0o777)
            with self.assertRaisesRegex(ValueError, "not protected"):
                provenance.installed_account(record, **protected)

    def test_setup_takes_the_lock_from_the_previously_installed_account(self):
        with self._operation_lock_env(installed_account=os.geteuid()) as (provenance, directory), \
                patch.object(provenance.os, "fchown") as fchown:
            path = directory / "operation.lock"
            atomic_file.write_bytes(path, b"")
            path.chmod(0o600)
            # The unprivileged test cannot change an owner: it observes the
            # hand-over, and that a lock left with its old owner is refused.
            with self.assertRaisesRegex(ValueError, "did not become private"):
                provenance.open_operation_lock(path, setup_uid=os.geteuid() + 1)
            fchown.assert_called_once()
            self.assertEqual(fchown.call_args.args[1:], (os.geteuid() + 1, -1))

    def test_setup_provider_and_dependency_transactions_share_the_operation_lock(self):
        import fcntl
        self.assertEqual(setup.OPERATION_LOCK, "/run/lock/seeddesk-run.lock")
        self.assertEqual(setup.dependency_provenance.OPERATION_LOCK, setup.OPERATION_LOCK)
        account = types.SimpleNamespace(pw_name="fixture", pw_uid=os.geteuid())
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "operation.lock"
            opener = setup.dependency_provenance.open_operation_lock
            with patch.object(setup, "OPERATION_LOCK", path), \
                    patch.object(setup.dependency_provenance, "installed_account", return_value=None), \
                    patch.object(setup.dependency_provenance.os, "fstat", side_effect=self.root_parent_stat), \
                    patch.object(setup.dependency_provenance, "open_operation_lock",
                                 side_effect=lambda selected=None, *, setup_uid: opener(path, setup_uid=setup_uid)):
                with setup.operation_lock(account) as provider, opener(path, setup_uid=account.pw_uid) as dependency:
                    with setup.lock_context.held_flock(provider, setup.lock_context.LockMode.EXCLUSIVE,
                                                     purpose=setup.lock_context.LockPurpose.LAUNCHER_LAUNCH):
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(dependency, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    with setup.dependency_provenance.operation_lock(account.pw_uid):
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(provider, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(provider, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(provider, fcntl.LOCK_UN)
        provenance = setup.dependency_provenance
        with patch.object(provenance, "operation_lock", side_effect=ValueError("lock refused")):
            with self.assertRaisesRegex(ValueError, "lock refused"), provenance.transaction(Mock(), setup_uid=1000):
                self.fail("a refused lock must prevent the package transaction")

    def test_pacman_with_no_provider_replacements_never_queries_dpkg(self):
        with patch.object(setup.providers, "installed_packages", side_effect=AssertionError("APT is unavailable")):
            setup.providers.apply([], backend="pacman")
            with self.assertRaisesRegex(ValueError, "requires apt"):
                setup.providers.apply([["systemd-coredump", "apport-core-dump-handler"]], backend="pacman")

    def test_root_bootstrap_selects_the_same_family_and_release_as_the_account_side(self):
        sys.path.insert(0, str(ROOT / "root/scripts"))
        import host_requirements
        document = json.loads((ROOT / "root/config/host-requirements.json").read_text())
        identities = (
            "ID=ubuntu\nVERSION_ID=24.04\n",
            "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n",
            "ID=ubuntu\nVERSION_ID=26.04\nUBUNTU_CODENAME=resolute\n",
            "ID=linuxmint\nID_LIKE=ubuntu\nVERSION_ID=23\nUBUNTU_CODENAME=resolute\n",
            "ID=arch\n",
            "ID=fedora\nVERSION_ID=44\n",
            "ID=fedora\nVERSION_ID=45\n",
        )
        bootstrap_needs = ("rust-toolchain", "native-build-tools", "source-downloads")
        for text in identities:
            with self.subTest(identity=text):
                host = setup.profiles.identity(text)
                selected = host_requirements.select_profile(host_requirements.parse_profiles(document), host)
                gaps = [package.need_id for package in selected.packages
                        if package.need_id in bootstrap_needs and package.gap is not None]
                if gaps:
                    # Both sides refuse a bootstrap need the profile declares as a gap.
                    with self.assertRaisesRegex(host_requirements.RequirementsError, "unavailable"):
                        selected.names_for_needs(bootstrap_needs)
                    with self.assertRaisesRegex(ValueError, f"cannot provide {gaps[0]}"):
                        setup.profiles.select(document, host)
                    continue
                backend, names = setup.profiles.select(document, host)
                self.assertEqual(backend, selected.backend)
                self.assertEqual(names, sorted(set(selected.names_for_needs(bootstrap_needs))))
                self.assertIn("curl", names)
        for text in ("ID=pop\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=24.04\nUBUNTU_CODENAME=noble\n",
                     "ID=ubuntu\n", "ID=fedora\n", "ID=nobara\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=43\n",
                     "ID=opensuse-tumbleweed\nID_LIKE=\"opensuse suse\"\nVERSION_ID=20261001\n"):
            with self.subTest(identity=text), self.assertRaisesRegex(ValueError, "exactly one supported package profile"):
                setup.profiles.select(document, setup.profiles.identity(text))
        # A release override reaches the root bootstrap names too, and a gap on
        # source-downloads is refused like any other bootstrap need.
        document["profiles"][0]["releases"].append({"id": "ubuntu-26.04", "validated": False,
            "matches": [{"id": "ubuntu", "version_id": "26.04"}],
            "packages": {"native-build-tools": {"name": "build-essential-renamed"}}})
        _, names = setup.profiles.select(document, setup.profiles.identity("ID=ubuntu\nVERSION_ID=26.04\n"))
        self.assertIn("build-essential-renamed", names)
        self.assertIn("curl", names)
        gapped = json.loads(json.dumps(document))
        gapped["profiles"][0]["packages"]["source-downloads"] = {"gap": "missing"}
        with self.assertRaisesRegex(ValueError, "cannot provide source-downloads"):
            setup.profiles.select(gapped, setup.profiles.identity("ID=ubuntu\nVERSION_ID=24.04\n"))

    def test_profile_selected_provider_and_package_queries_use_the_native_backend(self):
        document = json.loads((ROOT / "root/config/host-requirements.json").read_text())
        fixtures = (
            ("ID=ubuntu\nVERSION_ID=24.04\n", "dpkg",
             [["systemd-coredump", "apport-core-dump-handler"]], {
                 ("/usr/bin/dpkg-query", "-W", "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n"):
                     "fixture-dependency\tii \t1.0-1\nfixture-application\tii \t2.0-1\n",
                 ("apt-mark", "showauto"): "fixture-dependency\n",
                 ("/usr/bin/dpkg-query", "-W", "-f=${Package} ${Status}\\n",
                  "systemd-coredump", "apport-core-dump-handler"):
                     "systemd-coredump install ok installed\n",
             }),
            ("ID=arch\n", "pacman", [], {
                ("/usr/bin/pacman", "-Q"):
                    "fixture-dependency 1.0-1\nfixture-application 2.0-1\n",
                ("/usr/bin/pacman", "-Qqe"): "fixture-application\n",
                ("/usr/bin/pacman", "-Qqd"): "fixture-dependency\n",
            }),
        )
        for identity, expected_backend, targets, replies in fixtures:
            with self.subTest(backend=expected_backend):
                backend, _ = setup.profiles.select(document, setup.profiles.identity(identity))
                self.assertEqual(backend, expected_backend)

                def query(command, **options):
                    self.assertIn(tuple(command), replies, "unexpected native package query")
                    self.assertEqual(options["env"]["LC_ALL"], "C")
                    return subprocess.CompletedProcess(command, 0, replies[tuple(command)], "")

                with patch.object(setup.package_transactions.subprocess, "run", side_effect=query) as queried, \
                        patch.object(setup.providers, "replace", side_effect=AssertionError("no replacement is due")):
                    setup.providers.apply([], backend=backend)
                    queried.assert_not_called()
                    self.assertEqual(setup.package_transactions.BACKENDS[backend].package_snapshot(), {
                        "fixture-dependency": ("1.0-1", True),
                        "fixture-application": ("2.0-1", False),
                    })
                    setup.providers.apply(targets, backend=backend)
                self.assertEqual([tuple(call.args[0]) for call in queried.call_args_list], list(replies))

    def test_apt_hook_imports_only_its_kit_in_isolated_mode(self):
        import shlex
        with tempfile.TemporaryDirectory() as temporary:
            kit = Path(temporary)
            # This is the actual raw-source kit, including the provider's imports.
            sources = json.loads((ROOT / "root/setup/sources.json").read_text())["files"]
            for source in sources:
                atomic_file.write_bytes(kit / source["name"], (ROOT / source["source"]).read_bytes())
            with patch.object(setup.providers, "__file__", str(kit / "providers.py")):
                hook = setup.providers.guard_options("apport-core-dump-handler")[1].split("=", 1)[1]
            command = shlex.split(hook)
            self.assertEqual(command[1:3], ["-I", "-B"])
            allowed = "VERSION 2\n\napport-core-dump-handler 1 > 2 **REMOVE**\n"
            outcome = subprocess.run(command, input=allowed, text=True, capture_output=True, check=False)
            self.assertEqual(outcome.returncode, 0, outcome.stderr)
            refused = subprocess.run(command, input=allowed.replace("apport-core-dump-handler 1", "foreign-package 1"),
                                     text=True, capture_output=True, check=False)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("agreed replacement", refused.stderr)

    def test_dnf_setup_installs_claims_in_one_transaction_and_reads_rpm_owners(self):
        backend = setup.package_transactions.BACKENDS["dnf"]
        self.assertEqual(backend.install_sequence(("./seeddesk-host-install.rpm",)),
                         (("/usr/bin/dnf", "install", "--assumeyes", "./seeddesk-host-install.rpm"),))
        self.assertEqual(backend.install_sequence(()), ())
        self.assertEqual(backend.owner_command("/usr/lib/seeddesk/x"), ["/usr/bin/rpm", "-qf", "--queryformat=%{NAME}\n", "/usr/lib/seeddesk/x"])
        self.assertEqual(backend.owners("seeddesk-host-install\n", "/x"), {"seeddesk-host-install"})
        rows = "a\t1-1\tUser\nb\t2-1\tDependency\nc\t1-1\tDependency\nc\t1-1\tUser\n"
        with patch.object(setup.package_transactions.subprocess, "run",
                          return_value=subprocess.CompletedProcess([], 0, rows, "")):
            self.assertEqual(backend.package_snapshot(), {"a": ("1-1", False), "b": ("2-1", True), "c": ("1-1", False)})
        with patch.object(setup.package_transactions.subprocess, "run",
                          return_value=subprocess.CompletedProcess([], 0, "a 1-1 User\n", "")):
            with self.assertRaises(setup.package_transactions.RequirementsError):
                backend.package_snapshot()
        commands = []
        def run(command, **_kwargs):
            commands.append(list(command))
            installed = command[0] == "/usr/bin/rpm" and command[-1] == "gcc"
            return subprocess.CompletedProcess(command, 0 if installed else 1,
                                               "gcc\n" if installed else f"package {command[-1]} is not installed\n", "")
        with patch.object(setup.package_transactions.subprocess, "run", side_effect=run):
            self.assertFalse(backend.bootstrap_native(["gcc", "rustup"]))
        self.assertEqual(commands[2:], [["/usr/bin/dnf", "install", "--assumeyes", "rustup"],
                                        ["/usr/bin/dnf", "mark", "--assumeyes", "dependency", "rustup"]])
        with patch.object(setup.artifact_transfer, "check_rpm", return_value={"usr/lib/seeddesk/x"}), \
                patch.object(setup.publication, "directory", return_value=999), \
                patch.object(setup.os, "close"), patch.object(setup.os.path, "lexists", return_value=True), \
                patch.object(Path, "lstat", return_value=os.stat_result((stat.S_IFREG | 0o644,) + (0,) * 9)), \
                patch.object(setup.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "other\n", "")) as owner:
            with self.assertRaisesRegex(ValueError, "owner is not seeddesk-host-install"):
                setup.verify_owned_payload("dnf", Path("seeddesk-host-install.rpm"))
        self.assertEqual(owner.call_args.args[0], ["/usr/bin/rpm", "-qf", "--queryformat=%{NAME}\n", "/usr/lib/seeddesk/x"])

    def test_payload_ancestry_checks_create_nothing_before_the_transaction(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            base = root / "usr"
            base.mkdir()
            fd = publication.directory(base / "new/package/tree", owner=os.geteuid(), anchor=root,
                                       create=False, missing_ok=True)
            os.close(fd)
            self.assertEqual(list(base.iterdir()), [])
            unsafe = root / "etc"
            unsafe.symlink_to(base)
            with self.assertRaises(OSError):
                publication.directory(unsafe / "missing", owner=os.geteuid(), anchor=root,
                                      create=False, missing_ok=True)
        with patch.object(setup.artifact_transfer, "check_debian", return_value={"usr/new/package/file"}), \
                patch.object(setup.publication, "directory", return_value=999) as directory, \
                patch.object(setup.os, "close"), patch.object(setup.os.path, "lexists", return_value=False):
            setup.verify_owned_payload("dpkg", Path("seeddesk-host-install.deb"))
        directory.assert_called_once_with(Path("/usr/new/package"), create=False, missing_ok=True)

    def test_account_preparation_transfers_a_detached_stamped_bridge(self):
        for selected in ('target/maintenance-controller/seeddeskctl',
                         'target/maintenance-controller/cargo/release/seeddeskctl'):
            with self.subTest(selected=selected):
                self.assert_account_preparation_transfers_detached_bridge(selected)

    def assert_account_preparation_transfers_detached_bridge(self, selected):
        import atomic_file
        import host_dependency_packages as packages
        import host_requirements
        import maintenance_program
        import native_programs
        import root_setup_account as account_setup
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            compiled = root / selected
            compiled.parent.mkdir(parents=True)
            bridge_bytes = b"\x7fELFstamped account controller fixture"
            atomic_file.write_bytes(compiled, bridge_bytes)
            compiled.chmod(0o755)
            alias = compiled.with_name("cached-stamp")
            os.link(compiled, alias)
            maintenance = root / "protected/seeddeskctl-root"
            maintenance.parent.mkdir(mode=0o700)
            root_bytes = b"\x7fELFisolated maintenance fixture"
            atomic_file.write_bytes(maintenance, root_bytes)
            maintenance.chmod(0o555)
            program = types.SimpleNamespace(id="maintenance", root=True,
                                            compiler_recipe="root/scripts/compiler-fixture.py")
            builder = types.SimpleNamespace(build=lambda _root, **_options: maintenance,
                                            publish_compiled=maintenance_program.publish_compiled)
            recipe = types.SimpleNamespace(loader=types.SimpleNamespace(exec_module=lambda _module: None))
            channel = io.BytesIO()
            root_transfer = b'{"version":1,"end":true}\n'
            def run_account_code(command, **fields):
                if command[0] == str(maintenance):
                    return "seeddesk-root-controller-v1\n"
                # The selection script outside root/ starts only after root's
                # whole transfer, with its end marker, has been written.
                written = channel.getvalue()
                self.assertIn(root_bytes, written)
                self.assertTrue(written.endswith(root_transfer))
                self.assertNotIn(b"seeddeskctl-account", written)
                return str(compiled) + "\n"
            with patch.object(host_requirements, "load", return_value=types.SimpleNamespace(backend="dpkg")), \
                    patch.object(packages, "installed_claims", return_value={}), \
                    patch.object(native_programs, "load", return_value=[program]), \
                    patch.object(importlib.util, "spec_from_file_location", return_value=recipe), \
                    patch.object(importlib.util, "module_from_spec", return_value=builder), \
                    patch.object(account_setup.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)), \
                    patch.object(account_setup.subprocess, "check_output", side_effect=run_account_code) as prepare_bridge:
                prepared = account_setup.prepare(root, "install",
                                                 types.SimpleNamespace(keep_pulseaudio=False,
                                                                       accept_known_advisories=False,
                                                                       accept_unreadable_audits=False),
                                                 channel, package_due=False)
                self.assertEqual(prepare_bridge.call_count, 1)
                self.assertFalse(maintenance.with_name("seeddeskctl-account").exists())
                account_setup.bridge(root, prepared, channel)
            self.assertEqual(prepare_bridge.call_count, 2)
            self.assertEqual(prepare_bridge.call_args.args[0], ["/usr/bin/python3", "-I", "-B",
                str(root / "scripts/maintenance_controller.py"), "--root", str(root), "prepare"])
            channel.seek(0)
            self.assertEqual(json.loads(channel.readline()), {"maintenance_error": ""})
            staged = root / "root-staging"
            staged.mkdir(mode=0o700)
            received = setup.artifact_transfer.receive(channel, staged, {"seeddeskctl-root"}, owner=os.geteuid())
            self.assertEqual({path.name: path.read_bytes() for path in received}, {"seeddeskctl-root": root_bytes})
            self.assertEqual(json.loads(channel.readline()), {"maintenance_error": ""})
            received = setup.artifact_transfer.receive(channel, staged, {"seeddeskctl-account"}, owner=os.geteuid(),
                                                       max_files=1)
            self.assertEqual({path.name: path.read_bytes() for path in received}, {"seeddeskctl-account": bridge_bytes})
            self.assertEqual(channel.read(), b"")
            bridge = maintenance.with_name("seeddeskctl-account")
            self.assertEqual(bridge.stat().st_nlink, 1)
            self.assertEqual(bridge.stat().st_mode & 0o777, 0o555)
            self.assertEqual(compiled.stat().st_nlink, 2)
            self.assertEqual(alias.read_bytes(), bridge_bytes)

    def test_accept_known_advisories_reaches_the_account_builds_only_as_explicit_options(self):
        # ACCEPT_KNOWN_ADVISORIES=1 on sudo make run-fast arrives as a make
        # variable; root setup hands it on as options, never as a variable.
        import root_setup_account as account_setup
        account = types.SimpleNamespace(pw_dir="/home/fixture")
        for value, accepted in (("", False), ("1", True)):
            with self.subTest(value=value), patch.dict(os.environ, {"ACCEPT_KNOWN_ADVISORIES": value}):
                arguments = entry.parse_arguments(["--root", "/fixture", "--fast"])
                command, environment = entry.account_worker(arguments, account, 9)
                self.assertEqual("--accept-known-advisories" in command, accepted)
                self.assertNotIn("ACCEPT_KNOWN_ADVISORIES", environment)
                self.assertNotIn("SEEDDESK_ACCEPT_KNOWN_ADVISORIES", environment)
        with patch.dict(os.environ, {"ACCEPT_KNOWN_ADVISORIES": "yes"}), \
                self.assertRaisesRegex(ValueError, "only the value 1"):
            entry.parse_arguments(["--root", "/fixture", "--fast"])
        for accepted in (False, True):
            with self.subTest(launch=accepted), \
                    patch.object(account_setup.os, "geteuid", return_value=1000), \
                    patch.object(account_setup.subprocess, "run",
                                 return_value=subprocess.CompletedProcess([], 0)) as launch:
                account_setup.launch_account(Path("/fixture"), True, accept_known_advisories=accepted)
                self.assertEqual(launch.call_args.args[0],
                                 ["/fixture/scripts/run.sh", "--fast",
                                  *(["--accept-known-advisories"] if accepted else [])])
            with self.subTest(bridge=accepted), tempfile.TemporaryDirectory() as temporary, \
                    patch.object(account_setup.subprocess, "check_output",
                                 side_effect=subprocess.CalledProcessError(2, ["fixture"])) as script, \
                    patch("sys.stderr", io.StringIO()):
                builder = types.SimpleNamespace(publish_compiled=Mock())
                prepared = account_setup.PreparedMaintenance(Path(temporary) / "seeddeskctl-root", builder)
                account_setup.bridge(Path("/fixture"), prepared, io.BytesIO(), accept_known_advisories=accepted)
                self.assertEqual(script.call_args.args[0][-1],
                                 "--accept-known-advisories" if accepted else "prepare")

    def test_accept_unreadable_audits_reaches_the_account_builds_only_as_explicit_options(self):
        # ACCEPT_UNREADABLE_AUDITS=1 travels exactly as ACCEPT_KNOWN_ADVISORIES=1 does.
        import root_setup_account as account_setup
        account = types.SimpleNamespace(pw_dir="/home/fixture")
        for value, accepted in (("", False), ("1", True)):
            with self.subTest(value=value), patch.dict(os.environ, {"ACCEPT_UNREADABLE_AUDITS": value}):
                arguments = entry.parse_arguments(["--root", "/fixture", "--fast"])
                command, environment = entry.account_worker(arguments, account, 9)
                self.assertEqual("--accept-unreadable-audits" in command, accepted)
                self.assertNotIn("--accept-known-advisories", command)
                self.assertNotIn("ACCEPT_UNREADABLE_AUDITS", environment)
                self.assertNotIn("SEEDDESK_ACCEPT_UNREADABLE_AUDITS", environment)
        with patch.dict(os.environ, {"ACCEPT_UNREADABLE_AUDITS": "yes"}), \
                self.assertRaisesRegex(ValueError, "only the value 1"):
            entry.parse_arguments(["--root", "/fixture", "--fast"])
        with patch.object(account_setup.os, "geteuid", return_value=1000), \
                patch.object(account_setup.subprocess, "run",
                             return_value=subprocess.CompletedProcess([], 0)) as launch:
            account_setup.launch_account(Path("/fixture"), True, accept_unreadable_audits=True)
            self.assertEqual(launch.call_args.args[0],
                             ["/fixture/scripts/run.sh", "--fast", "--accept-unreadable-audits"])
        with tempfile.TemporaryDirectory() as temporary, \
                patch.object(account_setup.subprocess, "check_output",
                             side_effect=subprocess.CalledProcessError(2, ["fixture"])) as script, \
                patch("sys.stderr", io.StringIO()):
            builder = types.SimpleNamespace(publish_compiled=Mock())
            prepared = account_setup.PreparedMaintenance(Path(temporary) / "seeddeskctl-root", builder)
            account_setup.bridge(Path("/fixture"), prepared, io.BytesIO(), accept_unreadable_audits=True)
            self.assertEqual(script.call_args.args[0][-1], "--accept-unreadable-audits")
        failure = subprocess.CalledProcessError(4, ["fixture"])
        self.assertEqual(account_setup.maintenance_error(failure),
                         "only an audit set that could not be read might vouch for a dependency")

    def test_account_bridge_failure_replies_with_its_reason_and_sends_no_bridge(self):
        import root_setup_account as account_setup
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            maintenance = root / "seeddeskctl-root"
            builder = types.SimpleNamespace(publish_compiled=Mock(side_effect=AssertionError("nothing to publish")))
            failure = subprocess.CalledProcessError(2, ["maintenance_controller.py"])
            for prepared, reason in ((None, "was not prepared"),
                                     (account_setup.PreparedMaintenance(maintenance, builder), "exit status 2")):
                with self.subTest(reason=reason), \
                        patch.object(account_setup.subprocess, "check_output", side_effect=failure) as script, \
                        patch("sys.stderr", io.StringIO()) as stderr:
                    channel = io.BytesIO()
                    account_setup.bridge(root, prepared, channel)
                    channel.seek(0)
                    self.assertIn(reason, json.loads(channel.readline())["maintenance_error"])
                    self.assertEqual(channel.read(), b'{"version":1,"end":true}\n')
                    self.assertIn(reason, stderr.getvalue())
                    self.assertEqual(script.call_count, 0 if prepared is None else 1)
            builder.publish_compiled.assert_not_called()

    def test_a_known_advisory_reaches_root_as_its_own_plain_error(self):
        # Both prechecks exit with KNOWN_ADVISORY_STATUS when only a known
        # advisory stopped the build; root then names the override itself.
        import channel
        import root_setup_account as account_setup
        builder = types.SimpleNamespace(publish_compiled=Mock(side_effect=AssertionError("nothing to publish")))
        prepared = account_setup.PreparedMaintenance(Path("/fixture/seeddeskctl-root"), builder)
        for status, advisory in ((channel.KNOWN_ADVISORY_STATUS, True), (1, False)):
            failure = subprocess.CalledProcessError(status, ["maintenance_controller.py"])
            with self.subTest(status=status), \
                    patch.object(account_setup.subprocess, "check_output", side_effect=failure), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                output = io.BytesIO()
                account_setup.bridge(Path("/fixture"), prepared, output)
                output.seek(0)
                error = json.loads(output.readline())["maintenance_error"]
                self.assertEqual(error == channel.KNOWN_ADVISORY_ERROR, advisory)
                self.assertEqual("a dependency has a known security advisory" in stderr.getvalue(), advisory)

    def test_setup_names_the_command_the_person_ran(self):
        import root_setup_account as account_setup
        for options, command in ((dict(fast=True, development=False), "sudo make run-fast"),
                                 (dict(fast=False, development=True), "sudo make run"),
                                 (dict(fast=False, development=False), "sudo make run-fast")):
            with self.subTest(**options):
                self.assertEqual(account_setup.invoked_as(types.SimpleNamespace(**options)), command)

    def test_account_worker_selects_the_bridge_only_for_its_own_request_after_prepare(self):
        import root_setup_account as account_setup
        prepared = account_setup.PreparedMaintenance(Path("/fixture/seeddeskctl-root"), None)
        requests = [{"operation": "bridge"}, {"operation": "prepare", "package_due": True},
                    {"operation": "bridge"}, {"operation": "bridge"}, {"operation": "finish"}]
        events = []
        with patch("channel.read", side_effect=requests), patch("channel.write"), \
                patch.object(account_setup, "prepare", side_effect=lambda *args, **fields: events.append(("prepare", fields)) or prepared), \
                patch.object(account_setup, "bridge", side_effect=lambda root, held, output, **_options: events.append(("bridge", held))):
            self.assertFalse(account_setup.serve(CHECKOUT, "install", types.SimpleNamespace(install_only=False, accept_known_advisories=False, accept_unreadable_audits=False), None))
        self.assertEqual(events, [("bridge", None), ("prepare", {"package_due": True}),
                                  ("bridge", prepared), ("bridge", None)])

    def test_account_claim_preparation_matches_kernel_capability_and_verification(self):
        import artifact_transfer
        import host_dependency_packages as packages
        import host_power_access
        import host_privileged_service
        import host_requirements
        import host_spawner
        import native_programs
        import root_setup_account as account_setup
        account = host_power_access.Account('fixture-account', 1000)
        probe = packages.apparmor_enabled
        identities = ({'ID':'ubuntu', 'VERSION_ID':'24.04'}, {'ID':'arch'})
        for identity in identities:
            profile = host_requirements.load(ROOT, identity=identity)
            for enabled in (None, 'N', 'Y'):
                with self.subTest(profile=profile.profile_id, enabled=enabled), \
                        tempfile.TemporaryDirectory() as temporary, ExitStack() as stack:
                    kernel = Path(temporary)
                    parameter = kernel / packages.user_namespace_policy(ROOT)['enabled_parameter'].lstrip('/')
                    if enabled is not None:
                        parameter.parent.mkdir(parents=True)
                        atomic_file.write_text(parameter, enabled + '\n')
                    stack.enter_context(patch.object(host_requirements, 'load', return_value=profile))
                    stack.enter_context(patch.object(host_power_access, 'invoking_account', return_value=account))
                    capability = stack.enter_context(patch.object(packages, 'apparmor_enabled',
                        side_effect=lambda root: probe(root, host_root=kernel)))
                    stack.enter_context(patch.object(packages, 'installed_claims', return_value={}))
                    stack.enter_context(patch.object(packages, 'verify_host_files'))
                    built = stack.enter_context(patch.object(packages, 'build'))
                    stack.enter_context(patch.object(host_spawner, 'binary'))
                    stack.enter_context(patch.object(host_privileged_service, 'census_binary'))
                    stack.enter_context(patch.object(account_setup.subprocess, 'run'))
                    # Native compilers and privileged transfers are outside this
                    # package-assembly fixture; real payload declarations stay in it.
                    stack.enter_context(patch.object(native_programs, 'load', side_effect=ValueError('compiler fixture unavailable')))
                    stack.enter_context(patch.object(artifact_transfer, 'send_file'))
                    stack.enter_context(patch.object(artifact_transfer, 'finish'))
                    stack.enter_context(patch('sys.stderr', io.StringIO()))
                    account_setup.prepare(ROOT, 'development', types.SimpleNamespace(keep_pulseaudio=True, accept_known_advisories=False, accept_unreadable_audits=False),
                                          io.BytesIO(), package_due=True)
                    capability.assert_called_once_with(ROOT)
                    assembled = tuple(call.args[0] for call in built.call_args_list)
                    expected = packages.claims(profile, 'development', root=ROOT, account=account,
                                               apparmor=enabled == 'Y')
                    self.assertEqual(assembled, expected)
                    self.assertEqual(any(path.startswith('etc/apparmor.d/') for path, _ in assembled[0].files),
                                     enabled == 'Y')
                    present = {claim.name:packages.InstalledClaim(claim.version, ', '.join(claim.dependencies))
                               for claim in assembled}
                    self.assertEqual(packages.check(expected, present, quiet=True), 0)

    def test_isolated_bootstrap_and_claim_application_record_new_dependencies(self):
        for backend_name, backend in setup.package_transactions.BACKENDS.items():
            with self.subTest(backend=backend_name), tempfile.TemporaryDirectory() as temporary, \
                    self._apply_prepared_harness(
                        temporary, backend=backend_name, profiles=(backend_name, ["fixture-tool"]), with_transaction=False
                    ) as h:
                record = dict(version=1, backend=backend_name, packages={})
                snapshots = [{}, {"bootstrap": ("1-1", True)},
                             {"bootstrap": ("1-1", True)},
                             {"bootstrap": ("2-1", True), "claim-dependency": ("1-1", True)}]
                provenance = setup.dependency_provenance
                h.stack.enter_context(patch.object(provenance, "operation_lock", return_value=nullcontext()))
                h.stack.enter_context(patch.object(provenance, "read", return_value=record))
                save = h.stack.enter_context(patch.object(provenance, "save"))
                h.stack.enter_context(patch.object(backend, "package_snapshot", side_effect=snapshots))
                self.assertEqual(setup.apply_prepared(None, self._account(), Path(temporary), backend_name, package_due=True), (False, ""))
                self.assertEqual(save.call_count, 2)
                self.assertEqual(record["packages"], {"bootstrap": "1-1", "claim-dependency": "1-1"})

    def test_native_payload_verification_precedes_install(self):
        with tempfile.TemporaryDirectory() as temporary:
            stage = Path(temporary)
            archive = stage / "seeddesk-host-install.deb"
            atomic_file.write_bytes(archive, b"bounded package fixture")
            events = []
            with self._apply_prepared_harness(
                temporary, receive=(archive,),
                publish_executable_side_effect=lambda *args: events.append("publish"),
                fixed_side_effect=lambda path, args, **fields: events.append(args[0]),
                verify_owned_payload_side_effect=lambda *args: events.append("verify"),
                install_directory_side_effect=lambda *args, **kwargs: events.append("install"),
            ):
                self.assertEqual(setup.apply_prepared(None, self._account(), stage, "dpkg", package_due=True), (False, ""))
            self.assertLess(events.index("verify"), events.index("install"))

    def test_setup_maintenance_failure_continues_packages_and_payload_failures_stop_setup(self):
        for failure in ("maintenance", "verify", "native"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as temporary:
                stage = Path(temporary)
                archive = stage / "seeddesk-host-install.deb"
                atomic_file.write_bytes(archive, b"fixture")
                events = []
                with self._apply_prepared_harness(
                    temporary,
                    request={"targets": [], "maintenance_error": "build failed" if failure == "maintenance" else ""},
                    receive=(archive,),
                    fixed_side_effect=lambda path, args, **fields: events.append(args[0]),
                    patch_verify_payload=True,
                    verify_owned_payload_side_effect=ValueError("verification failed") if failure == "verify" else self._UNSET,
                    install_directory_side_effect=OSError("native failed") if failure == "native" else lambda *a, **k: events.append("native"),
                ) as h:
                    if failure == "maintenance":
                        self.assertEqual(setup.apply_prepared(None, self._account("fixture"), stage, "dpkg", package_due=True), (False, "build failed"))
                        self.assertIn("native", events)
                        h.groups.assert_called_once()
                    else:
                        with self.assertRaisesRegex((ValueError, OSError), "failed"):
                            setup.apply_prepared(None, self._account("fixture"), stage, "dpkg", package_due=True)
                        self.assertNotIn("native", events)
                        h.groups.assert_not_called()

    def test_root_holds_its_own_files_before_it_asks_for_the_account_bridge(self):
        archives = setup.artifact_transfer.archive_names("dpkg")
        broken = object()  # the worker replies without error, then breaks the transfer
        cases = (("", "", True), ("root build failed", "", False), ("", "bridge script failed", False),
                 ("", ValueError("worker refused the bridge"), False),
                 ("", broken, False))
        for first, second, published in cases:
            with self.subTest(first=first, second=second), tempfile.TemporaryDirectory() as temporary:
                events = []
                def request(_channel, operation, **fields):
                    events.append(operation)
                    if operation == "prepare":
                        return {"maintenance_error": first}
                    if operation == "bridge":
                        if isinstance(second, Exception):
                            raise second
                        return {"maintenance_error": "" if second is broken else second}
                    return {"targets": []}
                def receive(_channel, _stage, allowed, **fields):
                    events.append(("receive", tuple(allowed), fields))
                    if allowed == ("seeddeskctl-account",) and second is broken:
                        raise ValueError("invalid artifact transfer")
                    return ()
                with self._apply_prepared_harness(
                    temporary, request_side_effect=request, receive_side_effect=receive,
                    with_packages=False, with_stderr=True,
                ) as h:
                    reboot, error = setup.apply_prepared(None, self._account("fixture"), Path(temporary), "dpkg", package_due=False)
                self.assertFalse(reboot)
                self.assertEqual(events[:2], ["prepare", ("receive", ("seeddeskctl-root",), {})])
                if first:
                    self.assertEqual(events[2:], [])
                    self.assertEqual(error, first)
                elif isinstance(second, Exception):
                    self.assertEqual(events[2:], ["bridge"])
                    self.assertEqual(error, "worker refused the bridge")
                else:
                    self.assertEqual(events[2:], ["bridge", ("receive", ("seeddeskctl-account",), {"max_files": 1})])
                    self.assertEqual(error, "invalid artifact transfer" if second is broken else second)
                self.assertEqual(h.publish.call_count, 2 if published else 0)
                if published:
                    self.assertEqual(h.publish.call_args_list[0].args[1], setup.ACCOUNT_BRIDGE)
                    self.assertEqual(h.publish.call_args_list[1].args[1], setup.MAINTENANCE)
        with tempfile.TemporaryDirectory() as temporary:
            allowed = []
            with self._apply_prepared_harness(
                temporary,
                request={"targets": [], "maintenance_error": "stop"},
                receive_side_effect=lambda _c, _s, names, **fields: allowed.append(tuple(names)) or (),
                with_maintenance=False,
            ):
                setup.apply_prepared(None, self._account("fixture"), Path(temporary), "dpkg", package_due=True)
            self.assertEqual(allowed, [(*archives, "seeddeskctl-root")])

    def test_isolated_provider_recording_excludes_the_explicit_replacement(self):
        provider = setup.providers
        backend = setup.package_transactions.BACKENDS["dpkg"]
        provenance = setup.dependency_provenance
        record = dict(version=1, backend="dpkg", packages={})
        targets = [("systemd-coredump", "apport-core-dump-handler")]
        with patch.object(provenance, "operation_lock", side_effect=AssertionError("must not relock")), \
                patch.object(provenance, "read", return_value=record), \
                patch.object(provenance, "save") as save, \
                patch.object(backend, "package_snapshot", side_effect=[{}, {"systemd-coredump": ("1-1", True), "dependency": ("1-1", True)}]), \
                patch.object(provider, "read_record", return_value={"version":1, "entries":[]}), \
                patch.object(provider, "save_if_possible", return_value=True), \
                patch.object(provider.requirements, "installed_packages", return_value={"systemd-coredump"}), \
                patch.object(provider.subprocess, "run", return_value=subprocess.CompletedProcess([],0,"Remv apport-core-dump-handler\n","")):
            provider.replace(types.SimpleNamespace(backend="dpkg"), targets)
        self.assertEqual(save.call_count, 1)
        self.assertEqual(record["packages"], {"dependency": "1-1"})

    def test_kit_transfer_is_bounded_raw_bytes_and_explicit_modes(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            data = b"root setup source\n"
            header = dict(name="main.py", size=len(data), sha256=hashlib.sha256(data).hexdigest())
            stream = json.dumps(header).encode() + b"\n" + data + b'{"end":true}\n'
            previous = os.umask(0o002)
            try:
                entry.receive_kit(io.BytesIO(stream), directory, owner=os.geteuid())
            finally:
                os.umask(previous)
            self.assertEqual((directory / "main.py").read_bytes(), data)
            self.assertEqual(stat.S_IMODE((directory / "main.py").stat().st_mode), 0o400)
            for update in (dict(name="../escape"), dict(size=True), dict(sha256="0"*64)):
                fields = dict(header, **update)
                with tempfile.TemporaryDirectory() as other, self.assertRaises(ValueError):
                    entry.receive_kit(io.BytesIO(json.dumps(fields).encode()+b"\n"+data+b'{"end":true}\n'),
                                      Path(other), owner=os.geteuid())

    def test_publication_preserves_old_inode_and_refuses_linked_ancestry(self):
        with tempfile.TemporaryDirectory() as temporary:
            anchor = Path(temporary)
            destination = anchor / "protected/controller"
            for mask in (0o002, 0o022, 0o077):
                previous = os.umask(mask)
                try:
                    publication.write(destination, b"first", 0o555, owner=os.geteuid(), anchor=anchor)
                    with open(destination, "rb") as old:
                        publication.write(destination, b"second", 0o555, owner=os.geteuid(), anchor=anchor)
                        self.assertEqual(old.read(), b"first")
                finally:
                    os.umask(previous)
                self.assertEqual(destination.read_bytes(), b"second")
                self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o555)
                self.assertEqual(stat.S_IMODE(destination.parent.stat().st_mode), 0o755)
            alias = anchor / "alias"
            alias.symlink_to(destination.parent)
            with self.assertRaises(OSError):
                publication.write(alias / "escaped", b"no", owner=os.geteuid(), anchor=anchor)
            self.assertFalse((destination.parent / "escaped").exists())

    def test_role_receipt_refuses_old_or_changed_full_controller_bytes(self):
        import atomic_file
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            executable, record = directory / "seeddeskctl", directory / "root-program-v1.json"
            atomic_file.write_bytes(executable, b"isolated executable bytes")
            with self.assertRaisesRegex(setup.MaintenanceNotReady, "Retained data stays intact"):
                setup.verify_maintenance_role(record, executable, owner=os.geteuid())
            digest = hashlib.sha256(executable.read_bytes()).hexdigest()
            atomic_file.write_bytes(record, json.dumps(dict(version=1, sha256=digest)).encode())
            record.chmod(0o600)
            executable.chmod(0o555)
            setup.verify_maintenance_role(record, executable, owner=os.geteuid())
            atomic_file.write_bytes(executable, b"old full controller")
            with self.assertRaises(setup.MaintenanceNotReady):
                setup.verify_maintenance_role(record, executable, owner=os.geteuid())
            atomic_file.write_bytes(executable, b"isolated executable bytes")
            record.chmod(0o644)
            with self.assertRaises(setup.MaintenanceNotReady):
                setup.verify_maintenance_role(record, executable, owner=os.geteuid())

    def test_reboot_notice_precedes_every_post_group_check_failure(self):
        for phase in ("check", "complete"):
            with self.subTest(phase=phase), tempfile.TemporaryDirectory() as temporary:
                def request(channel, operation, **fields):
                    if operation == "check" and phase == "check":
                        raise ValueError("fixture post-group check failure")
                    return dict(targets=[])
                with self._apply_prepared_harness(
                    temporary, request_side_effect=request, groups_return=True, patch_launch_mode=False, with_stderr=True,
                ) as h:
                    account = self._account("fixture")
                    if phase == "check":
                        with self.assertRaisesRegex(ValueError, "fixture"):
                            setup.apply_prepared(None, account, Path(temporary), "dpkg", package_due=True)
                    else:
                        self.assertEqual(setup.apply_prepared(None, account, Path(temporary), "dpkg", package_due=True), (True, ""))
                    h.groups.assert_called_once_with("fixture")
                    self.assertTrue(h.stderr.getvalue().startswith("The root package and group setup finished. Reboot to apply the new group memberships.\n"))
                    self.assertEqual(h.stderr.getvalue().count("Reboot to apply"), 1)

    def test_failed_entry_publication_returns_error_to_the_remaining_setup_steps(self):
        with tempfile.TemporaryDirectory() as temporary:
            # No host paths or package managers are reached by this recording boundary.
            with self._apply_prepared_harness(
                temporary, request={},
                publish_executable_side_effect=OSError("fixture maintenance publication failure"),
                fixed_side_effect=AssertionError("setup runs no maintenance operation"),
                with_packages=False, with_stderr=True,
            ):
                reboot, error = setup.apply_prepared(None, self._account(), Path(temporary), "dpkg", package_due=False)
            self.assertFalse(reboot)
            self.assertIn("fixture maintenance publication failure", error)

    def test_failed_publication_marker_survives_and_the_next_success_clears_it(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pending = root / "protected/root-setup-pending-v1"
            account, options = self._account(), self._options()
            with self._setup_run_harness(
                root, pending_path=pending, checkout_records=root / "protected/accounts", anchor_writes=False,
                request_side_effect=lambda _c, op, **_k: dict(due=True, package_due=False) if op == "status" else {},
                apply_prepared=(True, "fixture publication failure"), with_locks=False,
            ) as h:
                self.assertEqual(setup.run(None, account, options, root), 1)
                self.assertIn(b"fixture publication failure", pending.read_bytes())
                self.assertEqual(stat.S_IMODE(pending.stat().st_mode), 0o644)
                h.apply_prepared.return_value = (False, "")
                self.assertEqual(setup.run(None, account, options, root), 0)
                self.assertFalse(pending.exists())

    def test_worker_cleanup_ends_a_descendant_after_the_worker_already_exited(self):
        import select
        program = r"""import os, subprocess, sys
r,w = os.pipe()
child = subprocess.Popen([sys.executable, '-c', 'import os,sys; print("ready",flush=True); os.read(int(sys.argv[1]),1)', str(r)], pass_fds=(r,w), stdout=subprocess.PIPE)
assert child.stdout.readline() == b'ready\n'
print(child.pid,flush=True)
"""
        worker = subprocess.Popen([sys.executable,"-c",program], stdout=subprocess.PIPE,
                                  start_new_session=True, close_fds=True)
        descriptor = None
        try:
            descendant = int(worker.stdout.readline())
            descriptor = os.pidfd_open(descendant)
            outcome = os.waitid(os.P_PID,worker.pid,os.WEXITED|os.WNOWAIT)
            self.assertEqual(outcome.si_status,0)
            entry.stop_worker(worker)
            observer = select.poll()
            observer.register(descriptor,select.POLLIN)
            # A stall guard only: success is the kernel's exact exit event.
            self.assertTrue(observer.poll(30000))
            self.assertEqual(worker.returncode,0)
        finally:
            entry.stop_worker(worker)
            worker.stdout.close()
            if descriptor is not None:
                os.close(descriptor)

    def test_account_drop_clears_ids_groups_and_all_capability_sets(self):
        import ctypes
        events = []
        account = types.SimpleNamespace(pw_name="fixture-account", pw_uid=1000, pw_gid=1001)
        library = types.SimpleNamespace(
            prctl=lambda *args: events.append(("prctl", args)) or 0,
            capset=lambda header, data: events.append(("capset", ctypes.string_at(data, 24))) or 0)
        with patch.object(ctypes, "CDLL", return_value=library), \
                patch.object(entry.os, "setsid", side_effect=lambda: events.append(("setsid",))), \
                patch.object(entry.os, "initgroups", side_effect=lambda *args: events.append(("groups", args))), \
                patch.object(entry.os, "setresgid", side_effect=lambda *args: events.append(("gid", args))), \
                patch.object(entry.os, "setresuid", side_effect=lambda *args: events.append(("uid", args))):
            entry.drop_account(account)
        self.assertEqual(events[0], ("prctl", (8,0,0,0,0)))
        self.assertEqual(events[1], ("prctl", (47,4,0,0,0)))
        self.assertEqual(events[2:6], [("setsid",), ("groups", ("fixture-account",1001)),
                                     ("gid", (1001,1001,1001)), ("uid", (1000,1000,1000))])
        self.assertEqual(events[6], ("capset", b"\0"*24))
        self.assertEqual(events[7], ("prctl", (38,1,0,0,0)))

    def run_account_route(self, *, due, reboot=False, maintenance_error="", mode="account", initial_mode=None,
                          apply_hardware_fixes=False):
        events = []
        account = self._account()
        options = self._options(apply_hardware_fixes=apply_hardware_fixes)
        with self._setup_run_harness(
            Path("unused-root-stage"), launch_mode_side_effect=[initial_mode or mode, mode, mode],
            request_side_effect=lambda _c, op, **_f: events.append(op) or (dict(due=due, package_due=due) if op == "status" else {}),
            profiles=("dpkg", ["fixture-tool"]), apply_prepared=(reboot, maintenance_error),
            fixed_side_effect=lambda p, args, **f: events.append((p, args, f)) or types.SimpleNamespace(returncode=0),
            write_side_effect=lambda p, d, m: events.append(("pending-write", p, d, m)),
            remove_side_effect=lambda p: events.append(("pending-remove", p)), with_locks=False,
        ) as h:
            result = setup.run(None, account, options, Path("unused-root-stage"))
            self.route_errors = " ".join(h.stderr.getvalue().split())
        return result, events


    def test_hardware_fixes_wait_for_this_runs_own_yes(self):
        # Only the explicit option says yes ahead of time; otherwise the
        # publisher asks in this terminal after listing the fixes.
        for accepted in (False, True):
            order = []
            with self.subTest(accepted=accepted), \
                    patch.object(setup, "operation_lock",
                                 side_effect=lambda _account: order.append("lock") or nullcontext(Mock())), \
                    patch.object(setup.lock_context, "held_flock", return_value=nullcontext()), \
                    patch.object(setup.lock_context, "publish_exclusive_context"), \
                    patch.object(setup.hardware_fixes, "confirmation", return_value="fixture answer") as confirmation, \
                    patch.object(setup.hardware_fixes, "review",
                                 side_effect=lambda *_a, **_k: order.append("review") or "fixture approval") as review, \
                    patch.object(setup.hardware_fixes, "apply",
                                 side_effect=lambda *_a, **_k: order.append("apply") or False) as apply:
                result, events = self.run_account_route(due=True, apply_hardware_fixes=accepted)
                self.assertEqual(result, 0)
                self.assertIn("hardware-fixes", events)
                confirmation.assert_called_once_with(accepted=accepted)
                review.assert_called_once_with([], confirm="fixture answer")
                apply.assert_called_once_with([], approved="fixture approval")
                self.assertEqual(order[order.index("review"):][:3], ["review", "lock", "apply"],
                                 "the person is asked before SeedDesk's launch lock is held")

    def test_unresolved_launch_record_repair_fails_setup(self):
        result, events = self.run_account_route(due=True, mode="repair")
        self.assertEqual(result, 1)
        self.assertIn("finish", events)

    def test_current_sudo_refuses_before_building_or_root_operations(self):
        result, events = self.run_account_route(due=False)
        self.assertEqual(result, 3)
        self.assertEqual(events, ["status", "finish"])

    def test_pending_spawner_activation_keeps_the_logout_notice_without_root_work(self):
        reason = "The updated program launch service takes over the next time you log out of SeedDesk; until then the running one keeps working."
        status = dict(due=False, pending=True, reason=reason)
        for mode in ("account",):
            with self.subTest(mode=mode), \
                    patch.object(setup, "launch_mode", return_value=mode), \
                    patch.object(setup, "request", side_effect=[status, {}]) as request, \
                    patch.object(setup, "run_steps", side_effect=AssertionError("no setup is due")), \
                    patch.object(setup.publication, "write", side_effect=AssertionError("no repair marker is due")), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                options = types.SimpleNamespace(fast=True)
                self.assertEqual(setup.run(None, None, options, Path("unused-root-stage")), 3)
                self.assertEqual(stderr.getvalue(), reason + "\n")
                self.assertEqual([call.args[1] for call in request.call_args_list], ["status", "finish"])

    def test_account_setup_records_the_checkout_for_its_fixed_logins(self):
        result, events = self.run_account_route(due=True)
        self.assertEqual(result, 0)
        self.assertIn(("pending-write", setup.CHECKOUT_RECORDS + "/1000", str(CHECKOUT).encode() + b"\n", 0o644), events)
        account = types.SimpleNamespace(pw_uid=1000)
        for checkout in ("relative/SeedDesk", "/home/fixture/See\nDesk", "/home/fixture/\0", "/" + "x" * 4095):
            with self.subTest(checkout=checkout[:32]), \
                    patch.object(setup.publication, "write", side_effect=AssertionError("no record")), \
                    self.assertRaisesRegex(ValueError, "cannot be recorded"):
                setup.record_checkout(account, checkout)

    def test_switched_sudo_never_executes_the_full_controller_as_root(self):
        result, events = self.run_account_route(due=True)
        self.assertEqual(result, 0)
        executions = [event for event in events if isinstance(event, tuple) and event[0] in (setup.SPAWNER,setup.MAINTENANCE)]
        self.assertEqual([event[0] for event in executions], [setup.SPAWNER, setup.SPAWNER])
        self.assertEqual(executions[1][1], ["--reconcile-background-work"])
        self.assertFalse(any("seeddesk-session" in event[0] or "artifact/seeddeskctl" in event[0] for event in executions))

    def test_a_known_advisory_closes_with_the_override_and_keeps_it_pending(self):
        import channel
        result, events = self.run_account_route(due=True, maintenance_error=channel.KNOWN_ADVISORY_ERROR)
        self.assertEqual(result, 1)
        self.assertIn("because a dependency has a known security advisory. Update to the newest SeedDesk commit, "
                      "or finish setup at your own risk with sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1.",
                      self.route_errors)
        self.assertNotIn("retry sudo make run-fast if", self.route_errors)
        self.assertIn(b"Maintenance publication failed: a dependency has a known security advisory", events[-1][2])
        result, _events = self.run_account_route(due=True, maintenance_error="fixture failure")
        self.assertIn("retry sudo make run-fast if preflight reports repair due", self.route_errors)
        self.assertNotIn("ACCEPT_KNOWN_ADVISORIES", self.route_errors)

    def test_an_advisory_pending_setup_names_the_override_wherever_status_stops(self):
        # Before the maintenance controller was ever published, and with
        # packages or root state also due, the repair is the override: plain
        # sudo make run-fast would stop at the same advisory.
        import channel
        import root_work_status
        self.assertEqual(root_work_status.KNOWN_ADVISORY_PENDING, channel.KNOWN_ADVISORY_ERROR)
        pending = b"Maintenance publication failed: " + channel.KNOWN_ADVISORY_ERROR.encode() + b"\n"

        def read_record(path, **_limits):
            return pending if path == Path("/var/lib/seeddesk/root-setup-pending-v1") else None

        for packages_due, selected in ((3, True), (0, FileNotFoundError()), (0, True)):
            with self.subTest(packages_due=packages_due, selected=selected), \
                    patch_work_status(root_work_status, packages_return=packages_due,
                                      protected_side_effect=read_record, selected_side_effect=[selected]):
                answer = root_work_status.status(ROOT, "development")
            self.assertTrue(answer.due)
            self.assertIn("The last root setup did not finish. Maintenance publication failed: a dependency has a "
                          "known security advisory. Update to the newest SeedDesk commit, or finish it at your own "
                          "risk with sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1.", answer.reason)
            self.assertNotIn("Run sudo make run-fast", answer.reason)

    def test_an_unreadable_audit_set_closes_and_stays_pending_with_its_own_override(self):
        import channel
        import root_work_status
        self.assertEqual(root_work_status.UNREADABLE_AUDIT_PENDING, channel.UNREADABLE_AUDIT_ERROR)
        result, events = self.run_account_route(due=True, maintenance_error=channel.UNREADABLE_AUDIT_ERROR)
        self.assertEqual(result, 1)
        self.assertIn("or finish setup at your own risk with sudo make run-fast ACCEPT_UNREADABLE_AUDITS=1.",
                      self.route_errors)
        self.assertNotIn("ACCEPT_KNOWN_ADVISORIES", self.route_errors)
        pending = b"Maintenance publication failed: " + channel.UNREADABLE_AUDIT_ERROR.encode() + b"\n"
        self.assertIn(pending.strip(), events[-1][2])

        def read_record(path, **_limits):
            return pending if path == Path("/var/lib/seeddesk/root-setup-pending-v1") else None

        with patch_work_status(root_work_status, packages_return=3,
                               protected_side_effect=read_record, selected_side_effect=[True]):
            answer = root_work_status.status(ROOT, "development")
        self.assertTrue(answer.due)
        self.assertIn("or finish it at your own risk with sudo make run-fast ACCEPT_UNREADABLE_AUDITS=1.",
                      answer.reason)
        self.assertNotIn("Run sudo make run-fast", answer.reason)

    def test_refresh_failure_keeps_reboot_work_then_fails(self):
        result, events = self.run_account_route(due=True, reboot=True, maintenance_error="fixture failure")
        self.assertEqual(result, 1)
        self.assertEqual(events[-2], "finish")
        self.assertEqual(events[-1][0:2], ("pending-write", setup.SETUP_PENDING))
        self.assertFalse(any(event[0] == "pending-remove" for event in events if isinstance(event, tuple)))
        result, events = self.run_account_route(due=True)
        self.assertEqual(result, 0)
        self.assertEqual(events[-1], "finish")

    def test_apparmor_userns_profile_status_distinguishes_disabled_loaded_and_failed(self):
        uid = os.geteuid()
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            enabled = host / setup.APPARMOR_ENABLED_PARAMETER.lstrip("/")
            profiles = host / setup.APPARMOR_PROFILES_PATH.lstrip("/")
            profile_file = host / setup.USERNS_PROFILE_PATH.lstrip("/")
            parser = host / "usr/sbin/apparmor_parser"
            with patch.object(setup, "userns_profile_loaded", side_effect=self.userns_profile_loaded):
                # Absent or "N" means AppArmor is genuinely disabled: profile is not due.
                self.assertFalse(setup.apparmor_enabled(host))
                self.assertTrue(setup.userns_profile_loaded(host))
                setup.ensure_userns_profile(host, owner=uid)

                enabled.parent.mkdir(parents=True)
                atomic_file.write_text(enabled, "N\n")
                self.assertFalse(setup.apparmor_enabled(host))
                self.assertTrue(setup.userns_profile_loaded(host))
                setup.ensure_userns_profile(host, owner=uid)

                # Enabled ("Y") without readable profiles or without seeddesk-host-userns is NOT loaded.
                atomic_file.write_text(enabled, "Y\n")
                self.assertTrue(setup.apparmor_enabled(host))
                self.assertFalse(setup.userns_profile_loaded(host))

                profiles.parent.mkdir(parents=True)
                atomic_file.write_text(profiles, "other-profile (enforce)\n")
                self.assertFalse(setup.userns_profile_loaded(host))

                # Missing profile file fails clearly.
                with self.assertRaisesRegex(ValueError, "namespace permission could not be loaded"):
                    setup.ensure_userns_profile(host, owner=uid)

                # Present profile + failing parser raises ValueError instead of swallowing.
                profile_file.parent.mkdir(parents=True)
                atomic_file.write_text(profile_file, "profile seeddesk-host-userns {}\n")
                profile_file.chmod(0o644)
                parser.parent.mkdir(parents=True)
                atomic_file.write_text(parser, "#!/bin/sh\necho 'parser broken' >&2\nexit 1\n")
                parser.chmod(0o755)
                with self.assertRaisesRegex(ValueError, "parser broken"):
                    setup.ensure_userns_profile(host, owner=uid)

                # Working parser loads the profile and satisfies the kernel profile check.
                staged_profiles = str(profiles) + ".new"
                atomic_file.write_text(
                    parser,
                    f"#!/bin/sh\nprintf 'seeddesk-host-userns (unconfined)\\n' > {staged_profiles!r} && mv -- {staged_profiles!r} {str(profiles)!r}\n",  # atomic-write: exempt sibling write before rename
                )
                parser.chmod(0o755)
                setup.ensure_userns_profile(host, owner=uid)
                self.assertTrue(setup.userns_profile_loaded(host))

    def test_unloaded_userns_profile_keeps_setup_due_and_reloads_on_retry(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pending = root / "protected/root-setup-pending-v1"
            account, options = self._account(), self._options()
            loaded = {"ok": False}
            with self._setup_run_harness(
                root, pending_path=pending, checkout_records=root / "protected/accounts", anchor_writes=False,
                # Even if package status reports due=False, an unloaded profile must not say "current".
                request_side_effect=lambda _c, op, **_k: dict(due=pending.exists(), package_due=False) if op == "status" else {},
                with_locks=False,
            ) as h:
                h.stack.enter_context(patch.object(setup, "userns_profile_loaded", side_effect=lambda *_a, **_k: loaded["ok"]))
                h.stack.enter_context(patch.object(setup.os.path, "lexists", return_value=True))
                ensure_profile = h.stack.enter_context(patch.object(
                    setup, "ensure_userns_profile",
                    side_effect=ValueError("SeedDesk namespace permission could not be loaded"),
                ))
                with self.assertRaisesRegex(ValueError, "namespace permission could not be loaded"):
                    setup.run(None, account, options, root)
                self.assertTrue(pending.exists(), "failed AppArmor load must leave SETUP_PENDING behind")
                self.assertIn(b"namespace permission could not be loaded", pending.read_bytes())

                # On retry after AppArmor is repaired, setup reloads the profile and clears SETUP_PENDING.
                ensure_profile.side_effect = lambda: loaded.__setitem__("ok", True)
                self.assertEqual(setup.run(None, account, options, root), 0)
                self.assertTrue(loaded["ok"])
                self.assertFalse(pending.exists())

    def test_archive_repair_forces_package_due_and_commits_staged_before_clearing_setup_pending(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pending = root / "protected/root-setup-pending-v1"
            account, options = self._account(), self._options()
            events = []
            real_write, real_remove = publication.write, publication.remove
            def write(path, data, mode):
                events.append(("write", str(path)))
                return real_write(path, data, mode, owner=os.geteuid(), anchor=root)
            def remove(path):
                events.append(("remove", str(path)))
                return real_remove(path, owner=os.geteuid(), anchor=root)
            def fake_apply(_channel, _account, _directory, _backend, *, package_due, staged=None):
                events.append(("apply_prepared", package_due))
                if staged is not None:
                    staged["candidate"] = "staged-token"
                return False, ""
            def fake_commit(candidate, _account, *, operation_lock_fn):
                events.append(("commit_staged", candidate, operation_lock_fn is setup.operation_lock))
                return True
            with self._setup_run_harness(
                root, pending_path=pending, checkout_records=root / "protected/accounts",
                write_side_effect=write, remove_side_effect=remove,
                request_side_effect=lambda _c, op, **_k: dict(due=False, package_due=False) if op == "status" else {},
                fixed_side_effect=lambda _p, args, **_k: events.append(("fixed", args[0])) or types.SimpleNamespace(returncode=0),
                apply_prepared_side_effect=fake_apply,
            ) as h:
                h.stack.enter_context(patch.object(setup.root_states, "needs_archive_repair", return_value=True))
                h.stack.enter_context(patch.object(setup.root_states, "commit_staged", side_effect=fake_commit))
                self.assertEqual(setup.run(None, account, options, root), 0)
            self.assertIn(("apply_prepared", True), events)
            self.assertIn(("commit_staged", "staged-token", True), events)
            self.assertLess(events.index(("fixed", "--reconcile-background-work")),
                            events.index(("commit_staged", "staged-token", True)))
            self.assertLess(events.index(("commit_staged", "staged-token", True)),
                            events.index(("remove", str(pending))))

    def test_apply_prepared_splits_lock_phases_and_discards_staged_on_error(self):
        with tempfile.TemporaryDirectory() as temporary:
            stage = Path(temporary)
            archive = stage / "seeddesk-host-install.deb"
            atomic_file.write_bytes(archive, b"fixture")
            events = []

            class TrackLock:
                def __enter__(self):
                    events.append("lock-enter")
                    return Mock()
                def __exit__(self, *_exc):
                    events.append("lock-exit")
                    return False

            candidate = types.SimpleNamespace(staging_dir=stage / "candidate")
            def request(_channel, operation, **_fields):
                if operation == "check":
                    raise OSError("check failed")
                return {"targets": []}
            with self._apply_prepared_harness(
                temporary, request_side_effect=request, receive=(archive,),
                operation_lock_side_effect=lambda _a: TrackLock(),
                fixed_side_effect=AssertionError("setup runs no maintenance operation"),
                patch_verify_payload=True, with_stderr=True,
            ) as h:
                h.stack.enter_context(patch.object(setup.root_states, "begin_setup_mutation",
                                                   side_effect=lambda *a, **k: events.append("begin") or "mutation"))
                h.stack.enter_context(patch.object(setup.root_states, "reconcile_phase_b",
                                                   side_effect=lambda *a, **k: events.append("reconcile")))
                h.stack.enter_context(patch.object(setup.root_states, "stage_candidate",
                                                   side_effect=lambda *a, **k: events.append("stage") or candidate))
                discard = h.stack.enter_context(patch.object(setup.root_states, "discard_staged",
                                                             side_effect=lambda c: events.append(("discard", c))))
                staged = {}
                with self.assertRaisesRegex(OSError, "check failed"):
                    setup.apply_prepared(None, self._account("fixture"), stage, "dpkg", package_due=True, staged=staged)
                self.assertEqual(staged, {})
                discard.assert_called_once_with(candidate)
                # Providers lock, then Lock phase A exits after its mutation begins,
                # then phase B re-enters, reconciles and stages.
                self.assertEqual(events, ["lock-enter", "lock-exit", "lock-enter", "begin", "lock-exit",
                                          "lock-enter", "reconcile", "stage", "lock-exit", ("discard", candidate)])

    def test_run_steps_discards_staged_candidate_when_commit_staged_raises(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            pending = root / "protected/root-setup-pending-v1"
            account, options = self._account(), self._options()
            discarded = []
            def fake_apply(_channel, _account, _directory, _backend, *, package_due, staged=None):
                if staged is not None:
                    staged["candidate"] = "staged-token"
                return False, ""
            with self._setup_run_harness(
                root, pending_path=pending, checkout_records=root / "protected/accounts", anchor_writes=False,
                request_side_effect=lambda _c, op, **_k: dict(due=True, package_due=True) if op == "status" else {},
                apply_prepared_side_effect=fake_apply,
            ) as h:
                h.stack.enter_context(patch.object(setup.root_states, "commit_staged", side_effect=OSError("commit interrupted")))
                h.stack.enter_context(patch.object(setup.root_states, "discard_staged", side_effect=discarded.append))
                with self.assertRaisesRegex(OSError, "commit interrupted"):
                    setup.run(None, account, options, root)
            self.assertEqual(discarded, ["staged-token"])
