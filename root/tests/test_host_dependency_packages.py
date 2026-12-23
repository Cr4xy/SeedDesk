"""Native claim and transaction fixtures; no package tool or real host identity."""

from contextlib import contextmanager
from dataclasses import replace
import errno
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import selectors
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from root_test_fixture import (
    ROOT,
    assemblable,
    completed,
    load_module,
    patch_work_status,
    seed_fake_census,
    seed_fake_spawner,
    write_hook_recorder,
)

import atomic_file
import host_dependency_packages as packages
import host_power_access
import host_requirements
import root_work_status
from host_python_package import HostPackageSources, PythonPackageSources, collect_payload_modes

pacman = host_requirements.BACKENDS["pacman"]

ACCOUNT = host_power_access.Account("seedtest", 1000)


def _copy_declaration(root: Path, declaration) -> None:
    for source in (str(declaration.source), *(item["source"] for item in declaration.declarations(ROOT))):
        target = root / source
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(target, (ROOT / source).read_bytes())


class RootWorkStatusTests(unittest.TestCase):
    def test_protected_record_searches_private_ancestors_without_listing_them(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private = root / "private"
            private.mkdir()
            record = private / "record"
            atomic_file.write_bytes(record, b"handover\n")
            record.chmod(0o644)
            actual_open = os.open

            def fixture_open(path, flags, **arguments):
                # Keep the real descriptor walk and its permission checks, but
                # anchor the fixed absolute host path in this isolated fixture.
                return actual_open(root if path == "/" else path, flags, **arguments)

            private.chmod(0o111)
            try:
                with patch.object(root_work_status.os, "open", side_effect=fixture_open):
                    path = Path("/private/record")
                    self.assertEqual(root_work_status.protected_record(path, owner=os.geteuid()), b"handover\n")
                    self.assertIsNone(root_work_status.protected_record(Path("/private/missing"), owner=os.geteuid()))
                    record.chmod(0o666)
                    with self.assertRaisesRegex(ValueError, "unsafe host record"):
                        root_work_status.protected_record(path, owner=os.geteuid())
            finally:
                private.chmod(0o700)

    def test_package_due_stops_before_home_or_capability_work(self):
        with patch_work_status(root_work_status, packages_return=3,
                               selected_side_effect=AssertionError("package comes first")):
            result = root_work_status.status(ROOT, "install")
        self.assertTrue(result.package_due)
        self.assertIn("sudo make run-fast", result.reason)

    def test_a_due_development_claim_names_the_same_sudo_command(self):
        # make run and make run-fast check the development claim, and
        # sudo make run-fast installs it as sudo make run does.
        with patch_work_status(root_work_status, packages_return=3, patch_selected=False):
            result = root_work_status.status(ROOT, "development")
        self.assertTrue(result.package_due)
        self.assertIn("sudo make run-fast", result.reason)

    def test_stale_unlock_policy_is_root_work_and_pending_upgrade_is_not(self):
        for policy_current in (False, True):
            with patch_work_status(
                root_work_status,
                maintenance_ready=True,
                checkout_recorded=True,
                installed_query=completed(b"Run sudo make run-fast.", b"", 0 if policy_current else 3),
                spawner_versions=("new", "old"),
            ) as mocks:
                result = root_work_status.status(ROOT, "install")
            self.assertEqual(result.due, not policy_current)
            self.assertEqual(result.policy_due, not policy_current)
            if policy_current:
                self.assertTrue(result.pending)
                self.assertIn("log out of SeedDesk", result.reason)
                self.assertNotIn("close the apps", result.reason)
            else:
                self.assertIn("sudo make run-fast", result.reason)
            mocks.installed_query.assert_called_once_with("--unlock-policy-status")

    def test_an_account_host_without_its_checkout_record_needs_root_setup(self):
        # The fixed console opener cannot start a login without this record.
        with patch_work_status(root_work_status, maintenance_ready=True,
                               installed_query_side_effect=AssertionError("setup is already due")) as mocks:
            answer = root_work_status.status(ROOT, "install")
        self.assertTrue(answer.due)
        self.assertTrue(answer.selected)
        self.assertIn("checkout", answer.reason)
        self.assertIn("Run sudo make run-fast", answer.reason)
        mocks.protected_record.assert_called_with(Path(f"/var/lib/seeddesk/accounts/{os.getuid()}"), limit=4096)
        with patch.object(root_work_status, "protected_record", return_value=b"/home/fixture/SeedDesk\n"):
            self.assertTrue(root_work_status.checkout_recorded(1000))
        # An earlier installation's private directory hides an existing record.
        with patch.object(root_work_status, "protected_record", side_effect=PermissionError):
            self.assertTrue(root_work_status.checkout_recorded(1000))
        with patch.object(root_work_status, "protected_record", side_effect=ValueError("unsafe host record")), \
                self.assertRaisesRegex(ValueError, "unsafe host record"):
            root_work_status.checkout_recorded(1000)

    def test_missing_root_component_is_package_work_without_a_launch_fallback(self):
        with patch_work_status(root_work_status, selected_side_effect=FileNotFoundError,
                               installed_query_side_effect=AssertionError("missing root code cannot choose a launch")):
            answer = root_work_status.status(ROOT, "install")
        self.assertTrue(answer.package_due)
        self.assertIn("sudo make run-fast", answer.reason)
        self.assertIn("Logins continue", answer.reason)

    def test_mode_uses_the_exact_installed_reader_and_damage_never_downgrades(self):
        with patch.object(root_work_status, "installed_query", return_value=completed(b"account-v1\n", b"")) as query:
            self.assertTrue(root_work_status.account_selected())
            query.assert_called_once_with("--broker-launch-mode")
        for code, output in [(0, b"legacy\n"), (0, b"legacy-rollback\n"), (1, b"account-v1\n"), (0, b"broken"), (0, b"account-v1")]:
            with patch.object(root_work_status, "installed_query", return_value=completed(output, b"", code)), self.assertRaises(ValueError):
                root_work_status.account_selected()

    def test_pending_upgrade_compares_installed_and_live_running_versions(self):
        installed_path = Path(root_work_status.seeddesk_locations.resolve("SPAWNER_MARKER_PATH"))
        running_path = Path(root_work_status.seeddesk_locations.resolve("SPAWNER_RUNNING_PATH"))
        new, old = b"a" * 64, b"b" * 64
        records = {installed_path: b"1\n" + new + b"\n", running_path: b"1\n" + old + b"\n42\n999\n/user.slice/session-1.scope\n"}
        read = lambda path, **kw: records.get(path)
        process = lambda pid: "42 (guarded program) " + " ".join(["0"] * 19 + ["999"])
        self.assertEqual(root_work_status.spawner_versions(read, process), (new.decode(), old.decode()))
        self.assertEqual(root_work_status.spawner_versions(read, lambda pid: "42 (reused) " + " ".join(["0"] * 20)), (new.decode(), None))

def package_source_audit(root=ROOT, transform=lambda claim: claim):
    """Exercise real assembly and retain declared byte provenance, without
    native compilation or a package transaction. The Rust real-tree closure
    test consumes this result and independently checks every input it names.
    """
    texts = []
    python = []
    standing_sources = set()
    root_sources = set()
    original_text = HostPackageSources.read
    original_python = PythonPackageSources.read

    def read_text(declaration, checkout, **values):
        result = original_text(declaration, checkout, **values)
        standing_sources.add(str(declaration.source))
        root_sources.add(str(declaration.source))
        items = declaration.declarations(checkout)
        for item in items:
            standing_sources.add(item["source"])
            if item["root"]:
                root_sources.add(item["source"])
        for path, text in result:
            inputs = [item for item in items
                      if item["path"].replace("__DESKTOP_UID__", str(ACCOUNT.uid)) == path]
            assert inputs, f"unmapped host package file: {path}"
            texts.append((path, text, all(item["root"] for item in inputs),
                          str(declaration.source)))
        return result

    def read_python(declaration, checkout):
        result = original_python(declaration, checkout)
        for path, text in result:
            standing_sources.add(str(path))
            root_sources.add(str(path))
            python.append(text)
        return result

    with patch.object(HostPackageSources, "read", read_text), patch.object(PythonPackageSources, "read", read_python):
        for profile in ("ubuntu-24.04", "arch"):
            claim = transform(packages.claims(host_requirements.load(root, profile=profile),
                "install", root=root, account=ACCOUNT)[0])
            for path, content in claim.files:
                # Vendor system units, udev/polkit/sysctl programs and Python
                # execute as root. The console entry runs after runuser drops
                # credentials, the saved-build CLI runs as the account, and native
                # source custody is tested by the Rust walk.
                runs_root = (path.endswith(".py") or path.startswith((
                    "usr/lib/systemd/system/", "usr/lib/udev/", "usr/share/polkit-1/", "usr/lib/sysctl.d/",
                    "etc/apparmor.d/", "usr/lib/apparmor/", "etc/sudoers.d/", "etc/tmpfiles.d/", "usr/lib/tmpfiles.d/"))
                    or claim.payload_mode(path) & 0o111 and path not in (
                        packages.host_console_login.ENTRY_PATH,
                        packages.host_saved_builds.CLI_PATH,
                        packages.host_spawner.EXECUTABLE,
                        packages.host_privileged_service.CENSUS_LIBRARY))
                if runs_root:
                    assert (any(p == path and text == content and root for p, text, root, _ in texts)
                            or path.endswith(".py") and content in python), f"undeclared root payload: {path}"
            for name, content in claim.maintainer_scripts:
                assert any(p == name and text == content and root for p, text, root, _ in texts), f"undeclared maintainer script: {name}"
            if claim.backend == "pacman":
                script = claim.install_script
                expected = "".join(text for path, text, root, declaration in texts
                    if declaration == str(host_requirements.PACMAN_HOOKS.source)
                    and (path in dict(claim.maintainer_scripts) or path == "post_upgrade"))
                assert script == expected, "undeclared pacman maintainer wrapper"
    return {"standing": sorted(standing_sources), "root": sorted(root_sources)}


class DeclaredHostSourcesTests(unittest.TestCase):
    def test_account_power_tooling_and_installed_configuration_keep_nss_identity(self):
        for uid, sudo_user, expected in ((0, "desktop", "desktop"),
                                         (1000, "another", "session")):
            entry = SimpleNamespace(pw_name=expected, pw_uid=1000)
            with self.subTest(uid=uid), patch.dict(os.environ, {"SUDO_USER": sudo_user}), \
                    patch.object(host_power_access.os, "geteuid", return_value=uid), \
                    patch("pwd.getpwnam", return_value=entry) as by_name, \
                    patch("pwd.getpwuid", return_value=entry) as by_uid:
                account = host_power_access.invoking_account()
                self.assertEqual(account, host_power_access.Account(expected, 1000))
                if uid == 0:
                    by_name.assert_called_once_with(sudo_user)
                    by_uid.assert_not_called()
                else:
                    by_uid.assert_called_once_with(uid)
                    by_name.assert_not_called()
            payload = dict(host_power_access.files(ROOT, account))
            self.assertEqual(json.loads(payload["usr/lib/seeddesk/host-power-access.json"]),
                             {"version": 1, "user": expected, "uid": 1000})

    @contextmanager
    def _manifest_root(self, **files: str):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "root").mkdir()
            for name, text in files.items():
                atomic_file.write_text(root / "root" / name, text)
            yield root, root / "root/manifest.json", HostPackageSources("root/manifest.json")

    def test_pacman_wrapper_source_updates_the_due_version_from_the_selected_tree(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            _copy_declaration(root, host_requirements.PACMAN_HOOKS)
            claim = packages.Claim("seeddesk-host-install", "install", (), (),
                (("postinst", "#!/bin/sh\nexit 0\n"),), backend="pacman", native_root=root)
            before = claim.version
            target = root / "root/package/pacman/post_upgrade"
            atomic_file.write_text(target, target.read_text() + "# changed root wrapper\n")
            self.assertNotEqual(claim.version, before)
            self.assertTrue(claim.install_script.endswith("# changed root wrapper\n"))

    def test_declared_executable_and_apparmor_policy_keep_modes_in_both_backends(self):
        with self._manifest_root(helper="#!/bin/sh\nexec true\n",
                                 profile="profile fixture-userns { userns, }\n") as (root, source, declaration):
            atomic_file.write_text(source, json.dumps({"version": 1, "files": [
                {"source": "root/helper", "path": "usr/lib/seeddesk/fixture-userns", "root": True, "mode": 0o755},
                {"source": "root/profile", "path": "etc/apparmor.d/fixture-userns", "root": True}]}))

            @collect_payload_modes
            def assemble(backend):
                return (packages.Claim("seeddesk-host-install", "install", (), declaration.read(root), backend=backend),)

            for backend in ("dpkg", "pacman"):
                claim = assemble(backend)[0]
                self.assertEqual(claim.payload_mode("usr/lib/seeddesk/fixture-userns"), 0o755)
                self.assertEqual(claim.payload_mode("etc/apparmor.d/fixture-userns"), 0o644)
                self.assertNotEqual(claim.version, replace(claim, file_modes=()).version)
                output = root / backend
                if backend == "dpkg":
                    staging = packages.host_requirements.BACKENDS["dpkg"].stage_claim(claim, output)
                    for path, _ in claim.files:
                        self.assertEqual((staging / path).stat().st_mode & 0o777, claim.payload_mode(path))
                else:
                    with tarfile.open(packages.build(claim, output)) as archive:
                        for path, _ in claim.files:
                            self.assertEqual(archive.getmember(path).mode, claim.payload_mode(path))

    @staticmethod
    def installed_support(name):
        # The package ships these modules beside the DDC helper, which imports
        # them by these names; load them without replacing the tooling copies.
        return load_module("installed_" + name, ROOT / "root/package/power" / (name + ".py"), register=False)

    def test_root_power_support_preserves_publication_and_unlock_semantics(self):
        locking = self.installed_support("lock_context")
        self.assertEqual([purpose.value for purpose in locking.LockPurpose],
                         ["host_backlight_access", "host_ddc_access"])
        for fail in (False, True):
            with patch.object(locking.fcntl, "flock") as flock:
                try:
                    with locking.held_flock(17, locking.LockMode.EXCLUSIVE,
                                           purpose=locking.LockPurpose.HOST_DDC_ACCESS):
                        if fail:
                            raise ValueError("fixture failure")
                except ValueError:
                    pass
                self.assertEqual([call.args for call in flock.call_args_list], [
                    (17, locking.fcntl.LOCK_EX), (17, locking.fcntl.LOCK_UN)])
        with tempfile.TemporaryDirectory() as temporary:
            target = Path(temporary) / "record"
            atomic_file = self.installed_support("atomic_file")
            atomic_file.write_text(target, "before")
            target.chmod(0o640)
            with self.assertRaises(ValueError):
                with atomic_file.replacing(target) as stream:
                    stream.write("partial")
                    self.assertEqual(target.read_text(), "before")
                    raise ValueError("fixture failure")
            self.assertEqual(target.read_text(), "before")
            with atomic_file.replacing(target) as stream:
                stream.write("after")
            self.assertEqual((target.read_text(), target.stat().st_mode & 0o777), ("after", 0o640))
            self.assertEqual(list(target.parent.iterdir()), [target])

    def test_root_power_support_context_keeps_the_shared_diagnostic_schema(self):
        import lock_context as tooling
        locking = self.installed_support("lock_context")
        with patch.object(locking.time, "time_ns", return_value=1_000_000_000), \
                patch.object(locking.secrets, "token_hex", return_value="a" * 32):
            context = locking.acquisition_context(locking.LockPurpose.HOST_DDC_ACCESS,
                locking.LockMode.EXCLUSIVE, locking.LockProvenance.EXCLUSIVE_ACQUISITION)
            expected = tooling.acquisition_context(tooling.LockPurpose.HOST_DDC_ACCESS,
                tooling.LockMode.EXCLUSIVE, tooling.LockProvenance.EXCLUSIVE_ACQUISITION)
        self.assertEqual(context, expected)
        tooling.validate_context(context)
        self.assertEqual(locking.encoded_context(context), tooling.encoded_context(context))

    def test_root_lock_context_wrappers_enforce_closed_allowlists_and_staged_kit_isolation(self):
        import lock_context as tooling
        locking = self.installed_support("lock_context")
        self.addCleanup(lambda: sys.modules.pop("_seeddesk_setup_lock_context_core", None))
        with tempfile.TemporaryDirectory() as temporary:
            staged = Path(temporary) / "seeddesk-root-setup-fixture1"
            staged.mkdir()
            atomic_file.write_bytes(staged / "lock_context.py", (ROOT / "root/setup/lock_context.py").read_bytes())
            # A staged root setup kit without its declared core file must fail closed.
            with self.assertRaises(FileNotFoundError):
                load_module("staged_missing_core_lock_context", staged / "lock_context.py", register=False)
            atomic_file.write_bytes(staged / "lock_context_core.py", (ROOT / "root/package/power/lock_context.py").read_bytes())
            setup_locks = load_module("staged_kit_lock_context", staged / "lock_context.py", register=False)
        self.assertEqual([purpose.value for purpose in setup_locks.LockPurpose], ["launcher_launch"])
        setup_ctx = setup_locks.acquisition_context(
            setup_locks.LockPurpose.LAUNCHER_LAUNCH,
            setup_locks.LockMode.EXCLUSIVE,
            setup_locks.LockProvenance.EXCLUSIVE_ACQUISITION,
        )
        ddc_ctx = locking.acquisition_context(
            locking.LockPurpose.HOST_DDC_ACCESS,
            locking.LockMode.EXCLUSIVE,
            locking.LockProvenance.EXCLUSIVE_ACQUISITION,
        )
        with self.assertRaises(ValueError):
            setup_locks.validate_context(ddc_ctx)
        with self.assertRaises(ValueError):
            locking.validate_context(setup_ctx)
        with self.assertRaises(TypeError):
            setup_locks.acquire_flock(17, setup_locks.LockMode.EXCLUSIVE, blocking=False, purpose=locking.LockPurpose.HOST_DDC_ACCESS)
        for mod, ctx in ((locking, ddc_ctx), (setup_locks, setup_ctx), (tooling, ddc_ctx)):
            with self.assertRaises(TypeError):
                mod.validate_context(ctx, purpose_type=str)
            with self.assertRaises(TypeError):
                mod.acquire_flock(17, mod.LockMode.EXCLUSIVE, blocking=False, purpose="arbitrary", purpose_type=str)
            self.assertEqual(mod.held_flock.__name__, "held_flock")
            self.assertIn("LOCK_UN", mod.held_flock.__doc__ or "")

    def test_managed_media_policy_is_package_owned_with_scratch_root_provenance(self):
        declaration = HostPackageSources("root/package/media-access.json")
        wanted = declaration.read(ROOT)
        paths = {path for path, _ in wanted}
        self.assertEqual(paths, {
            "etc/wireplumber/main.lua.d/89-seeddesk-managed-client.lua",
            "etc/wireplumber/wireplumber.conf.d/90-seeddesk-managed-client.conf",
            "usr/share/wireplumber/scripts/seeddesk-managed-client.lua"})
        for backend in ("dpkg", "pacman"):
            claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
            self.assertTrue(paths <= dict(claim.files).keys())
            for path, text in wanted:
                self.assertEqual(dict(claim.files)[path], text)
                self.assertEqual(claim.payload_mode(path), 0o644)
            media = replace(claim, files=wanted)
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                for path, text in wanted:
                    target = root / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    atomic_file.write_text(target, text)
                def owner_query(command, **_):
                    good = (f"seeddesk-host-install: {command[-1]}\n" if backend == "dpkg" else "seeddesk-host-install\n")
                    return subprocess.CompletedProcess(command, 0, good)
                with patch.object(packages.subprocess, "run", side_effect=owner_query):
                    packages.verify_host_files((media,), root)
                with patch.object(packages.subprocess, "run", return_value=completed("other-package\n")):
                    with self.assertRaises(host_requirements.RequirementsError):
                        packages.verify_host_files((media,), root)
                target = root / wanted[0][0]
                target.unlink()
                target.symlink_to(root / "absent")
                with self.assertRaisesRegex(host_requirements.RequirementsError, "not a regular file"):
                    packages.verify_host_files((media,), root)
        # Removing the install claim through either native backend owns these files;
        # no restart, account
        # database edit, or ad-hoc policy deletion is added to maintainer hooks.
        sources = package_source_audit()
        self.assertIn("root/package/media-access/seeddesk-managed-client.lua", sources["root"])

    def test_real_package_root_payloads_have_declared_byte_provenance(self):
        sources = package_source_audit()
        self.assertIn("root/package/power/lock_context.py", sources["root"])
        self.assertNotIn("root/scripts/lock_context.py", sources["root"])
        self.assertIn("root/package/console/console-login", sources["standing"])
        self.assertNotIn("root/package/console/console-login", sources["root"])

    def test_inline_root_payloads_and_maintainer_text_fail_the_audit(self):
        for path in ("usr/lib/seeddesk/new-helper.py", "usr/lib/systemd/system/new.service",
                     "usr/lib/udev/rules.d/new.rules", "usr/share/polkit-1/rules.d/new.rules",
                     "usr/share/polkit-1/actions/new.policy", "etc/apparmor.d/new-profile",
                     "etc/sudoers.d/new-policy", "usr/lib/tmpfiles.d/new.conf"):
            with self.subTest(path=path), self.assertRaisesRegex(AssertionError, "undeclared root payload"):
                package_source_audit(transform=lambda claim: replace(claim, files=(*claim.files, (path, "new root code"))))
        with self.assertRaisesRegex(AssertionError, "undeclared root payload"):
            package_source_audit(transform=lambda claim: replace(claim,
                files=(*claim.files, ("usr/lib/seeddesk/new-executable", "#!/bin/sh\nexit 0\n")),
                file_modes=(("usr/lib/seeddesk/new-executable", 0o755),)))
        with self.assertRaisesRegex(AssertionError, "undeclared maintainer script"):
            package_source_audit(transform=lambda claim: replace(claim, maintainer_scripts=(("postinst", "inline root code"),)))

    def test_manifest_refuses_unsafe_paths_missing_sources_and_unknown_fields(self):
        with self._manifest_root() as (root, source, declaration):
            for entry in ({"source": "../escape", "path": "usr/lib/helper", "root": True},
                          {"source": "root/helper", "path": "/escape", "root": True},
                          {"source": "root/helper", "path": "usr/lib/helper", "root": 1},
                          {"source": "root/helper", "path": "usr/lib/helper", "root": True, "mode": 0o4755},
                          {"source": "root/helper", "path": "usr/lib/helper", "root": True, "template": None},
                          {"source": "root/helper", "path": "usr/lib/helper", "root": True, "extra": True}):
                atomic_file.write_text(source, json.dumps({"version": 1, "files": [entry]}))
                with self.subTest(entry=entry), self.assertRaises(ValueError):
                    declaration.read(root)
            atomic_file.write_text(source, json.dumps({"version": 1, "files": [
                {"source": "root/missing", "path": "usr/lib/helper", "root": True}]}))
            with self.assertRaises(FileNotFoundError):
                declaration.read(root)

    def test_desktop_account_grants_need_a_root_only_file_and_the_account_uid(self):
        with self._manifest_root(helper='#!/bin/sh\nexec "$@"\n') as (root, source, declaration):
            granted = {"source": "root/helper", "path": "usr/lib/seeddesk/helper", "root": True,
                       "mode": 0o700, "desktop_account_access": "r-x"}
            for entry in ({**granted, "mode": 0o755}, {**granted, "mode": 0o644},
                          {key: value for key, value in granted.items() if key != "desktop_account_access"},
                          {key: value for key, value in granted.items() if key != "mode"},
                          {**granted, "desktop_account_access": "rwx"}, {**granted, "desktop_account_access": "-wx"},
                          {**granted, "desktop_account_access": True}, {**granted, "root": False}):
                atomic_file.write_text(source, json.dumps({"version": 1, "files": [entry]}))
                with self.subTest(entry=entry), self.assertRaises(ValueError):
                    declaration.read(root, DESKTOP_UID="1000")
            atomic_file.write_text(source, json.dumps({"version": 1, "files": [granted]}))
            for uid in (None, "0", "4294967295", "-5", "1e3", " 1000", "١٠٠٠"):
                values = {} if uid is None else {"DESKTOP_UID": uid}
                with self.subTest(uid=uid), self.assertRaisesRegex(ValueError, "numeric DESKTOP_UID"):
                    declaration.read(root, **values)

            @collect_payload_modes
            def assemble(uid):
                return (packages.Claim("seeddesk-host-install", "install", (), declaration.read(root, DESKTOP_UID=uid)),)

            claim = assemble("1000")[0]
            self.assertEqual(claim.payload_mode("usr/lib/seeddesk/helper"), 0o700)
            self.assertEqual(claim.file_access, (("usr/lib/seeddesk/helper", 1000, "r-x"),))
            # Another desktop account is another claim, so setup becomes due.
            self.assertNotEqual(assemble("1001")[0].version, claim.version)
            self.assertNotEqual(replace(claim, file_access=()).version, claim.version)
            # Fragments of one destination must agree on its grant.
            atomic_file.write_text(source, json.dumps({"version": 1, "files": [
                granted, {**granted, "desktop_account_access": "r--"}]}))
            with self.assertRaisesRegex(ValueError, "disagree on their desktop account grant"):
                assemble("1000")
            # Outside claim assembly nothing could carry a grant to an install hook.
            with self.assertRaisesRegex(ValueError, "only during claim assembly"):
                packages.access_hook_values(claim.files)

    def test_templates_preserve_literal_python_and_concatenate_fragments(self):
        with self._manifest_root(first="__ACCOUNT__\n", second="__ACCOUNT__\n") as (root, source, declaration):
            atomic_file.write_text(source, json.dumps({"version": 1, "files": [
                {"source": "root/first", "path": "postinst", "root": True},
                {"source": "root/second", "path": "postinst", "root": True, "template": False}]}))
            self.assertEqual(declaration.read(root, ACCOUNT='"fixture"'), (("postinst", '"fixture"\n__ACCOUNT__\n'),))
            with self.assertRaisesRegex(ValueError, "missing a value"):
                declaration.read(root)


def requirements(backend):
    return host_requirements.Requirements((
        host_requirements.Package("python", "install", "policy helpers"),
        host_requirements.Package("python", "install", "second use of one provider"),
        host_requirements.Package("gdb", "development", "diagnosis", minimum_version="12"),
    ), (), backend=backend)


# Every absolute program the assembled postinst and prerm start, with the
# recorder stub that stands in for it. A fragment that starts a new one must
# add it here; the command-position guard below fails until it does.
HOOK_ABSOLUTE_PROGRAMS = (
    ("/usr/bin/systemctl", "systemctl"),
    ("/usr/lib/systemd/systemd-sysctl", "systemd-sysctl"),
    ("/usr/bin/setfacl", "setfacl"),
    ("/usr/bin/python3 -I -B", "python3"),
    ("/usr/lib/seeddesk/spawner/seeddesk-spawner", "seeddesk-spawner"),
    ("/usr/sbin/apparmor_parser", "apparmor_parser"),
)
# The commands the hooks call by name. The hook's PATH holds only these stubs,
# so a command they look up but do not need (SELinux and AppArmor tools) is
# absent on every host.
HOOK_NAMED_PROGRAMS = ("systemctl", "systemd-run", "udevadm", "systemd-sysusers")
HOOK_PROFILE_LIST = "/sys/kernel/security/apparmor/profiles"
HOOK_COMMAND_POSITION_PATH = re.compile(r"(?:^|;|&&|\|\||\||!|\(|\bthen\b|\bdo\b|\belse\b)\s*(/[^\s;|&()'\"]+)")
CONSOLE_MASK = "systemctl mask --runtime seeddesk-login@.service"
CONSOLE_UNMASK = "systemctl unmask --runtime --no-reload seeddesk-login@.service"


def run_isolated_hook(test, text: str, command: list[str], *, systemctl_status: int = 0):
    """Run maintainer hook text with only recorder stubs reachable.

    Return the shell's result and each recorded call as `name arguments`.
    """
    with tempfile.TemporaryDirectory() as temporary:
        scratch = Path(temporary)
        named = scratch / "bin"
        calls = scratch / "calls"
        for name in HOOK_NAMED_PROGRAMS:
            write_hook_recorder(named / name, systemctl_status if name == "systemctl" else 0, with_cmd=True)
        for program, name in HOOK_ABSOLUTE_PROGRAMS:
            text = text.replace(program, str(write_hook_recorder(scratch / "programs" / name, with_cmd=True)))
        switches = (packages.namespace_hook_values(ROOT)["APPARMOR_ENABLED_PARAMETER"], HOOK_PROFILE_LIST, "/sys/fs/cgroup")
        for index, switch in enumerate(switches):
            text = text.replace(switch, str(scratch / f"absent-switch-{index}"))
        for host_path in (*(program for program, _ in HOOK_ABSOLUTE_PROGRAMS), *switches):
            test.assertNotIn(host_path, text)
        for line in text.splitlines():
            if line.lstrip().startswith("#"):
                continue
            for path in HOOK_COMMAND_POSITION_PATH.findall(line):
                test.assertTrue(path.startswith(f"{scratch}/"), f"the hook would start {path} on the host: {line}")
        result = subprocess.run([*command[:2], text, *command[2:]], env={"PATH": str(named), "HOOK_CALLS": str(calls)},
                                capture_output=True, text=True)
        test.assertNotIn("not found", result.stderr)
        recorded = calls.read_text().splitlines() if calls.exists() else []
    return result, [" ".join((Path(call.split(" ", 1)[0]).name, *call.split(" ", 1)[1:])) for call in recorded]


class NativeClaimTests(unittest.TestCase):
    def setUp(self):
        self.binary = seed_fake_spawner(self, packages.host_spawner)
        self.census = seed_fake_census(self, packages.host_privileged_service)

    def test_installed_only_detects_source_changes_without_live_account_repairs(self):
        claim = packages.Claim("seeddesk-host-install", "install", (), ())
        current = packages.InstalledClaim(claim.version, "")
        cases = [({}, 3), ({claim.name: current}, 0),
                 ({claim.name: replace(current, version="older")}, 3),
                 ({claim.name: replace(current, version="older", held=True)}, 4)]
        for present, expected in cases:
            with self.subTest(present=present), \
                    patch.object(packages.host_requirements, "load", return_value=requirements("dpkg")), \
                    patch.object(packages, "claims", return_value=(claim,)), \
                    patch.object(packages, "installed_claims", return_value=present), \
                    patch.object(packages, "check_effective_settings", side_effect=AssertionError("live repair is not root package identity")), \
                    patch.object(packages.host_device_groups, "missing", side_effect=AssertionError("account checks follow the split")):
                self.assertEqual(packages.main(["check", "--tier", "install", "--quiet", "--installed-only"]), expected)

    def expected_payload(self, path, content):
        if path == packages.host_spawner.EXECUTABLE:
            return self.binary.read_bytes()
        if path == packages.host_privileged_service.CENSUS_LIBRARY:
            return self.census.read_bytes()
        return content.encode()

    def test_arch_archive_matches_debian_payload_and_has_native_metadata(self):
        deb = packages.claims(requirements("dpkg"), "development", account=ACCOUNT)
        arch = packages.claims(requirements("pacman"), "development", pulse_drop_ins=True, account=ACCOUNT)
        self.assertEqual(deb[0].files, arch[0].files)
        self.assertEqual(deb[0].maintainer_scripts, arch[0].maintainer_scripts)
        self.assertEqual(arch[0].dependencies, ("python",))
        self.assertEqual(arch[1].dependencies, ("seeddesk-host-install", "gdb>=12"))
        self.assertEqual(arch[1].files, ())
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            for claim in arch:
                with self.subTest(tier=claim.tier), patch.object(packages.subprocess, "run") as native:
                    archive = packages.build(claim, output)
                    native.assert_not_called()
                    first = archive.read_bytes()
                    self.assertEqual(first, packages.build(claim, output).read_bytes())
                    self.assertTrue(archive.name.endswith(".pkg.tar.xz"))
                    self.assertEqual(archive.stat().st_mode & 0o777, 0o644)
                    with tarfile.open(archive, "r:xz") as tar:
                        leaves = {member.name for member in tar if member.isfile()}
                        expected = {".PKGINFO", ".MTREE", *(path for path, _ in claim.files)}
                        if claim.maintainer_scripts:
                            expected.add(".INSTALL")
                            self.assertEqual(tar.extractfile(".INSTALL").read().decode(), claim.install_script)
                        self.assertEqual(leaves, expected)
                        directories = {member.name for member in tar if member.isdir()}
                        private_roots = {"usr/lib/seeddesk", "usr/share/seeddesk"}
                        drop_ins = {"usr/lib/systemd/system/seeddesk.service.d",
                                    "usr/lib/systemd/system/sockets.target.d",
                                    "usr/lib/systemd/system/sysinit.target.d",
                                    f"usr/lib/systemd/system/user@{ACCOUNT.uid}.service.d",
                                    "etc/wireplumber",
                                    "etc/wireplumber/main.lua.d",
                                    "etc/wireplumber/wireplumber.conf.d"}
                        for directory in directories:
                            self.assertTrue(directory in drop_ins or any(directory == root or directory.startswith(root + "/")
                                                for root in private_roots), directory)
                            self.assertTrue(any(path.startswith(directory + "/") for path, _ in claim.files), directory)
                        for path, _ in claim.files:
                            for parent in Path(path).parents:
                                if parent.as_posix() in drop_ins or any(parent.as_posix() == root or parent.as_posix().startswith(root + "/")
                                       for root in private_roots):
                                    self.assertIn(parent.as_posix(), directories)
                        if claim.tier == "install":
                            for owned in ("etc/wireplumber", "etc/wireplumber/main.lua.d",
                                          "etc/wireplumber/wireplumber.conf.d",
                                          f"usr/lib/systemd/system/user@{ACCOUNT.uid}.service.d"):
                                self.assertIn(owned, directories)
                        for shared in ("etc", "usr", "usr/lib", "usr/share", "usr/lib/systemd",
                                       "usr/lib/systemd/system", "usr/share/polkit-1/rules.d"):
                            self.assertNotIn(shared, directories)
                        self.assertNotIn(packages.host_console_login.ENTRY_PATH, directories)
                        mtree = gzip.decompress(tar.extractfile(".MTREE").read()).decode()
                        self.assertTrue(mtree.startswith("#mtree\n"))
                        for path in directories:
                            self.assertIn(f"./{path} type=dir uid=0 gid=0 mode=755 time=0.0\n", mtree)
                        self.assertEqual({line.split()[0][2:] for line in mtree.splitlines() if "type=dir" in line}, directories)
                        for path in leaves - {".MTREE"}:
                            line = next(line for line in mtree.splitlines() if line.startswith("./" + path + " "))
                            self.assertIn("sha256digest=" + hashlib.sha256(tar.extractfile(path).read()).hexdigest(), line)
                        metadata = tar.extractfile(".PKGINFO").read().decode()
                        self.assertEqual(metadata, claim.pkginfo)
                        self.assertIn(".archive5.sha256.", claim.version)
                        expected_arch = os.uname().machine if claim.native_root else "any"
                        self.assertIn(f"arch = {expected_arch}\n", metadata)
                        self.assertIn(f"pkgver = {claim.version}\n", metadata)
                        self.assertEqual([line.removeprefix("depend = ") for line in metadata.splitlines()
                                          if line.startswith("depend = ")], list(claim.dependencies))
                        for member in tar:
                            self.assertEqual((member.uid, member.gid), (0, 0))
                            # libalpm metadata is 0644; payloads keep their declared modes.
                            self.assertEqual(member.mode, 0o755 if member.isdir() else
                                             0o644 if member.name.startswith(".") else claim.payload_mode(member.name))
                        for path, content in claim.files:
                            self.assertEqual(tar.extractfile(path).read(), self.expected_payload(path, content))

    def test_debian_staging_and_native_invocation_keep_the_original_contract(self):
        claim = packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0]
        identity = {"name": claim.name, "dependencies": claim.dependencies, "files": claim.files,
                    "maintainer_scripts": claim.maintainer_scripts, "file_modes": claim.file_modes,
                    "file_access": claim.file_access}
        digest = hashlib.sha256(json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        self.assertEqual(claim.version, "2.0+sha256." + digest)
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            def archive_tool(command, **kwargs):
                self.assertEqual(command, ["dpkg-deb", "--root-owner-group", "--build",
                                          str(output / claim.name), str(output / (claim.name + ".deb"))])
                self.assertTrue(kwargs["check"])
                staging = output / claim.name
                self.assertEqual((staging / "DEBIAN/control").read_text(), claim.control)
                for name, content in claim.maintainer_scripts:
                    self.assertEqual((staging / "DEBIAN" / name).read_text(), content)
                    self.assertEqual((staging / "DEBIAN" / name).stat().st_mode & 0o777, 0o755)
                for path, content in claim.files:
                    self.assertEqual((staging / path).read_bytes(), self.expected_payload(path, content))
                    self.assertEqual((staging / path).stat().st_mode & 0o777, claim.payload_mode(path))
                atomic_file.write_bytes(Path(command[-1]), b"fixture native archive")
            with patch.object(packages.subprocess, "run", side_effect=archive_tool) as native:
                archive = packages.build(claim, output)
            native.assert_called_once()
            self.assertEqual(archive.stat().st_mode & 0o777, 0o644)

    def test_an_installed_claim_with_direct_component_entries_is_replaced_on_every_backend(self):
        # The units now enter the component through /usr/bin/env, so SELinux
        # starts it in the service domain. An installed claim whose units
        # still start it directly carries another version, so setup finds it
        # due and the native package replaces those units; its postinst then
        # reloads systemd before it starts the login preparer's socket again.
        entry = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
        for backend in ("dpkg", "pacman", "dnf"):
            with self.subTest(backend=backend):
                claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
                units = [(path, content) for path, content in claim.files
                         if path.endswith(".service") and entry in content]
                self.assertTrue(units)
                for path, content in units:
                    for line in content.splitlines():
                        if line.startswith(("ExecStart=", "ExecStopPost=")) and entry in line:
                            self.assertIn("=/usr/bin/env " + entry, line, path)
                old = tuple((path, content.replace("=/usr/bin/env " + entry, "=" + entry))
                            for path, content in claim.files)
                self.assertNotEqual(old, claim.files)
                self.assertNotEqual(replace(claim, files=old).version, claim.version)
                postinst = dict(claim.maintainer_scripts).get("postinst", "")
                if backend == "dnf":
                    postinst = dict(packages.host_requirements.BACKENDS["dnf"].scriptlets(claim)).get("post", "")
                self.assertIn("systemctl daemon-reload", postinst)
                self.assertLess(postinst.index("systemctl daemon-reload"),
                                postinst.index("systemctl start seeddesk-login-preparer.socket"))

    def test_guest_policy_api_uses_guest_backend_without_querying_host(self):
        profile = host_requirements.load(ROOT, profile="arch")
        claim = packages.claims(profile, "install", account=ACCOUNT)[0]
        with tempfile.TemporaryDirectory() as temporary, patch.object(packages.subprocess, "run") as native:
            archive = packages.build(replace(claim, dependencies=()), Path(temporary))
            native.assert_not_called()
            with tarfile.open(archive, "r:xz") as tar:
                self.assertFalse(any(line.startswith("depend = ") for line in tar.extractfile(".PKGINFO").read().decode().splitlines()))
                self.assertIn(packages.KERNEL_CONFIGURATION, tar.getnames())

    def test_the_install_claim_ships_no_retired_descriptor_custody(self):
        # The descriptor-custody service is retired: no format installs its
        # programs, units or boot step, the host runtime is no longer ordered
        # after that step, and removal stops nothing of it.
        for backend in ("dpkg", "pacman", "dnf"):
            with self.subTest(backend=backend):
                claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
                files = dict(claim.files)
                retired = ("descriptor-custody", "descriptor_custody", "descriptor-boot")
                self.assertEqual([path for path in files if any(name in path for name in retired)], [])
                runtime = files["usr/lib/systemd/system/seeddesk-host-runtime.service"]
                self.assertFalse(any(name in runtime for name in retired))
                self.assertNotIn("descriptor-custody", dict(claim.maintainer_scripts).get("prerm", ""))
                self.assertNotIn("descriptor-custody", dict(claim.maintainer_scripts).get("postinst", ""))

    def test_real_removal_hooks_tolerate_missing_units_and_warn_on_unload_failure(self):
        for backend in ("dpkg", "pacman"):
            for loaded, unload_status in ((False, 0), (True, 0), (True, 23)):
                with self.subTest(backend=backend, loaded=loaded, unload_status=unload_status), tempfile.TemporaryDirectory() as temporary:
                    directory = Path(temporary)
                    calls = directory / "calls"
                    profiles = directory / "profiles"
                    atomic_file.write_text(profiles, "seeddesk-host-userns (enforce)\n" if loaded else "")
                    for command, status in (("systemctl", 5), ("apparmor_parser", unload_status), ("spawner", 0)):
                        write_hook_recorder(directory / command, status, with_cmd=True)
                    claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
                    body = dict(claim.maintainer_scripts)["prerm"] if backend == "dpkg" else claim.install_script
                    body = body.replace("/sys/kernel/security/apparmor/profiles", str(profiles))
                    body = body.replace("/usr/lib/seeddesk/spawner/seeddesk-spawner", str(directory / "spawner"))
                    command = ["/bin/sh", "-c", body, "prerm", "remove"] if backend == "dpkg" else ["/bin/bash", "-c", body + "\npre_remove 2-1\n"]
                    result = subprocess.run(command, env={"PATH": str(directory) + ":/usr/bin:/bin", "HOOK_CALLS": str(calls)}, capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    if loaded and unload_status:
                        self.assertIn("AppArmor profile could not be removed; package removal continues", result.stderr)
                    actions = calls.read_text().splitlines() if calls.exists() else []
                    parser_calls = [call for call in actions if "apparmor_parser" in call]
                    self.assertEqual(len(parser_calls), int(loaded))
                    if loaded:
                        self.assertIn("--remove --skip-cache /etc/apparmor.d/seeddesk-host-userns", actions[0])
                    # The root service and the login preparer.
                    self.assertEqual(sum("systemctl stop" in call for call in actions), 2)
                    [recovery] = [index for index, call in enumerate(actions) if "spawner --maintenance-recover" in call]
                    # Both stop before recovery.
                    self.assertLess(max(index for index, call in enumerate(actions) if "systemctl stop" in call), recovery)

    def test_the_selinux_login_rule_loads_only_under_selinux_and_leaves_with_the_package(self):
        claim = packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0]
        self.assertIn("usr/share/seeddesk/selinux/seeddesk-login.cil", dict(claim.files))
        scripts = dict(claim.maintainer_scripts)
        cases = (("enabled", 0, True, True), ("disabled", 1, None, False), ("absent", None, None, False))
        for name, enabled, listed, expected in cases:
            with self.subTest(selinux=name), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                calls = directory / "calls"
                stubs = {"systemctl": 0, "systemd-sysusers": 0, "semodule": 0, "apparmor_parser": 0, "true-helper": 0}
                if enabled is not None:
                    stubs["selinuxenabled"] = enabled
                for command, status in stubs.items():
                    extra = "[ \"$1\" = -l ] && printf 'other\\nseeddesk-login\\n'\n" if command == "semodule" else ""
                    write_hook_recorder(directory / command, status, with_cmd=True, extra=extra)
                path = str(directory) + ":/usr/bin:/bin"
                environment = {"PATH": path, "HOOK_CALLS": str(calls)}
                for script, argument in (("postinst", "configure"), ("prerm", "remove")):
                    body = scripts[script].replace("/usr/bin/python3 -I -B", str(directory / "true-helper"))
                    body = body.replace("/usr/lib/seeddesk/spawner/seeddesk-spawner", str(directory / "true-helper"))
                    if script == "prerm" and enabled is None:
                        body = body.replace("command -v semodule", "false")
                    result = subprocess.run(["/bin/sh", "-c", body, script, argument], env=environment,
                                            capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                actions = calls.read_text().splitlines() if calls.exists() else []
                load = [call for call in actions if "semodule -i" in call]
                remove = [call for call in actions if "semodule -r" in call]
                self.assertEqual(load, [str(directory / "semodule") + " -i /usr/share/seeddesk/selinux/seeddesk-login.cil"] if expected else [])
                if enabled is not None:
                    self.assertEqual(remove, [str(directory / "semodule") + " -r seeddesk-login"])
        # An upgrade's prerm leaves the rule for the new package's postinst.
        self.assertNotIn("semodule", scripts["prerm"].split("remove|deconfigure)", 1)[0])

    def test_userns_postinst_fails_when_apparmor_is_enabled_and_profile_load_fails(self):
        claim = packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0]
        postinst = dict(claim.maintainer_scripts)["postinst"]
        fragment_source = (ROOT / "root/package/userns/postinst").read_text()
        rendered = fragment_source.replace(
            "__APPARMOR_ENABLED_PARAMETER__",
            packages.namespace_hook_values(ROOT)["APPARMOR_ENABLED_PARAMETER"],
        ).replace(
            "__APPARMOR_ENABLED_VALUE__",
            packages.namespace_hook_values(ROOT)["APPARMOR_ENABLED_VALUE"],
        )
        self.assertIn(rendered, postinst)

        cases = (
            ("disabled_absent", None, 1, 0, False),
            ("disabled_n", "N\n", 1, 0, False),
            ("enabled_ok", "Y\n", 0, 0, True),
            ("enabled_parser_fails", "Y\n", 17, 1, True),
            ("enabled_parser_missing", "Y\n", None, 1, False),
        )
        for label, enabled_text, parser_status, expected_code, expects_call in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                calls = directory / "calls"
                enabled_file = directory / "apparmor_enabled"
                if enabled_text is not None:
                    atomic_file.write_text(enabled_file, enabled_text)
                if parser_status is not None:
                    write_hook_recorder(directory / "apparmor_parser", parser_status)
                body = "#!/bin/sh\nset -eu\n" + rendered.replace(
                    packages.namespace_hook_values(ROOT)["APPARMOR_ENABLED_PARAMETER"],
                    str(enabled_file),
                ).replace(
                    "/usr/sbin/apparmor_parser",
                    str(directory / "missing_sbin_apparmor_parser"),
                )
                env = {
                    "PATH": str(directory) + ":/usr/bin:/bin",
                    "HOOK_CALLS": str(calls),
                }
                result = subprocess.run(["/bin/sh", "-c", body, "postinst", "configure"], env=env,
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, expected_code, result.stdout + result.stderr)
                actions = calls.read_text().splitlines() if calls.exists() else []
                if expects_call:
                    self.assertEqual(actions, ["--replace --skip-cache /etc/apparmor.d/seeddesk-host-userns"])
                else:
                    self.assertEqual(actions, [])
                if expected_code != 0:
                    self.assertIn("SeedDesk namespace permission could not be loaded", result.stderr)
                else:
                    self.assertEqual(result.stderr, "")

    def test_removal_warns_and_continues_after_failed_recovery_and_upgrade_does_not_run_it(self):
        for backend in ("dpkg", "pacman"):
            with self.subTest(backend=backend), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                calls = directory / "calls"
                spawner = write_hook_recorder(directory / "spawner", 31)
                claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
                body = dict(claim.maintainer_scripts)["prerm"] if backend == "dpkg" else claim.install_script
                body = body.replace("/usr/lib/seeddesk/spawner/seeddesk-spawner", str(spawner))
                # No real privileged helper runs. Even refused recovery must
                # leave the remaining package-removal steps reachable.
                body = body.replace("systemctl ", "true ")
                body = body.replace("/sys/kernel/security/apparmor/profiles", str(directory / "absent"))
                command = ["/bin/sh", "-c", body, "prerm", "remove"] if backend == "dpkg" else ["/bin/bash", "-c", body + "\npre_remove 2-1\n"]
                result = subprocess.run(command, env={"PATH": "/usr/bin:/bin", "HOOK_CALLS": str(calls)}, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("old storage remains for review; package removal continues", result.stderr)
                self.assertEqual(calls.read_text().splitlines(), ["--maintenance-recover"])
                calls.unlink()
                # Native upgrades replace helpers without introducing a stop
                # or recovery operation into an ordinary package update.
                prerm = dict(claim.maintainer_scripts)["prerm"].replace("/usr/lib/seeddesk/spawner/seeddesk-spawner", str(spawner))
                result = subprocess.run(["/bin/sh", "-c", prerm, "prerm", "upgrade"], env={"PATH": "/usr/bin:/bin", "HOOK_CALLS": str(calls)}, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertFalse(calls.exists())

    def console_hooks(self, backend):
        """Each format's removal, upgrade and configure hook: (text, shell command)."""
        claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
        scripts = dict(claim.maintainer_scripts)
        if backend == "dpkg":
            return ([(scripts["prerm"], ["/bin/sh", "-c", "prerm", "remove"])],
                    [(scripts["prerm"], ["/bin/sh", "-c", "prerm", "upgrade"])],
                    [(scripts["postinst"], ["/bin/sh", "-c", "postinst", "configure"])])
        if backend == "pacman":
            return ([(claim.install_script + "\npre_remove 2-1\n", ["/bin/bash", "-c"])], [],
                    [(claim.install_script + "\npost_install 2-1\n", ["/bin/bash", "-c"]),
                     (claim.install_script + "\npost_upgrade 2-1 1-1\n", ["/bin/bash", "-c"])])
        scriptlets = host_requirements.BACKENDS["dnf"].scriptlets(claim)
        return ([(scriptlets["preun"], ["/bin/sh", "-c", "preun", "0"])],
                [(scriptlets["preun"], ["/bin/sh", "-c", "preun", "1"])],
                [(scriptlets["post"], ["/bin/sh", "-c", "post", "1"]),
                 (scriptlets["post"], ["/bin/sh", "-c", "post", "2"])])

    def test_removal_masks_the_console_login_template_first_and_configure_lifts_it_before_the_reload(self):
        # The console PolicyKit rule may outlive the template while the
        # package's files go; the runtime mask keeps every instance backed by
        # a unit file until a configured package lifts it or boot clears it.
        for backend in ("dpkg", "pacman", "dnf"):
            removals, upgrades, configures = self.console_hooks(backend)
            for text, command in removals:
                with self.subTest(backend=backend, hook="removal"):
                    result, calls = run_isolated_hook(self, text, command)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(calls.count(CONSOLE_MASK), 1, calls)
                    stops = [index for index, call in enumerate(calls) if call.startswith("systemctl stop")]
                    self.assertTrue(stops, calls)
                    self.assertLess(calls.index(CONSOLE_MASK), min(stops))
                    self.assertFalse(any("unmask" in call for call in calls), calls)
            for text, command in upgrades:
                with self.subTest(backend=backend, hook="upgrade"):
                    result, calls = run_isolated_hook(self, text, command)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertFalse(any("mask" in call for call in calls), calls)
            for text, command in configures:
                with self.subTest(backend=backend, hook="configure", arguments=command[2:] or text[-20:]):
                    result, calls = run_isolated_hook(self, text, command)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual(calls.count(CONSOLE_UNMASK), 1, calls)
                    self.assertLess(calls.index(CONSOLE_UNMASK), calls.index("systemctl daemon-reload"))
                    self.assertFalse(any(call.startswith("systemctl mask") for call in calls), calls)

    def test_a_failing_console_mask_or_unmask_warns_and_the_hook_continues(self):
        for backend in ("dpkg", "pacman", "dnf"):
            removals, _, configures = self.console_hooks(backend)
            for hooks, warning in ((removals, "new SeedDesk console logins could not be switched off for the package removal; removal continues."),
                                   (configures, "new SeedDesk console logins stay switched off until the computer restarts; run sudo systemctl unmask --runtime seeddesk-login@.service.")):
                for text, command in hooks:
                    with self.subTest(backend=backend, warning=warning[:40], arguments=command[2:] or text[-20:]):
                        result, calls = run_isolated_hook(self, text, command, systemctl_status=5)
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertIn(f"SeedDesk warning: {warning}", result.stderr)
                        self.assertIn(CONSOLE_UNMASK if hooks is configures else CONSOLE_MASK, calls)

    WRAPPER = "usr/lib/seeddesk/userns/seeddesk-userns-exec"
    WRAPPER_ACCESS_LIST = "u::rwx,u:1000:r-x,g::---,m::r-x,o::---"

    def test_namespace_entry_ships_root_only_in_every_format_with_the_desktop_account_grant(self):
        import host_rpm_package
        for backend in ("dpkg", "pacman", "dnf"):
            with self.subTest(backend=backend), tempfile.TemporaryDirectory() as temporary:
                output = Path(temporary)
                claim = packages.claims(requirements(backend), "install", account=ACCOUNT)[0]
                self.assertEqual(claim.payload_mode(self.WRAPPER), 0o700)
                self.assertEqual(claim.file_access, ((self.WRAPPER, ACCOUNT.uid, "r-x"),))
                other = packages.claims(requirements(backend), "install",
                                        account=host_power_access.Account(ACCOUNT.user, 1001))[0]
                self.assertEqual(other.file_access, ((self.WRAPPER, 1001, "r-x"),))
                self.assertNotEqual(other.version, claim.version)
                # One fixed install-hook line carries the grant into every format.
                line = f"seeddesk_grant_access {self.WRAPPER_ACCESS_LIST} /{self.WRAPPER}\n"
                self.assertIn(line, dict(claim.maintainer_scripts)["postinst"])
                if backend == "dpkg":
                    staging = packages.host_requirements.BACKENDS["dpkg"].stage_claim(claim, output)
                    self.assertEqual((staging / self.WRAPPER).stat().st_mode & 0o777, 0o700)
                elif backend == "pacman":
                    with tarfile.open(packages.build(claim, output)) as archive:
                        self.assertEqual(archive.getmember(self.WRAPPER).mode, 0o700)
                        mtree = gzip.decompress(archive.extractfile(".MTREE").read()).decode()
                        self.assertIn(f"./{self.WRAPPER} type=file uid=0 gid=0 mode=700 ", mtree)
                    for hook in ("post_install", "post_upgrade"):
                        self.assertIn(hook, claim.install_script)
                    self.assertIn(line, claim.install_script)
                else:
                    with patch.object(host_rpm_package, "build", wraps=host_rpm_package.build) as build:
                        packages.build(claim, output)
                    files = {path: mode for path, _, mode in build.call_args.kwargs["files"]}
                    self.assertEqual(files[self.WRAPPER], 0o700)
                    # The grant changes the mode rpm -V would compare; every other file keeps that check.
                    self.assertEqual(build.call_args.kwargs["changed_modes"], [self.WRAPPER])
                    self.assertIn("-archive2.sha256.", claim.version)
                    self.assertIn(line, build.call_args.kwargs["post"])

    def grant_hooks(self, backend, setfacl):
        """Each format's real post-install adapter around the declared grant alone."""
        postinst = dict(packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0].maintainer_scripts)["postinst"]
        start = postinst.index("# Package formats carry only a payload's mode.")
        fragment = postinst[start:postinst.index("\nfi\n", start) + 4].replace("/usr/bin/setfacl", setfacl)
        claim = packages.Claim("seeddesk-host-install", "install", (), (),
                               (("postinst", "#!/bin/sh\nset -eu\n" + fragment),), backend)
        if backend == "dpkg":
            return [["/bin/sh", "-c", dict(claim.maintainer_scripts)["postinst"], "postinst", "configure"]]
        if backend == "pacman":
            return [["/bin/bash", "-c", claim.install_script + "\npost_install 2-1\n"],
                    ["/bin/bash", "-c", claim.install_script + "\npost_upgrade 2-1 1-1\n"]]
        post = host_requirements.BACKENDS["dnf"].scriptlets(claim)["post"]
        return [["/bin/sh", "-c", post, "post", "1"], ["/bin/sh", "-c", post, "post", "2"]]

    def test_every_install_and_upgrade_hook_applies_the_grant_and_a_failure_is_reported(self):
        for backend in ("dpkg", "pacman", "dnf"):
            for status in (0, 1):
                with self.subTest(backend=backend, status=status), tempfile.TemporaryDirectory() as temporary:
                    directory = Path(temporary)
                    calls = directory / "calls"
                    tool = write_hook_recorder(directory / "setfacl", status)
                    for command in self.grant_hooks(backend, str(tool)):
                        result = subprocess.run(command, env={"PATH": "/usr/bin:/bin", "HOOK_CALLS": str(calls)},
                                                capture_output=True, text=True, timeout=10)
                        # A failed grant leaves the file root-only and lets the
                        # transaction finish; setup's check then refuses it.
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertEqual("SeedDesk could not give your desktop account access to /" + self.WRAPPER in result.stderr,
                                         bool(status), result.stderr)
                    self.assertEqual(calls.read_text().splitlines(),
                                     [f"--set {self.WRAPPER_ACCESS_LIST} -- /{self.WRAPPER}"] * len(self.grant_hooks(backend, str(tool))))

    def test_installed_grant_must_match_exactly_for_the_check_to_pass(self):
        claim = packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0]
        expected = packages.access_list_bytes(0o700, ACCOUNT.uid, "r-x")
        # The Linux kernel's own encoding of that list, as setfacl --set stores it.
        self.assertEqual(expected.hex(), "0200000001000700ffffffff02000500e803000004000000ffffffff"
                                         "10000500ffffffff20000000ffffffff")
        self.assertEqual(packages.access_list_text(0o700, ACCOUNT.uid, "r-x"), self.WRAPPER_ACCESS_LIST)

        def facts(mode=stat.S_IFREG | 0o750, uid=0, acl=expected, missing=False):
            def lstat(path):
                if missing:
                    raise FileNotFoundError(path)
                return os.stat_result((mode, 1, 1, 1, uid, 0, 10, 0, 0, 0))

            def getxattr(path, name, *, follow_symlinks=True):
                self.assertEqual((Path(path), name, follow_symlinks),
                                 (Path("/") / self.WRAPPER, "system.posix_acl_access", False))
                if isinstance(acl, OSError):
                    raise acl
                return acl
            return patch.object(packages.os, "lstat", side_effect=lstat), patch.object(packages.os, "getxattr", side_effect=getxattr)

        other_account = packages.access_list_bytes(0o700, 1001, "r-x")
        cases = (({}, None),
                 ({"acl": OSError(errno.ENODATA, "no data")}, "has no access list for account 1000"),
                 ({"acl": OSError(errno.EOPNOTSUPP, "unsupported")}, "does not support access lists"),
                 ({"acl": OSError(errno.EACCES, "denied")}, "could not be inspected"),
                 ({"missing": True}, "is missing"),
                 ({"acl": other_account}, "only extra access is r-x for account 1000"),
                 ({"acl": expected + bytes.fromhex("08000500e8030000")}, "only extra access"),
                 ({"mode": stat.S_IFREG | 0o755}, "only extra access"),
                 ({"uid": 1000}, "only extra access"),
                 ({"mode": stat.S_IFLNK | 0o777}, "only extra access"))
        for arguments, failure in cases:
            lstat, getxattr = facts(**arguments)
            with self.subTest(arguments=arguments), lstat, getxattr:
                failures = packages.access_failures((claim,))
                self.assertEqual(bool(failures), failure is not None, failures)
                if failure:
                    self.assertIn(failure, failures[0])
                    stderr = io.StringIO()
                    with patch.object(packages.sys, "stderr", stderr):
                        self.assertEqual(packages.check_access((claim,)), host_requirements.MISSING_STATUS)
                    self.assertIn(f"sudo /usr/bin/setfacl --set {self.WRAPPER_ACCESS_LIST} /{self.WRAPPER}", stderr.getvalue())
                    quiet = io.StringIO()
                    with patch.object(packages.sys, "stderr", quiet):
                        self.assertEqual(packages.check_access((claim,), quiet=True), host_requirements.MISSING_STATUS)
                    self.assertEqual(quiet.getvalue(), "")
                else:
                    self.assertEqual(packages.check_access((claim,)), 0)

    def test_installed_identity_check_keeps_root_work_due_until_the_grant_is_in_effect(self):
        claim = packages.claims(requirements("dpkg"), "install", account=ACCOUNT)[0]
        current = {claim.name: packages.InstalledClaim(claim.version, ", ".join(claim.dependencies))}
        for failures, expected in (([], 0), (["fixture grant"], host_requirements.MISSING_STATUS)):
            with self.subTest(failures=failures), \
                    patch.object(packages.host_requirements, "load", return_value=requirements("dpkg")), \
                    patch.object(packages, "claims", return_value=(claim,)), \
                    patch.object(packages, "installed_claims", return_value=current), \
                    patch.object(packages, "access_failures", return_value=failures) as checked, \
                    patch.object(packages, "check_effective_settings", return_value=0), \
                    patch.object(packages.host_device_groups, "missing", return_value=[]), \
                    patch.object(packages.sys, "stderr", io.StringIO()):
                self.assertEqual(packages.main(["check", "--tier", "install", "--quiet", "--installed-only"]), expected)
                self.assertEqual(packages.main(["check", "--tier", "install"]), expected)
                self.assertEqual(checked.call_args.args[0], (claim,))

    def test_hook_adapter_runs_same_actions_on_install_upgrade_and_removal(self):
        claim = packages.Claim("seeddesk-host-install", "install", (), (), (
            ("postinst", '#!/bin/sh\nset -eu\nprintf "postinst:%s\\n" "$1"\n'),
            ("prerm", '#!/bin/sh\nset -eu\nprintf "prerm:%s\\n" "$1"\n'),
            ("postrm", '#!/bin/sh\nset -eu\nprintf "postrm:%s\\n" "$1"\n'),
        ), "pacman")
        result = subprocess.run(["/bin/bash", "-c", claim.install_script +
                                 "post_install 2-1; post_upgrade 2-1 1-1; pre_remove 2-1; post_remove 2-1"],
                                capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout.splitlines(), ["postinst:configure", "postinst:configure", "prerm:remove", "postrm:remove"])

    def test_gaps_and_unrepresentable_dependencies_are_refused(self):
        gap = host_requirements.Package("unresolved", "install", "missing", gap="no provider")
        with self.assertRaisesRegex(host_requirements.RequirementsError, "unresolved.*no provider"):
            packages.claims(replace(requirements("pacman"), packages=(gap,)), "install", account=ACCOUNT)
        alternative = host_requirements.Package("one", "install", "alternative", alternatives=("two",))
        self.assertEqual(packages.dependency(alternative), "one | two")
        with self.assertRaisesRegex(host_requirements.RequirementsError, "OR dependency"):
            packages.dependency(alternative, "pacman")

    def test_reasoned_not_applicable_needs_add_no_native_dependency(self):
        # Exercise the new profile field even with a historical parser, whose
        # Package has no field yet. The claim API accepts the same resolved view.
        exempt = SimpleNamespace(**{
            **vars(host_requirements.Package("namespace-policy", "install", "host policy")),
            "not_applicable": "This host supplies the needed policy without a package.",
        })
        for backend in ("dpkg", "pacman"):
            original = requirements(backend)
            augmented = replace(original, packages=(*original.packages, exempt))
            with self.subTest(backend=backend):
                self.assertEqual(packages.claims(augmented, "development", account=ACCOUNT),
                                 packages.claims(original, "development", account=ACCOUNT))

    def test_native_provider_encodes_alternatives_without_changing_debian_or(self):
        primary = host_requirements.Package("first-provider", "install", "one capability",
                                            alternatives=("second-provider",), minimum_version="12")
        provider = SimpleNamespace(**{**vars(primary), "native_dependency": "shared-capability"})
        self.assertEqual(packages.dependency(provider, "pacman"), "shared-capability>=12")
        self.assertEqual(packages.dependency(provider, "dpkg"),
                         "first-provider (>= 12) | second-provider (>= 12)")
        resolved = replace(requirements("pacman"), packages=(provider,))
        self.assertEqual(packages.claims(resolved, "install", account=ACCOUNT)[0].dependencies,
                         ("shared-capability>=12",))
        with self.assertRaisesRegex(host_requirements.RequirementsError, "OR dependency"):
            packages.dependency(primary, "pacman")

    def test_ownership_requires_one_exact_native_owner_and_a_regular_file(self):
        for backend, good, foreign in (("dpkg", "seeddesk-host-install: /usr/example\n", "other: /usr/example\n"),
                                       ("pacman", "seeddesk-host-install\n", "other\n")):
            claim = packages.Claim("seeddesk-host-install", "install", (), (("usr/example", "policy"),), backend=backend)
            with self.subTest(backend=backend), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / "usr").mkdir()
                target = root / "usr/example"
                atomic_file.write_text(target, "old")
                for code, output in ((1, ""), (0, foreign), (0, good + foreign)):
                    with patch.object(packages.subprocess, "run", return_value=completed(output, "", code)):
                        with self.assertRaisesRegex(host_requirements.RequirementsError, "does not identify"):
                            packages.verify_host_files((claim,), root)
                with patch.object(packages.subprocess, "run", return_value=completed(good)) as native:
                    packages.verify_host_files((claim,), root)
                    self.assertIn("-S" if backend == "dpkg" else "-Qqo", native.call_args.args[0])
                target.unlink()
                target.symlink_to(root / "absent")
                with self.assertRaisesRegex(host_requirements.RequirementsError, "not a regular file"):
                    packages.verify_host_files((claim,), root)

    def test_pacman_query_parses_wrapped_dependencies_and_ignored_stale_claims(self):
        claim = packages.claims(requirements("pacman"), "development", account=ACCOUNT)[1]
        metadata = f"Name            : {claim.name}\nVersion         : {claim.version}\nDepends On      : gdb>=12\n                  seeddesk-host-install\nInstall Reason  : Explicitly installed\n\n"
        with patch.object(pacman, "ignored_packages", return_value={claim.name}), patch.object(pacman, "probe", return_value=completed(metadata)):
            present = packages.installed_claims([claim.name], "pacman")
        self.assertTrue(present[claim.name].matches(claim))
        with patch("sys.stderr", new_callable=io.StringIO):
            self.assertEqual(packages.check((claim,), present), 0)
            self.assertEqual(packages.buildable_claims((claim,), present), ())
        stale = {claim.name: replace(present[claim.name], version="old")}
        with patch("sys.stderr", new_callable=io.StringIO) as notes:
            self.assertEqual(packages.check((claim,), stale), packages.HELD_STATUS)
        self.assertIn("IgnorePkg/IgnoreGroup", notes.getvalue())
        self.assertNotIn("apt-mark", notes.getvalue())
        with self.assertRaises(host_requirements.RequirementsError):
            packages.buildable_claims((claim,), stale)
        for output in ("Name : foreign\nVersion : 1\nDepends On : None", "Name : x", "unstructured reply"):
            with self.assertRaises(host_requirements.RequirementsError):
                pacman.parse_claims(output, set(), [claim.name])


class DnfClaimTests(unittest.TestCase):
    """Fedora claims: rpm archives, scriptlets, holds and dnf transactions."""

    def setUp(self):
        self.binary = seed_fake_spawner(self, packages.host_spawner)
        self.census = seed_fake_census(self, packages.host_privileged_service)
        self.backend = host_requirements.BACKENDS["dnf"]

    def test_the_fedora_profile_maps_every_need_and_a_gap_refuses_assembly(self):
        profile = host_requirements.load(ROOT, profile="fedora-44")
        self.assertEqual([package.need_id for package in profile.packages if package.gap is not None], [])
        mapped = {package.need_id: package for package in profile.packages}
        self.assertEqual(mapped["rust-toolchain"].name, "rustup")
        self.assertIn("rustup-init", mapped["rust-toolchain"].purpose)
        self.assertEqual(mapped["video-encoding"].name, "openh264")
        gapped = replace(profile, packages=tuple(
            replace(package, gap="no package provides it") if package.need_id == "rust-toolchain" else package
            for package in profile.packages))
        with self.assertRaisesRegex(host_requirements.RequirementsError, "rustup: no package provides it"):
            packages.claims(gapped, "install", account=ACCOUNT)

    def test_rich_dependencies_carry_alternatives_and_minimum_versions(self):
        audio = host_requirements.Package("pipewire-pulseaudio", "development", "audio", alternatives=("pulseaudio",))
        zxing = host_requirements.Package("zxing-cpp", "install", "qr", minimum_version="2.2.1")
        both = host_requirements.Package("one", "install", "both", alternatives=("two",), minimum_version="3")
        self.assertEqual(self.backend.dependency(audio), "(pipewire-pulseaudio or pulseaudio)")
        self.assertEqual(self.backend.dependency(zxing), "zxing-cpp >= 2.2.1")
        self.assertEqual(self.backend.dependency(both), "(one >= 3 or two >= 3)")
        claims = packages.claims(requirements("dnf"), "development", account=ACCOUNT)
        self.assertEqual(claims[0].dependencies, ("python",))
        self.assertEqual(claims[1].dependencies, ("seeddesk-host-install", "gdb >= 12"))

    def test_archive_carries_the_debian_payload_modes_and_erase_only_scriptlets(self):
        deb = packages.claims(requirements("dpkg"), "development", account=ACCOUNT)
        dnf = packages.claims(requirements("dnf"), "development", account=ACCOUNT)
        self.assertEqual(deb[0].files, dnf[0].files)
        self.assertEqual(deb[0].maintainer_scripts, dnf[0].maintainer_scripts)
        self.assertEqual(dnf[1].files, ())
        self.assertTrue(self.backend.valid_claim_version(dnf[0].version))
        artifact_transfer = load_module("dnf_claim_transfer", ROOT / "root/setup/artifact_transfer.py", register=False)
        with tempfile.TemporaryDirectory() as temporary, patch.object(packages.subprocess, "run") as native:
            archive = packages.build(dnf[0], Path(temporary))
            native.assert_not_called()
            self.assertEqual(archive.name, "seeddesk-host-install.rpm")
            self.assertEqual(archive.stat().st_mode & 0o777, 0o644)
            data = archive.read_bytes()
            self.assertEqual(data, packages.build(dnf[0], Path(temporary) / "again").read_bytes())
            names = artifact_transfer.check_rpm(archive)
        self.assertLessEqual({path for path, _ in dnf[0].files}, names)
        self.assertIn("usr/lib/seeddesk", names)
        self.assertNotIn("usr/lib/systemd/system", names)
        # rpm removes an owned directory on erase once it is empty.
        self.assertIn("etc/wireplumber/wireplumber.conf.d", names)
        self.assertIn(f"usr/lib/systemd/system/user@{ACCOUNT.uid}.service.d", names)
        self.assertNotIn("etc/wireplumber", names)
        version, release = dnf[0].version.split("-", 1)
        # The lead holds the first 65 bytes of the NEVR, NUL-terminated.
        self.assertTrue(f"seeddesk-host-install-{version}-{release}".encode().startswith(data[10:76].rstrip(b"\0")))
        self.assertEqual(len(data[10:76].rstrip(b"\0")), 65)
        scriptlets = self.backend.scriptlets(dnf[0])
        self.assertEqual(set(scriptlets), {"post", "preun", "postun"})
        self.assertEqual(dnf[0].install_script, "".join(f"%{name}\n{text}" for name, text in scriptlets.items()))

    def test_scriptlets_configure_on_install_and_upgrade_and_remove_only_on_erase(self):
        claim = packages.Claim("seeddesk-host-install", "install", (), (), (
            ("postinst", '#!/bin/sh\nset -eu\nprintf "postinst:%s\\n" "$1"\n'),
            ("prerm", '#!/bin/sh\nset -eu\nprintf "prerm:%s\\n" "$1"\n'),
            ("postrm", '#!/bin/sh\nset -eu\nprintf "postrm:%s\\n" "$1"\n'),
        ), "dnf")
        scriptlets = self.backend.scriptlets(claim)
        # rpm passes the number of installed instances after the operation:
        # 1 on install, 2 during an upgrade, 0 when the package is erased.
        actions = []
        for name, count in (("post", 1), ("post", 2), ("preun", 1), ("postun", 1), ("preun", 0), ("postun", 0)):
            result = subprocess.run(["/bin/sh", "-c", scriptlets[name], name, str(count)],
                                    capture_output=True, text=True, check=True, timeout=10)
            actions.extend(result.stdout.splitlines())
        self.assertEqual(actions, ["postinst:configure", "postinst:configure", "prerm:remove", "postrm:remove"])
        before = claim.version
        self.assertNotEqual(replace(claim, maintainer_scripts=claim.maintainer_scripts[:2]).version, before)

    def test_scriptlet_template_changes_change_the_due_version(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            _copy_declaration(root, host_requirements.DNF_HOOKS)
            claim = packages.Claim("seeddesk-host-install", "install", (), (),
                (("postinst", "#!/bin/sh\nexit 0\n"),), backend="dnf", native_root=root)
            before = claim.version
            target = root / "root/package/dnf/post"
            atomic_file.write_text(target, target.read_text() + "# changed root scriptlet\n")
            self.assertNotEqual(claim.version, before)
            self.assertIn("# changed root scriptlet", claim.install_script)

    def test_installed_claims_report_versionlock_and_excludepkgs_holds(self):
        outputs = {
            ("/usr/bin/dnf", "--quiet", "versionlock", "list"): "# Added by 'versionlock add'\nPackage name: seeddesk-host-dev*\nevr = 0:2.0-sha256.old\n\n",
            ("/usr/bin/dnf", "--dump-main-config"): "best = 1\nexcludepkgs = kernel*, other\nexclude = kernel*, other\n",
            ("/usr/bin/dnf", "--quiet", "repoquery", "--installed", "--queryformat=%{name}\t%{evr}\t%{reason}\n",
             "seeddesk-host-install", "seeddesk-host-development"):
                "seeddesk-host-development\t2.0-sha256.old\tUser\nseeddesk-host-install\t2.0-sha256.new\tUser\n",
        }
        outputs[("/usr/bin/rpm", "-q", "--queryformat=%{NAME}[\t%{REQUIRENEVRS}]\n",
                 "seeddesk-host-development", "seeddesk-host-install")] = (
            "seeddesk-host-development\t/bin/sh\tseeddesk-host-install\tgdb >= 12\trpmlib(PayloadIsXz) <= 5.2-1\n"
            "seeddesk-host-install\t(pipewire-pulseaudio or pulseaudio)\tpython\n")
        # Root's queries; an account's carry private dnf options (DnfAccountQueryTests).
        with patch.object(subprocess, "run", side_effect=lambda command, **_: subprocess.CompletedProcess(command, 0, outputs[tuple(command)], "")), \
                patch.object(host_requirements.os, "geteuid", return_value=0):
            present = packages.installed_claims(["seeddesk-host-install", "seeddesk-host-development"], "dnf")
        self.assertEqual(present["seeddesk-host-install"],
                         packages.InstalledClaim("2.0-sha256.new", "(pipewire-pulseaudio or pulseaudio), python", False))
        self.assertEqual(present["seeddesk-host-development"],
                         packages.InstalledClaim("2.0-sha256.old", "gdb >= 12, seeddesk-host-install", True))
        claim = packages.Claim("seeddesk-host-development", "development", ("seeddesk-host-install", "gdb >= 12"), (), backend="dnf")
        self.assertIn("sudo dnf versionlock delete seeddesk-host-development", packages.held_note(claim, present["seeddesk-host-development"]))
        self.assertTrue(packages.InstalledClaim(claim.version, "gdb >= 12, seeddesk-host-install").matches(claim))
        self.assertFalse(packages.InstalledClaim(claim.version, "seeddesk-host-install").matches(claim))
        self.assertEqual(host_requirements.dnf_holds("", "exclude = a b,c\n"), ["a", "b", "c"])
        for entry in ("Package name: \n", "Package name: a b\n"):
            with self.assertRaisesRegex(host_requirements.RequirementsError, "versionlock"):
                host_requirements.dnf_holds(entry, "")
        with patch.object(subprocess, "run", return_value=completed("", "Cannot read config", 1)):
            with self.assertRaisesRegex(host_requirements.RequirementsError, "could not read package policy"):
                packages.installed_claims(["seeddesk-host-install"], "dnf")

    def test_ownership_and_archive_commands_never_pass_an_option_terminator(self):
        self.assertEqual(self.backend.owner_query("/usr/example"), ["/usr/bin/rpm", "-qf", "--queryformat=%{NAME}\n", "/usr/example"])
        self.assertTrue(self.backend.owner_matches("seeddesk-host-install\n", "seeddesk-host-install", "/usr/example"))
        self.assertFalse(self.backend.owner_matches("seeddesk-host-install\nother\n", "seeddesk-host-install", "/usr/example"))
        self.assertEqual(self.backend.archive_install_command(["./seeddesk-host-install.rpm"]),
                         "sudo dnf install ./seeddesk-host-install.rpm")
        with self.assertRaisesRegex(host_requirements.RequirementsError, "absolute or begin with ./"):
            self.backend.archive_install_command(["-y.rpm"])
        self.assertEqual(self.backend.remove_command(["seeddesk-host-install"]), "sudo dnf remove seeddesk-host-install")
        self.assertEqual(self.backend.install_sequence(["./a.rpm"]), (("/usr/bin/dnf", "install", "--assumeyes", "./a.rpm"),))
        self.assertEqual(self.backend.install_sequence(()), ())

    def test_bootstrap_installs_only_missing_tools_and_marks_them_dependencies(self):
        commands = []
        def run(command, **kwargs):
            commands.append(list(command))
            if command[0] == "/usr/bin/rpm":
                return subprocess.CompletedProcess(command, 1, "gcc\t16.0.1-0.10.fc44\npackage rustup is not installed\n", "")
            return subprocess.CompletedProcess(command, 0, "", "")
        with patch.object(subprocess, "run", side_effect=run):
            self.assertFalse(self.backend.bootstrap_native(["gcc", "rustup"]))
        self.assertEqual(commands[1:], [["/usr/bin/dnf", "install", "--assumeyes", "rustup"],
                                        ["/usr/bin/dnf", "mark", "--assumeyes", "dependency", "rustup"]])
        commands.clear()
        with patch.object(subprocess, "run", side_effect=lambda command, **_: subprocess.CompletedProcess(command, 0, "gcc\t16-1\n", "")):
            self.assertFalse(self.backend.bootstrap_native(["gcc"]))


class InstallDecisionTests(unittest.TestCase):
    def test_every_implementation_is_registered_automatically(self):
        self.assertEqual({implementation.id for implementation in host_requirements.PackageBackend.__subclasses__()},
                         set(host_requirements.BACKENDS))
        for name, implementation in host_requirements.PackageBackend.implementations.items():
            self.assertIsInstance(host_requirements.BACKENDS[name], implementation)

    def test_python_registry_matches_the_declaration_that_generates_rust_backend_all(self):
        source = (ROOT / "root/controller/support/native_packages.rs").read_text()
        declarations = re.findall(r"native_backends!\s*\{([^}]+)\}", source)
        self.assertEqual(len(declarations), 1)
        pairs = re.findall(r"([A-Za-z][A-Za-z0-9_]*)\s*=>\s*[A-Za-z][A-Za-z0-9_]*", declarations[0])
        self.assertTrue(pairs)
        self.assertEqual({variant.lower() for variant in pairs}, set(host_requirements.BACKENDS))

    def test_registration_refuses_a_backend_without_a_claim_description(self):
        # A refused subclass remains in Python's weak subclass list until GC;
        # isolate it from the registry-enumeration fixture in this process.
        source = (f"import sys; sys.path.insert(0, {str(ROOT / 'root/scripts')!r})\n"
                  "import host_requirements\n"
                  "try:\n"
                  "    type('MissingDescription', (host_requirements.PackageBackend,), {'id': 'fixture-missing-description'})\n"
                  "except TypeError as error:\n"
                  "    assert 'claim_description' in str(error), str(error)\n"
                  "else:\n"
                  "    raise AssertionError('backend without claim_description was registered')\n"
                  "assert 'fixture-missing-description' not in host_requirements.PackageBackend.implementations\n")
        subprocess.run([sys.executable, "-I", "-B", "-c", source], check=True, timeout=30)

    def test_ctrl_c_stops_each_native_sequence_and_restores_pacman_reasons(self):
        original = signal.getsignal(signal.SIGINT)
        commands = []
        def interrupted(command, **kwargs):
            commands.append(command)
            signal.getsignal(signal.SIGINT)(signal.SIGINT, None)
            return subprocess.CompletedProcess(command, 0)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            atomic_file.write_bytes(path / "seeddesk-host-install.deb", b"fixture archive")
            with patch.object(subprocess, "run", side_effect=interrupted):
                with self.assertRaises(KeyboardInterrupt):
                    host_requirements.BACKENDS["dpkg"].install_directory(path)
            self.assertEqual([command[-1] for command in commands], ["update"])
            self.assertEqual(signal.getsignal(signal.SIGINT), original)
            commands.clear()
            with patch.object(subprocess, "run", side_effect=interrupted), \
                 patch.object(pacman, "installed_reasons", return_value={"existing": False}), \
                 patch.object(pacman, "restore_reasons") as restore:
                with self.assertRaises(KeyboardInterrupt):
                    pacman.run_transaction(pacman.install_sequence(("./claim.pkg.tar.xz",)), {"existing": True})
            self.assertEqual(len(commands), 1)
            self.assertIn("-Syu", commands[0])
            restore.assert_called_once_with({"existing": True}, {"existing": False})
            self.assertEqual(signal.getsignal(signal.SIGINT), original)
        commands.clear()
        def bootstrap(command, **kwargs):
            if command[0] == "dpkg-query":
                return subprocess.CompletedProcess(command, 1, "", "")
            return interrupted(command, **kwargs)
        with patch.object(subprocess, "run", side_effect=bootstrap):
            with self.assertRaises(KeyboardInterrupt):
                host_requirements.BACKENDS["dpkg"].bootstrap_native(("rustup",))
        self.assertEqual([command[-1] for command in commands], ["update"])
        self.assertEqual(signal.getsignal(signal.SIGINT), original)

    def test_a_completed_transaction_cannot_start_a_step_after_a_late_interrupt(self):
        with host_requirements.package_transaction() as transaction:
            transaction.interrupt(signal.SIGINT, None)
            with patch.object(subprocess, "run") as native, self.assertRaises(KeyboardInterrupt):
                transaction.run(["fixture"])
            native.assert_not_called()

    def test_audio_claim_retains_either_provider_and_guest_tools_are_declared(self):
        for profile in host_requirements.load_profiles(ROOT).values():
            with self.subTest(profile=profile.profile_id):
                audio = next(package for package in profile.packages if package.need_id == "private-test-audio-server")
                for provider in (audio.name, *audio.alternatives):
                    self.assertTrue(audio.satisfied(lambda name: name == provider))
                self.assertFalse(audio.satisfied(lambda _name: False))
                extra = next(package for package in profile.packages if package.need_id == "test-pipewire-audio-server")
                self.assertIsNotNone(extra.not_applicable)
                backend = host_requirements.BACKENDS[profile.backend]
                claim = packages.claims(assemblable(profile), "development", account=ACCOUNT)[1]
                self.assertIn(backend.dependency(audio), claim.dependencies)
                self.assertNotIn(audio.name, claim.dependencies)
                for need in ("virtual-machine-package-signatures", "virtual-machine-package-compression"):
                    package = next(package for package in profile.packages if package.need_id == need)
                    if package.not_applicable is None:
                        self.assertIn(backend.dependency(package), claim.dependencies)

    def test_interactive_install_preserves_environment_and_restores_interrupt_handler(self):
        dpkg = host_requirements.BACKENDS["dpkg"]
        original = signal.getsignal(signal.SIGINT)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            atomic_file.write_bytes(path / "seeddesk-host-install.deb", b"archive fixture")
            environment = {"PATH": "/fixture/bin", "LC_ALL": "de_DE.UTF-8", "http_proxy": "http://fixture",
                           "https_proxy": "https://fixture", "HTTP_PROXY": "http://upper", "no_proxy": "localhost"}
            def run(command, **kwargs):
                self.assertNotEqual(signal.getsignal(signal.SIGINT), original)
                self.assertNotEqual(signal.getsignal(signal.SIGINT), signal.SIG_IGN)
                self.assertEqual(kwargs.get("env", os.environ), os.environ)
                return subprocess.CompletedProcess(command, 0)
            with patch.dict(os.environ, environment, clear=True), patch.object(subprocess, "run", side_effect=run):
                dpkg.install_directory(path)
                with patch.object(pacman, "installed_reasons", return_value={}):
                    pacman.run_transaction(pacman.install_sequence(("./fixture.pkg.tar.xz",)), {})
            self.assertEqual(signal.getsignal(signal.SIGINT), original)
            with patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(2, ["apt-get"])):
                with self.assertRaises(subprocess.CalledProcessError):
                    dpkg.install_directory(path)
            self.assertEqual(signal.getsignal(signal.SIGINT), original)

    def test_interrupt_reaches_native_child_while_parent_waits_for_its_completion(self):
        # Python can defer a signal callback if the signal arrives after it
        # releases the GIL but before a blocking read starts. Its wakeup fd
        # retains delivery across that gap instead of waiting for the read on
        # stdin to be interrupted. Keep all handler I/O out of buffered streams.
        child = ("import os, signal, sys\n"
                 "assert signal.getsignal(signal.SIGINT) == signal.default_int_handler\n"
                 "read_signal, write_signal = os.pipe()\n"
                 "os.set_blocking(write_signal, False)\n"
                 "signal.signal(signal.SIGINT, lambda *_: None)\n"
                 "signal.set_wakeup_fd(write_signal)\n"
                 "os.write(1, b'ready\\n')\n"
                 "assert os.read(read_signal, 1) == bytes([signal.SIGINT])\n"
                 "signal.set_wakeup_fd(-1)\n"
                 "os.close(read_signal); os.close(write_signal)\n"
                 "os.write(1, b'interrupted\\n')\n"
                 "assert input() == 'finish'\n"
                 "os.write(1, b'finished\\n')\n"
                 "sys.exit(17)\n")
        parent = ("import signal, subprocess, sys\n"
                  f"sys.path.insert(0, {str(ROOT / 'root/scripts')!r})\n"
                  "import host_requirements\n"
                  "previous = signal.getsignal(signal.SIGINT)\n"
                  "try:\n"
                  "    with host_requirements.package_transaction() as transaction:\n"
                  f"        transaction.run([sys.executable, '-I', '-B', '-c', {child!r}], check=False)\n"
                  "        transaction.run([sys.executable, '-I', '-B', '-c', \"print('second command ran')\"], check=True)\n"
                  "except KeyboardInterrupt:\n"
                  "    print('parent stopped after child finished', flush=True)\n"
                  "else:\n"
                  "    raise AssertionError('transaction ignored Ctrl-C')\n"
                  "assert signal.getsignal(signal.SIGINT) == previous\n"
                  )
        with subprocess.Popen(["/usr/bin/python3", "-I", "-B", "-c", parent], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True) as process:
            try:
                # The pipe is a synchronization boundary. The deadline catches a
                # broken helper, rather than deciding whether a signal was handled.
                with selectors.DefaultSelector() as selector:
                    selector.register(process.stdout, selectors.EVENT_READ)
                    self.assertTrue(selector.select(30), "native child never became ready")
                    self.assertEqual(process.stdout.readline(), b"ready\n")
                    os.killpg(process.pid, signal.SIGINT)
                    self.assertTrue(selector.select(30), "native child did not receive Ctrl-C")
                    interrupted = process.stdout.readline()
                    if interrupted != b"interrupted\n":
                        output, error = process.communicate(b"finish\n", timeout=30)
                        self.fail(f"native child replied {interrupted!r}; remaining output {output!r}; stderr {error!r}")
                output, error = process.communicate(b"finish\n", timeout=30)
                self.assertEqual(process.returncode, 0, error)
                self.assertEqual(output, b"finished\nparent stopped after child finished\n")
                self.assertEqual(error, b"")
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.communicate(timeout=30)

    def bootstrap_fixture(self, *, failed=False, ignored=(), existing=True):
        before = {"rustup": True, "existing": False} if existing else {"existing": False}
        after = {**before, "base-devel": False, "rustup": True, "existing": True}
        commands = []
        def run(command, **kwargs):
            commands.append(command)
            if failed:
                raise subprocess.CalledProcessError(1, command)
            return subprocess.CompletedProcess(command, 0)
        def bootstrap():
            return pacman.bootstrap_native(("rustup", "base-devel"))
        upgraded = None
        with patch.object(pacman, "installed_reasons", side_effect=[before, after]), \
             patch.object(pacman, "ignored_packages", side_effect=lambda names, **kwargs: set(names).intersection(ignored)), \
             patch.object(pacman, "probe", return_value=subprocess.CompletedProcess([], 0, "rustup\nexisting\n", "")), \
             patch.object(subprocess, "run", side_effect=run):
            if ignored:
                with self.assertRaisesRegex(host_requirements.RequirementsError, "never overrides"):
                    bootstrap()
            elif failed:
                with self.assertRaises(subprocess.CalledProcessError):
                    bootstrap()
            else:
                upgraded = bootstrap()
        return upgraded, commands

    def test_native_bootstrap_uses_one_complete_upgrade_and_keeps_existing_reasons(self):
        upgraded, commands = self.bootstrap_fixture()
        self.assertEqual(commands, [
            [pacman.query_tool, "-Syu", "--asdeps", "--needed", "--", "base-devel"],
            [pacman.query_tool, "-D", "--asdeps", "--", "existing"]])
        self.assertTrue(upgraded)
        self.assertFalse(any("--noconfirm" in command for command in commands))

    def test_native_bootstrap_stops_at_a_failed_upgrade_or_ignored_prerequisite(self):
        _, commands = self.bootstrap_fixture(failed=True)
        self.assertEqual(commands[0][1], "-Syu")
        _, commands = self.bootstrap_fixture(ignored=("base-devel",))
        self.assertEqual(commands, [])

    def test_native_bootstrap_with_no_missing_packages_never_mutates(self):
        with patch.object(pacman, "installed_reasons", return_value={"rustup": True, "base-devel": False}), \
             patch.object(subprocess, "run") as run:
            self.assertFalse(pacman.bootstrap_native(("rustup", "base-devel")))
            run.assert_not_called()


    def test_transaction_sequences_and_no_work(self):
        for backend in ("dpkg", "pacman", "dnf"):
            self.assertEqual(host_requirements.BACKENDS[backend].install_sequence(()), ())
        apt = host_requirements.BACKENDS["dpkg"].install_sequence( ("./claim.deb",))
        self.assertEqual(apt[0][-1], "update")
        self.assertIn("--no-remove", apt[1])
        commands = pacman.install_sequence( ("/tmp/claim.pkg.tar.xz",))
        self.assertEqual(commands, ((pacman.query_tool, "-Syu"), (pacman.query_tool, "-U", "--", "/tmp/claim.pkg.tar.xz")))
        self.assertFalse(any(flag in command for command in commands for flag in ("-Sy", "--overwrite", "--noconfirm", "--asdeps", "--asexplicit")))

    def test_ignorepkg_and_ignoregroup_use_pacmans_resolved_config(self):
        def query(command, **kwargs):
            replies = {("HoldPkg",): "gdb\n", ("IgnorePkg",): "seeddesk-host-*\n", ("IgnoreGroup",): "drivers*\n", ("-Qg",): "drivers-gpu mesa\ntools gdb\n", ("-Sgg",): "drivers-gpu mesa\n"}
            return subprocess.CompletedProcess(command, 0, replies[tuple(command[1:])])
        with patch.object(pacman, "probe", side_effect=query):
            self.assertEqual(pacman.ignored_packages(["gdb"], include_hold=True), {"gdb"})
            self.assertEqual(pacman.ignored_packages(["seeddesk-host-install", "mesa", "gdb"]), {"seeddesk-host-install", "mesa"})

    def transaction(self, ignored=(), fail_upgrade=False, foreign=False, upgraded=False):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = Path(temporary.name)
        claim = packages.Claim("seeddesk-host-install", "install", ("python",), (), backend="pacman")
        archive = packages.build(claim, directory)
        before = {claim.name: False, "gdb": True, "python": False}
        if foreign: before["aur-fixture"] = True
        after = {**before, claim.name: True, "gdb": False, "new-dependency": False}
        mutations = []
        def run(command, **kwargs):
            mutations.append(command)
            if command == (pacman.query_tool, "-Syu") and fail_upgrade:
                raise subprocess.CalledProcessError(1, command)
            return subprocess.CompletedProcess(command, 0)
        with patch.object(pacman, "probe", return_value=subprocess.CompletedProcess([], 0, "gdb\npython\n", "")), patch.object(pacman, "installed_reasons", side_effect=[before, after]), patch.object(pacman, "ignored_packages", side_effect=lambda names, **kwargs: set(ignored).intersection(names)), patch.object(subprocess, "run", side_effect=run):
            if ignored and not foreign:
                with self.assertRaisesRegex(host_requirements.RequirementsError, "never overrides"):
                    pacman.install_directory(directory, upgrade_completed=upgraded)
            elif fail_upgrade:
                with self.assertRaises(subprocess.CalledProcessError):
                    pacman.install_directory(directory, upgrade_completed=upgraded)
            else:
                pacman.install_directory(directory, upgrade_completed=upgraded)
        return archive, mutations

    def test_full_upgrade_precedes_archive_and_original_reasons_are_restored(self):
        archive, calls = self.transaction()
        self.assertEqual(calls[:2], [(pacman.query_tool, "-Syu"), (pacman.query_tool, "-U", "--", str(archive))])
        self.assertEqual(calls[2:], [[pacman.query_tool, "-D", "--asdeps", "--", "seeddesk-host-install"],
                                   [pacman.query_tool, "-D", "--asexplicit", "--", "gdb"]])

    def test_completed_bootstrap_skips_only_the_second_upgrade_and_keeps_hold_checks(self):
        archive, calls = self.transaction(upgraded=True)
        self.assertEqual(calls[0], (pacman.query_tool, "-U", "--", str(archive)))
        self.assertFalse(any("-Syu" in command for command in calls))
        self.assertEqual(calls[1:], [[pacman.query_tool, "-D", "--asdeps", "--", "seeddesk-host-install"],
                                   [pacman.query_tool, "-D", "--asexplicit", "--", "gdb"]])
        _, calls = self.transaction(ignored=("python",), upgraded=True)
        self.assertEqual(calls, [])


    def test_failed_full_upgrade_never_installs_archive(self):
        _, calls = self.transaction(fail_upgrade=True)
        self.assertFalse(any("-U" in command for command in calls))

    def test_ignored_claim_or_repository_dependency_never_starts_upgrade(self):
        for name in ("seeddesk-host-install", "python"):
            with self.subTest(name=name):
                _, calls = self.transaction(ignored=(name,))
                self.assertEqual(calls, [])

    def test_foreign_ignored_packages_do_not_block_repository_upgrade(self):
        _, calls = self.transaction(ignored=("aur-fixture",), foreign=True)
        self.assertTrue(any("-Syu" in call for call in calls))

    def test_reason_restore_failure_keeps_the_original_transaction_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            claim = packages.Claim("seeddesk-host-install", "install", (), (), backend="pacman")
            packages.build(claim, Path(directory))
            original = subprocess.CalledProcessError(42, [pacman.query_tool, "-Syu"])
            with patch.object(pacman, "installed_reasons", side_effect=[{}, RuntimeError("database locked")]), patch.object(pacman, "ignored_packages", return_value=set()), patch.object(pacman, "probe", return_value=subprocess.CompletedProcess([], 0, "", "")), patch.object(host_requirements.subprocess, "run", side_effect=original), patch("sys.stderr", new_callable=io.StringIO) as errors:
                with self.assertRaises(subprocess.CalledProcessError) as raised:
                    pacman.install_directory(Path(directory))
                self.assertIs(raised.exception, original)
                self.assertIn("database locked", errors.getvalue())

    def test_package_probe_failure_is_never_misread_as_absence(self):
        for code, error in ((2, "unavailable"), (1, "error: failed to initialize alpm library"), (1, "")):
            with patch.object(subprocess, "run", return_value=completed("", error, code)):
                with self.assertRaises(host_requirements.RequirementsError):
                    pacman.probe([pacman.query_tool, "-Qi", "--", "unknown"], absent_ok=True)
