"""Deterministic unit tests for root/saved_builds/activate_v1.py and root/saved_builds/cli.py."""
from __future__ import annotations

import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import signal
import socket
import struct
import sys
import tempfile
import threading
import types
import unittest
from unittest.mock import patch

from root_test_fixture import ROOT, completed, load_module, seed_archived_state

import atomic_file  # noqa: E402

activate_v1 = load_module("seeddesk_root_state_activate_v1", ROOT / "root/saved_builds/activate_v1.py")
saved_build_cli = load_module("seeddesk_saved_build_cli", ROOT / "root/saved_builds/cli.py")


def _seed_root_state(host: Path, *, backend: str = "pacman", install_version: str = "2.0+1-1",
                     depends: tuple[str, ...] = ("glibc",), **kw) -> tuple[str, Path, dict]:
    return seed_archived_state(
        host, activate_v1._compute_root_state_id, backend=backend,
        install_version=install_version, depends=depends,
        extra_files={"usr/share/seeddesk/fixture": b"fixture file\n"}, **kw,
    )


def _seed_user_saved_build(
    home: Path, *, user_hash: str, root_state_id: str, first_ran_at: str, last_ran_at: str,
    build_id: str = "build-1", commit_subject: str = "Subject", acceptance: str = "gated",
    spoken_contracts: list[int] | None = None, controller_script: str = "#!/bin/sh\nexit 0\n",
) -> str:
    saved_build_id = hashlib.sha256(
        b"seeddesk-saved-build-v1\0" + user_hash.encode("ascii") + b"\0" + root_state_id.encode("ascii")
    ).hexdigest()
    inst = home / ".local/share/seeddesk/runtime/installations"
    inst.mkdir(parents=True, exist_ok=True)
    inst.chmod(0o700)
    saved_build_dir = inst / saved_build_id
    artifact = saved_build_dir / "artifact"
    artifact.mkdir(parents=True, exist_ok=True)
    saved_build_dir.chmod(0o700)
    artifact.chmod(0o700)
    doc = {
        "version": 1, "saved_build_id": saved_build_id, "user_runtime_hash": user_hash,
        "root_state_id": root_state_id, "first_ran_at": first_ran_at, "last_ran_at": last_ran_at,
        "build_id": build_id, "commit_subject": commit_subject, "acceptance": acceptance,
        "spoken_login_contracts": [1] if spoken_contracts is None else spoken_contracts,
    }
    atomic_file.write_bytes(saved_build_dir / "saved-build.json", (json.dumps(doc) + "\n").encode("utf-8"))
    (saved_build_dir / "saved-build.json").chmod(0o600)
    ctl = artifact / "seeddeskctl"
    atomic_file.write_text(ctl, controller_script)
    ctl.chmod(0o500)
    return saved_build_id


class RootStateActivateTests(unittest.TestCase):
    def setUp(self):
        self.uid = os.geteuid()

    def test_parse_arguments_and_authorize_caller_hardening(self):
        valid = "a" * 64
        self.assertEqual(activate_v1.parse_arguments(["v1", valid]), valid)
        for bad in ([], ["v2", valid], ["v1", "A" * 64], ["v1", valid, "extra"]):
            with self.assertRaises(activate_v1.ActivationError):
                activate_v1.parse_arguments(bad)

        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            cfg = host / activate_v1.ACCOUNT_CONFIG.lstrip("/")
            cfg.parent.mkdir(parents=True, exist_ok=True)
            for rel in ("usr", "usr/lib", "usr/lib/seeddesk"):
                (host / rel).chmod(0o755)
            atomic_file.write_bytes(cfg, json.dumps({"version": 1, "user": "desktop", "uid": 1000}).encode())
            cfg.chmod(0o644)
            entry = types.SimpleNamespace(pw_name="desktop", pw_uid=1000)
            with patch("pwd.getpwnam", return_value=entry), patch("pwd.getpwuid", return_value=entry), \
                    patch.object(activate_v1.os, "chdir"), patch.object(activate_v1.os, "umask") as umask:
                with patch.dict(os.environ, {"PKEXEC_UID": "1000"}, clear=True):
                    self.assertEqual(activate_v1.authorize_caller(host=host, owner=self.uid, check_path=False), 1000)
                umask.assert_called_with(0o077)
                # Simultaneous PKEXEC_UID and SUDO_UID refused; wrong UID refused.
                for env, pattern in (({"PKEXEC_UID": "1000", "SUDO_UID": "1000"}, "simultaneous"),
                                     ({"PKEXEC_UID": "1001"}, "Unauthorized")):
                    with patch.dict(os.environ, env, clear=True), \
                            self.assertRaisesRegex(activate_v1.ActivationError, pattern):
                        activate_v1.authorize_caller(host=host, owner=self.uid, check_path=False)

    def test_dpkg_and_dnf_dry_run_parsers_enforce_exact_claim_sets(self):
        activate_v1.parse_dpkg_simulation(
            "Inst seeddesk-host-install [2.0+new] (2.0+old local-deb [amd64])\n"
            "Conf seeddesk-host-install (2.0+old local-deb [amd64])\n",
            {"seeddesk-host-install"},
        )
        for text, pattern in (
            ("Inst seeddesk-host-install (2.0+old)\nInst libc6 (2.39)\n", "extra package"),
            ("Remv seeddesk-host-development [2.0]\nInst seeddesk-host-install (2.0)\n", "removal"),
        ):
            with self.assertRaisesRegex(activate_v1.ActivationError, pattern):
                activate_v1.parse_dpkg_simulation(text, {"seeddesk-host-install"})

        dnf_ok = (
            "Package  Arch  Version  Repository  Size\nDowngrading:\n"
            " seeddesk-host-install  x86_64  2.0+old-1  @commandline  10 k\n"
            "   replacing seeddesk-host-install  x86_64  2.0+new-1\n"
            "Transaction Summary:\n Downgrade  1 Package\n"
        )
        activate_v1.parse_dnf_test_output(dnf_ok, {"seeddesk-host-install"})
        for text, pattern in (
            ("Removing:\n seeddesk-host-install x86_64 2.0\n", "unexpected section"),
            ("Downgrading:\n seeddesk-host-install x86_64 2.0\n   replacing other-pkg x86_64 1.0\n", "replacing unexpected"),
        ):
            with self.assertRaisesRegex(activate_v1.ActivationError, pattern):
                activate_v1.parse_dnf_test_output(text, {"seeddesk-host-install"})

    def test_verified_short_circuit_hold_refusal_and_full_pacman_activation_with_heartbeat_policy(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            (host / "run/lock").mkdir(parents=True, exist_ok=True)
            for rel in ("run", "run/lock"):
                (host / rel).chmod(0o755)
            lock_path = host / "run/lock/seeddesk-run.lock"
            spawner = host / activate_v1.SPAWNER.lstrip("/")
            spawner.parent.mkdir(parents=True, exist_ok=True)
            for rel in ("usr", "usr/lib", "usr/lib/seeddesk", "usr/lib/seeddesk/spawner"):
                (host / rel).chmod(0o755)
            atomic_file.write_text(spawner, "#!/bin/sh\nexit 0\n")
            spawner.chmod(0o755)

            state_id, state_dir, _ = _seed_root_state(host, backend="pacman", install_version="2.0+old-1")
            current = host / activate_v1.CURRENT_ROOT_STATE_ID.lstrip("/")
            # Seed live maintenance matching target + current-root-state-id matching target -> verified short-circuit.
            activate_v1._publish_archived_maintenance(
                state_dir, json.loads((state_dir / "state.json").read_text())["maintenance"], host=host, owner=self.uid,
            )
            activate_v1._atomic_write(current, (state_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            live_ver = lambda version: lambda _b, c: version if c == "seeddesk-host-install" else None
            with patch.object(activate_v1, "detect_host_backend", return_value="pacman"), \
                    patch.object(activate_v1, "live_claim_version", side_effect=live_ver("2.0+old-1")), \
                    patch.object(activate_v1, "_offline_precheck_and_install",
                                 side_effect=AssertionError("short-circuit must not invoke package manager")):
                activate_v1.activate(state_id, self.uid, host=host, owner=self.uid, lock_path=lock_path)

            # Unconfirmed state must NOT be created in heartbeats-v1.json by activation alone.
            hb_path = host / "var/lib/seeddesk/root-state-heartbeats/heartbeats-v1.json"
            self.assertFalse(hb_path.exists())

            # Existing heartbeat key IS refreshed while preserving first_ran_at.
            atomic_file.write_bytes(
                hb_path,
                json.dumps({"version": 1, "states": {state_id: {"first_ran_at": "2026-01-01T00:00:00Z", "last_ran_at": "2026-01-01T00:00:00Z"}}}).encode(),
            )
            hb_path.chmod(0o600)

            # Held claim refuses before touching packages or pending marker.
            other_id = "0" * 64
            activate_v1._atomic_write(current, (other_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            with patch.object(activate_v1, "detect_host_backend", return_value="pacman"), \
                    patch.object(activate_v1, "live_claim_version", side_effect=live_ver("2.0+new-1")), \
                    patch.object(activate_v1, "is_claim_held", return_value=True), \
                    self.assertRaisesRegex(activate_v1.ActivationError, "is held"):
                activate_v1.activate(state_id, self.uid, host=host, owner=self.uid, lock_path=lock_path)
            self.assertEqual(current.read_bytes(), (other_id + "\n").encode("ascii"))

            # Full pacman activation: -T check, pending written before -U, umask=0o022, reason restore, SUDO_UID unlock policy, current updated, heartbeat refreshed.
            def fake_run(cmd, **kwargs):
                if cmd[:2] in (["/usr/bin/pacman", "-T"], ["/usr/bin/pacman", "-U"]):
                    self.assertEqual((kwargs.get("umask"), kwargs.get("cwd")), (0o022, state_dir))
                    if cmd[1] == "-U":
                        # Pending must already be written before package mutation starts.
                        self.assertEqual(current.read_bytes(), b"pending\n")
                    return completed(args=cmd)
                if cmd[:2] == ["/usr/bin/pacman", "-Qqe"]:
                    return completed("seeddesk-host-install\n", args=cmd)
                if cmd[:2] == ["/usr/bin/pacman", "-Qqd"]:
                    return completed("glibc\n", args=cmd)
                if cmd == [str(spawner), "--publish-unlock-policy"]:
                    self.assertEqual(kwargs["env"]["SUDO_UID"], str(self.uid))
                    return completed(args=cmd)
                if cmd == [str(spawner), "--reconcile-background-work"]:
                    return completed("", "non-fatal", 1, cmd)
                raise AssertionError(f"unexpected subprocess call: {cmd}")

            with patch.object(activate_v1, "detect_host_backend", return_value="pacman"), \
                    patch.object(activate_v1, "live_claim_version", side_effect=live_ver("2.0+new-1")), \
                    patch.object(activate_v1, "is_claim_held", return_value=False), \
                    patch.object(activate_v1.subprocess, "run", side_effect=fake_run), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                activate_v1.activate(state_id, self.uid, host=host, owner=self.uid, lock_path=lock_path)
            self.assertEqual(current.read_bytes(), (state_id + "\n").encode("ascii"))
            self.assertIn("earlier limits", stderr.getvalue())
            refreshed = json.loads(hb_path.read_text())["states"][state_id]
            self.assertEqual(refreshed["first_ran_at"], "2026-01-01T00:00:00Z")
            self.assertNotEqual(refreshed["last_ran_at"], "2026-01-01T00:00:00Z")

            # Corrupt heartbeats-v1.json warns without failing an already-completed activation.
            atomic_file.write_text(hb_path, "{damaged\n")
            hb_path.chmod(0o600)
            with patch.object(activate_v1, "detect_host_backend", return_value="pacman"), \
                    patch.object(activate_v1, "live_claim_version", side_effect=live_ver("2.0+old-1")), \
                    patch("sys.stderr", io.StringIO()) as hb_err:
                activate_v1.activate(state_id, self.uid, host=host, owner=self.uid, lock_path=lock_path)
            self.assertIn("heartbeat timestamp could not be refreshed", hb_err.getvalue())

    def test_publish_lock_context_conforms_to_root_lock_context_schema(self):
        lock_ctx_mod = load_module("seeddesk_root_setup_lock_context_check", ROOT / "root/setup/lock_context.py")
        with tempfile.TemporaryDirectory() as temporary:
            lock_path = Path(temporary) / "seeddesk-run.lock"
            with activate_v1.hold_operation_lock(self.uid, lock_path=lock_path, owner=self.uid):
                raw = lock_path.read_text(encoding="utf-8")
                self.assertTrue(raw.endswith("\n"))
                doc = json.loads(raw)
                lock_ctx_mod.validate_context(doc)
                self.assertEqual((doc["purpose"], doc["mode"], doc["provenance"]),
                                 ("launcher_launch", "exclusive", "exclusive_acquisition"))

    def test_is_claim_held_covers_dpkg_pacman_dnf_and_fails_closed(self):
        # dpkg: hold (installed, unpacked, half-configured) vs config-files vs absent vs error
        for row, expected in (("hold\tinstalled\n", True), ("hold\tunpacked\n", True),
                              ("hold\thalf-configured\n", True), ("hold\tconfig-files\n", False),
                              ("install\tinstalled\n", False)):
            with patch.object(activate_v1.subprocess, "run", return_value=completed(row)):
                self.assertEqual(activate_v1.is_claim_held("dpkg", "seeddesk-host-install"), expected)
        # dpkg claim_present_for_activation includes unpacked/half-configured recovery states.
        for abbrev, present in (("ii ", True), ("iU ", True), ("iF ", True), ("rc ", False), ("un ", False)):
            with patch.object(activate_v1.subprocess, "run", return_value=completed(f"{abbrev}\t2.0+1\n")):
                self.assertEqual(activate_v1.claim_present_for_activation("dpkg", "seeddesk-host-development"), present)
        with patch.object(activate_v1.subprocess, "run", return_value=completed("", "dpkg-query: no packages found matching seeddesk-host-install\n", 1)):
            self.assertFalse(activate_v1.is_claim_held("dpkg", "seeddesk-host-install"))
        with patch.object(activate_v1.subprocess, "run", return_value=completed("", "corrupt status db", 2)):
            with self.assertRaises(activate_v1.ActivationError):
                activate_v1.is_claim_held("dpkg", "seeddesk-host-install")

        # pacman: IgnoreGroup with empty -Qg vs error
        pacman_replies = {
            ("/usr/bin/pacman-conf", "IgnorePkg"): "",
            ("/usr/bin/pacman-conf", "HoldPkg"): "pacman\n",
            ("/usr/bin/pacman-conf", "IgnoreGroup"): "seeddesk-*\n",
            ("/usr/bin/pacman", "-Qg"): "seeddesk-group seeddesk-host-install\n",
        }
        with patch.object(activate_v1.subprocess, "run", side_effect=lambda cmd, **_kw: completed(pacman_replies[tuple(cmd)], args=cmd)):
            self.assertTrue(activate_v1.is_claim_held("pacman", "seeddesk-host-install"))

        # dnf: glob + comment in versionlock list, no --quiet on --dump-main-config, fail closed
        dnf_replies = {
            ("/usr/bin/dnf", "--quiet", "versionlock", "list"): "Package name: seeddesk-host-dev* # hold\n",
            ("/usr/bin/dnf", "--dump-main-config"): "excludepkgs = foo, seeddesk-host-install\n",
        }
        with patch.object(activate_v1.subprocess, "run", side_effect=lambda cmd, **_kw: completed(dnf_replies[tuple(cmd)], args=cmd)):
            self.assertTrue(activate_v1.is_claim_held("dnf", "seeddesk-host-development"))
            self.assertTrue(activate_v1.is_claim_held("dnf", "seeddesk-host-install"))
            self.assertFalse(activate_v1.is_claim_held("dnf", "other-pkg"))
        with patch.object(activate_v1.subprocess, "run", return_value=completed("", "dnf failed", 1)):
            with self.assertRaises(activate_v1.ActivationError):
                activate_v1.is_claim_held("dnf", "seeddesk-host-install")

    def test_offline_precheck_and_install_for_dpkg_and_dnf(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            (host / "run").mkdir(mode=0o755)
            state_dir = host / "state"
            state_dir.mkdir(mode=0o755)

            # dpkg path
            pending_marks, dpkg_calls = [], []
            def fake_dpkg(cmd, **kwargs):
                dpkg_calls.append(cmd)
                self.assertEqual((kwargs.get("umask"), kwargs.get("cwd")), (0o022, state_dir))
                if "--simulate" in cmd:
                    self.assertEqual(pending_marks, [])
                    return completed("Inst seeddesk-host-install [2.0+new] (2.0+old local)\nConf seeddesk-host-install (2.0+old)\n", args=cmd)
                self.assertEqual(pending_marks, ["pending"])
                return completed(args=cmd)

            with patch.object(activate_v1.subprocess, "run", side_effect=fake_dpkg):
                activate_v1._offline_precheck_and_install(
                    "dpkg", state_dir, ["seeddesk-host-install"], ["seeddesk-host-install.deb"],
                    lambda: pending_marks.append("pending"), host=host, owner=self.uid,
                )
            self.assertEqual(len(dpkg_calls), 2)

            # dnf path (changed claim -> install --allow-downgrade, unchanged -> reinstall)
            pending_marks.clear()
            dnf_calls = []
            def fake_dnf(cmd, **kwargs):
                dnf_calls.append(cmd)
                self.assertEqual((kwargs.get("umask"), kwargs.get("cwd")), (0o022, state_dir))
                if "--setopt=tsflags=test" in cmd:
                    self.assertEqual(pending_marks, [])
                    if "install" in cmd:
                        return completed("Downgrading:\n seeddesk-host-install x86_64 2.0+old-1 @commandline 1 k\n"
                                         "   replacing seeddesk-host-install x86_64 2.0+new-1\nTransaction Summary:\n", args=cmd)
                    return completed("Reinstalling:\n seeddesk-host-development x86_64 2.0+same-1 @commandline 1 k\nTransaction Summary:\n", args=cmd)
                self.assertEqual(pending_marks, ["pending"])
                return completed(args=cmd)

            with patch.object(activate_v1, "live_claim_version",
                              side_effect=lambda _b, c: "2.0+new-1" if c == "seeddesk-host-install" else "2.0+same-1"), \
                    patch.object(activate_v1, "archive_evr_rpm",
                                 side_effect=lambda name, _d: "2.0+old-1" if "install" in name else "2.0+same-1"), \
                    patch.object(activate_v1.subprocess, "run", side_effect=fake_dnf):
                activate_v1._offline_precheck_and_install(
                    "dnf", state_dir, ["seeddesk-host-install", "seeddesk-host-development"],
                    ["seeddesk-host-install.rpm", "seeddesk-host-development.rpm"],
                    lambda: pending_marks.append("pending"), host=host, owner=self.uid,
                )
            self.assertEqual(len(dnf_calls), 4)


class SavedBuildCliTests(unittest.TestCase):
    def setUp(self):
        self.uid = os.geteuid()

    def _seed_switch_env(self, base: Path, *, current_is_new: bool = False, seed_build: bool = True):
        home, host = base / "home", base / "host"
        home.mkdir(mode=0o700)
        host.mkdir(mode=0o755)
        old_root, _, _ = _seed_root_state(host, backend="pacman", install_version="2.0+1-1", root_bytes=b"\x7fELFold")
        new_root, _, _ = _seed_root_state(host, backend="pacman", install_version="2.0+2-1", root_bytes=b"\x7fELFnew")
        current = host / "var/lib/seeddesk/current-root-state-id"
        active_root = new_root if current_is_new else old_root
        activate_v1._atomic_write(current, (active_root + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
        runtime_root = home / ".local/share/seeddesk/runtime"
        (runtime_root / "artifact").mkdir(parents=True, exist_ok=True)
        (runtime_root / "artifact").chmod(0o700)
        predecessor_nonce = "e" * 32
        nonce_path = runtime_root / "artifact" / saved_build_cli.ARTIFACT_NONCE_NAME
        atomic_file.write_text(nonce_path, predecessor_nonce)
        nonce_path.chmod(0o600)
        saved_build_id = None
        if seed_build:
            saved_build_id = _seed_user_saved_build(
                home, user_hash="c" * 64, root_state_id=new_root,
                first_ran_at="2026-01-01T00:00:00Z", last_ran_at="2026-01-02T00:00:00Z",
            )
        return types.SimpleNamespace(
            home=home, host=host, runtime_root=runtime_root, current=current,
            old_root=old_root, new_root=new_root, saved_build_id=saved_build_id,
            predecessor_nonce=predecessor_nonce, predecessor_user_hash="d" * 64,
            verify_stdout=json.dumps({
                "predecessor_artifact_nonce": predecessor_nonce,
                "predecessor_user_runtime_hash": "d" * 64,
            }) + "\n",
        )

    def test_list_payload_and_json_flags_with_pending_and_unverified_root_state(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            home, host = base / "home", base / "host"
            home.mkdir(mode=0o700)
            host.mkdir(mode=0o755)
            root_id, _, _ = _seed_root_state(host, backend="pacman", install_version="2.0+1-1")
            user_hash = "b" * 64
            saved_build_id = _seed_user_saved_build(
                home, user_hash=user_hash, root_state_id=root_id,
                first_ran_at="2026-01-01T00:00:00Z", last_ran_at="2026-01-02T00:00:00Z",
                build_id="deadbeef" * 5, commit_subject="Working saved build", acceptance="gated",
            )
            current = host / "var/lib/seeddesk/current-root-state-id"
            activate_v1._atomic_write(current, (root_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)

            # Seed active artifact/.saved-build-meta.json and loaded-build.json.
            runtime_root = home / ".local/share/seeddesk/runtime"
            (runtime_root / "artifact").mkdir(parents=True, exist_ok=True)
            (runtime_root / "artifact").chmod(0o700)
            for path, doc in (
                (runtime_root / "artifact/.saved-build-meta.json",
                 {"version": 1, "user_runtime_hash": user_hash, "loaded_build_id": saved_build_id}),
                (runtime_root / "loaded-build.json",
                 {"version": 1, "saved_build_id": saved_build_id, "user_runtime_hash": user_hash, "root_state_id": root_id}),
            ):
                atomic_file.write_bytes(path, json.dumps(doc).encode())
                path.chmod(0o600)

            payload = saved_build_cli.list_payload(uid=self.uid, home=home, host=host, root_owner=self.uid)
            self.assertEqual((payload["version"], payload["root_state_pending"], payload["root_state_unverified"], len(payload["saved_builds"])),
                             (1, False, False, 1))
            row = payload["saved_builds"][0]
            self.assertEqual((row["is_active"], row["is_pinned_loaded"], row["requires_root_switch"], row["root_state_available"]),
                             (True, True, False, True))

            # Pending root state marks root_state_pending=True and requires_root_switch=True.
            activate_v1._atomic_write(current, b"pending\n", 0o644, owner=self.uid, anchor=host)
            payload_pending = saved_build_cli.list_payload(uid=self.uid, home=home, host=host, root_owner=self.uid)
            self.assertTrue(payload_pending["root_state_pending"])
            self.assertFalse(payload_pending["root_state_unverified"])
            self.assertTrue(payload_pending["saved_builds"][0]["requires_root_switch"])
            self.assertTrue(payload_pending["saved_builds"][0]["root_state_available"])

            # Unverified root state marks root_state_unverified=True and refuses loading.
            activate_v1._atomic_write(current, b"corrupt\n", 0o644, owner=self.uid, anchor=host)
            payload_bad = saved_build_cli.list_payload(uid=self.uid, home=home, host=host, root_owner=self.uid)
            self.assertTrue(payload_bad["root_state_unverified"])
            self.assertFalse(payload_bad["saved_builds"][0]["root_state_available"])
            with self.assertRaisesRegex(saved_build_cli.SavedBuildCliError, "damaged or untrusted"):
                saved_build_cli.load_saved_build("1", uid=self.uid, home=home, host=host, root_owner=self.uid)

    def test_detect_live_session_reads_op1_and_op4_over_two_connections(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            host, runtime_dir = base / "host", base / "run_user/seeddesk"
            host.mkdir(mode=0o755)
            runtime_dir.mkdir(parents=True, exist_ok=True)
            runtime_dir.chmod(0o700)
            scope_rel = f"/user.slice/user-{self.uid}.slice/session-7.scope"
            scope = "/sys/fs/cgroup" + scope_rel
            (host / scope.lstrip("/")).mkdir(parents=True, exist_ok=True)
            activate_v1._atomic_write(host / "run/seeddesk/login-session", (scope + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            activate_v1._atomic_write(host / "run/seeddesk/running-v1", f"1\n{'a' * 64}\n{os.getpid()}\n777\n{scope}\n".encode("ascii"),
                                      0o644, owner=self.uid, anchor=host)
            (host / "proc/self").mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(host / "proc/self/cgroup", f"0::{scope_rel}/app.scope\n")
            proc_me = host / f"proc/{os.getpid()}"
            proc_me.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(proc_me / "stat", f"{os.getpid()} (spawner) " + " ".join(["0"] * 19 + ["777"]))
            atomic_file.write_text(proc_me / "cgroup", f"0::{scope_rel}/seeddesk/supervisor\n")
            server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            server.bind(os.fspath(runtime_dir / "session-supervisor-v1"))
            server.listen(4)
            seen_ops = []

            def serve():
                try:
                    for _ in range(2):
                        conn, _ = server.accept()
                        with conn:
                            op = conn.recv(1)
                            seen_ops.append(op)
                            if op == b"\x01":
                                conn.sendall(struct.pack("<BQIBIQ", 0, 7, 1234, 1, 0, 0))
                            elif op == b"\x04":
                                conn.sendall(struct.pack("<BI", 0, 1))
                finally:
                    server.close()

            worker = threading.Thread(target=serve, daemon=True)
            worker.start()
            in_live, contract = saved_build_cli.detect_live_session(self.uid, host=host, root_owner=self.uid, runtime_dir=runtime_dir)
            worker.join(timeout=5)
            self.assertEqual((in_live, contract, seen_ops), (True, 1, [b"\x01", b"\x04"]))

    def test_load_saved_build_pins_load_lock_verifies_before_root_handles_pkexec_failure_and_fallback_recovery(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = self._seed_switch_env(Path(temporary))
            saved_build_dir = env.runtime_root / "installations" / env.saved_build_id

            # 1. If pkexec fails, print TTY fallback instructions and do NOT run load-saved-build.
            def run_pkexec_fail(cmd, **_kwargs):
                if "verify-saved-build" in cmd:
                    # Assert .load.lock is pinned with LOCK_SH while verify-saved-build executes.
                    with open(saved_build_dir / ".load.lock", "r+b") as probe:
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(probe.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                    return completed(env.verify_stdout, args=cmd)
                if cmd[0] == saved_build_cli.PKEXEC_PATH:
                    self.assertIn("--disable-internal-agent", cmd)
                    return completed("", "dismissed", 126, cmd)
                raise AssertionError(f"unexpected command after pkexec failure: {cmd}")

            with patch.object(saved_build_cli.subprocess, "run", side_effect=run_pkexec_fail), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                rc = saved_build_cli.load_saved_build("1", non_interactive=True, uid=self.uid, home=env.home, host=env.host, root_owner=self.uid)
            self.assertEqual(rc, 126)
            self.assertIn(f"sudo {saved_build_cli.ACTIVATE_PATH} v1 {env.new_root}", stderr.getvalue())
            self.assertIn(f"/usr/lib/seeddesk/seeddesk-saved-build load {env.saved_build_id}", stderr.getvalue())

            # 2. If root switched and load-saved-build dies by unexpected signal, fallback writes both
            # login-build-notice-v1 and suppress-ready-record.json under install.lock.
            def run_killed_after_root(cmd, **_kwargs):
                if "verify-saved-build" in cmd:
                    return completed(env.verify_stdout, args=cmd)
                if cmd[0] == saved_build_cli.PKEXEC_PATH:
                    activate_v1._atomic_write(env.current, (env.new_root + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=env.host)
                    return completed(args=cmd)
                if "load-saved-build" in cmd:
                    return completed("", "", -signal.SIGKILL, cmd)
                raise AssertionError(f"unexpected command: {cmd}")

            with patch.object(saved_build_cli.subprocess, "run", side_effect=run_killed_after_root), \
                    patch.object(saved_build_cli, "detect_live_session", return_value=(False, None)), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                rc = saved_build_cli.load_saved_build("1", non_interactive=True, uid=self.uid, home=env.home, host=env.host, root_owner=self.uid)
            self.assertEqual(rc, 1)
            self.assertIn(f"sudo {saved_build_cli.ACTIVATE_PATH} v1 {env.old_root}", stderr.getvalue())
            self.assertTrue((env.runtime_root / saved_build_cli.LOGIN_NOTICE_NAME).read_text().startswith(saved_build_cli.SPLIT_BRAIN_PREFIX))
            self.assertEqual(
                json.loads((env.runtime_root / saved_build_cli.SUPPRESS_READY_NAME).read_text()),
                {"version": 1, "user_runtime_hash": env.predecessor_user_hash,
                 "root_state_id": env.new_root, "previous_root_state_id": env.old_root},
            )

    def test_selector_parsing_handles_numeric_prefixes_and_symlinked_artifact_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            home = base / "home"
            home.mkdir(mode=0o700)
            # Precomputed user_runtime_hash whose saved_build_id starts with "01".
            leading_zero_hash = "0e1d41d0d15994a0d1678e31f4ca8e61a658d2733fd9755c557f2e31677ac447"
            leading_zero_id = "015f3cfd66068a8678ea7aacbd9e4c73dbccba9281846d7760d903bce8f6a103"

            first_id = _seed_user_saved_build(
                home, user_hash="a" * 64, root_state_id="",
                first_ran_at="2026-01-05T00:00:00Z", last_ran_at="2026-01-05T00:00:00Z",
            )
            inst_dir = home / ".local/share/seeddesk/runtime/installations"
            # Empty or non-hex selectors must never match the sole saved build.
            for bad_selector in ("", "xyz", "01-bad"):
                with self.assertRaises(saved_build_cli.SavedBuildCliError):
                    saved_build_cli._pin_target_saved_build(inst_dir, bad_selector, self.uid)

            second_id = _seed_user_saved_build(
                home, user_hash=leading_zero_hash, root_state_id="",
                first_ran_at="2026-01-01T00:00:00Z", last_ran_at="2026-01-01T00:00:00Z",
            )
            self.assertEqual(second_id, leading_zero_id)

            # Index "1" selects newest saved_build; "01" selects the saved build with hex prefix "01", NOT index 1.
            for selector, expected in (("1", first_id), ("01", second_id)):
                sid, _, dir_fd, lock_fd = saved_build_cli._pin_target_saved_build(inst_dir, selector, self.uid)
                os.close(lock_fd)
                os.close(dir_fd)
                self.assertEqual(sid, expected)

            # Replacing <saved_build_id>/artifact with a symlink excludes that saved build from listing and refuses loading.
            target_artifact = inst_dir / second_id / "artifact"
            decoy = base / "decoy-artifact"
            decoy.mkdir(mode=0o700)
            atomic_file.write_text(decoy / "seeddeskctl", "#!/bin/sh\nexit 0\n")
            (decoy / "seeddeskctl").chmod(0o500)
            (target_artifact / "seeddeskctl").unlink()
            target_artifact.rmdir()
            target_artifact.symlink_to(decoy)
            listed = saved_build_cli.list_saved_builds(uid=self.uid, home=home, host=base, root_owner=self.uid)
            self.assertEqual([row["saved_build_id"] for row in listed], [first_id])

    def test_root_record_reads_traverse_execute_only_private_root_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            root_id, _, _ = _seed_root_state(host, backend="pacman", install_version="2.0+1-1")
            activate_v1._atomic_write(host / "var/lib/seeddesk/current-root-state-id",
                                      (root_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            private_root = host / "var/lib/seeddesk"
            private_root.chmod(0o111)
            try:
                self.assertEqual(saved_build_cli.read_current_root_state(host=host, root_owner=self.uid), ("valid", root_id))
                self.assertTrue(saved_build_cli.root_state_archive_exists(root_id, host=host, root_owner=self.uid))
            finally:
                private_root.chmod(0o755)

    def test_sigint_after_root_switch_writes_split_brain_recovery_markers(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = self._seed_switch_env(Path(temporary))

            def fake_verify(cmd, **_kwargs):
                self.assertIn("verify-saved-build", cmd)
                return completed(env.verify_stdout, args=cmd)

            def fake_pkexec_sigint(cmd, **_kwargs):
                self.assertEqual(cmd[0], saved_build_cli.PKEXEC_PATH)
                activate_v1._atomic_write(env.current, (env.new_root + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=env.host)
                return completed(args=cmd), True

            with patch.object(saved_build_cli.subprocess, "run", side_effect=fake_verify), \
                    patch.object(saved_build_cli, "_run_with_deferred_sigint", side_effect=fake_pkexec_sigint), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                rc = saved_build_cli.load_saved_build("1", non_interactive=True, uid=self.uid, home=env.home, host=env.host, root_owner=self.uid)
            self.assertEqual(rc, 130)
            self.assertIn(f"sudo {saved_build_cli.ACTIVATE_PATH} v1 {env.old_root}", stderr.getvalue())
            self.assertIn(f"/usr/lib/seeddesk/seeddesk-saved-build load {env.saved_build_id}", stderr.getvalue())
            self.assertTrue((env.runtime_root / saved_build_cli.LOGIN_NOTICE_NAME).read_text().startswith(saved_build_cli.SPLIT_BRAIN_PREFIX))
            self.assertEqual(json.loads((env.runtime_root / saved_build_cli.SUPPRESS_READY_NAME).read_text())["root_state_id"], env.new_root)

    def test_compute_clean_artifact_hash_framing_exclusions_and_empty_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            artifact = Path(temporary) / "artifact"
            artifact.mkdir(mode=0o700)
            # Empty artifact directory must return None, not the empty-digest constant.
            self.assertIsNone(saved_build_cli.compute_clean_artifact_hash(artifact, self.uid))

            # Excluded files and directories do not affect the hash.
            for dirname, filename, data in (("active-applications", "ignored", b"x"),
                                            ("session", "seeddesk-session", b"ignored-session")):
                (artifact / dirname).mkdir(mode=0o700)
                atomic_file.write_bytes(artifact / dirname / filename, data)
            atomic_file.write_bytes(artifact / ".installation-nonce-v1", b"a" * 32)
            atomic_file.write_bytes(artifact / ".saved-build-meta.json", b"{}\n")

            (artifact / "bin").mkdir(mode=0o700)
            exe = artifact / "bin/tool"
            atomic_file.write_bytes(exe, b"hello")
            exe.chmod(0o500)
            data = artifact / "data.txt"
            atomic_file.write_bytes(data, b"world!")
            data.chmod(0o400)

            expected = hashlib.sha256()
            expected.update(b"seeddesk-user-runtime-v1\0")
            expected.update(b"bin/tool\0" + struct.pack("<Q", 5) + b"\x01hello")
            expected.update(b"data.txt\0" + struct.pack("<Q", 6) + b"\x00world!")
            self.assertEqual(saved_build_cli.compute_clean_artifact_hash(artifact, self.uid), expected.hexdigest())

    def test_fallback_only_if_missing_replaces_empty_notice_and_stale_suppress_but_preserves_matching(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = self._seed_switch_env(Path(temporary), current_is_new=True, seed_build=False)

            # Pre-seed a 0-byte cleared login-build-notice-v1 (as normal SeedDesk login leaves)
            # and a stale suppress-ready-record.json targeting an unrelated root state.
            notice_path = env.runtime_root / saved_build_cli.LOGIN_NOTICE_NAME
            atomic_file.write_bytes(notice_path, b"")
            notice_path.chmod(0o600)
            suppress_path = env.runtime_root / saved_build_cli.SUPPRESS_READY_NAME
            atomic_file.write_bytes(
                suppress_path,
                json.dumps({"version": 1, "user_runtime_hash": "1" * 64, "root_state_id": "2" * 64, "previous_root_state_id": ""}).encode("utf-8"),
            )
            suppress_path.chmod(0o600)

            marker_kwargs = dict(
                previous_root_kind="valid", previous_root_id=env.old_root, target_root_id=env.new_root,
                target_user_hash="c" * 64, predecessor_nonce=env.predecessor_nonce,
                predecessor_user_hash=env.predecessor_user_hash, live_restart_attempted=False,
                only_if_missing=True, host=env.host, root_owner=self.uid,
            )
            saved_build_cli._write_fallback_recovery_markers(env.runtime_root, self.uid, **marker_kwargs)
            written_notice = notice_path.read_text(encoding="utf-8")
            self.assertTrue(written_notice.startswith(saved_build_cli.SPLIT_BRAIN_PREFIX))
            self.assertIn(env.old_root, written_notice)
            written_suppress = json.loads(suppress_path.read_text(encoding="utf-8"))
            self.assertEqual((written_suppress["user_runtime_hash"], written_suppress["root_state_id"]), ("d" * 64, env.new_root))

            # A richer matching notice written by load-saved-build is preserved when only_if_missing=True.
            custom_notice = f"{saved_build_cli.SPLIT_BRAIN_PREFIX} detailed rust reason; run sudo {saved_build_cli.ACTIVATE_PATH} v1 {env.old_root}"
            atomic_file.write_text(notice_path, custom_notice)
            notice_path.chmod(0o600)
            saved_build_cli._write_fallback_recovery_markers(env.runtime_root, self.uid, **marker_kwargs)
            self.assertEqual(notice_path.read_text(encoding="utf-8"), custom_notice)

    def test_corrupt_pacman_archive_raises_clean_activation_error(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "seeddesk-host-install.pkg.tar.xz"
            atomic_file.write_bytes(archive, b"corrupt-xz-bytes")
            archive.chmod(0o644)
            with self.assertRaisesRegex(activate_v1.ActivationError, "corrupt pacman archive"):
                activate_v1._check_pacman_archive(archive)
            with self.assertRaisesRegex(activate_v1.ActivationError, "corrupt pacman archive"):
                activate_v1.archive_claim_version("pacman", archive)


if __name__ == "__main__":
    unittest.main()
