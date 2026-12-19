"""Deterministic unit tests for root/setup/root_states.py."""
from __future__ import annotations

from contextlib import nullcontext
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest.mock import Mock, patch

from root_test_fixture import (
    ROOT,
    completed,
    make_pacman_archive,
    seed_archived_state,
    seed_maintenance_host,
)

_original_path = sys.path[:]
sys.path.insert(0, str(ROOT / "root/scripts"))
import atomic_file  # noqa: E402

_tooling_spec = importlib.util.spec_from_file_location("root_states_tooling_locks", ROOT / "root/scripts/lock_context.py")
_tooling_lock_context = importlib.util.module_from_spec(_tooling_spec)
sys.modules[_tooling_spec.name] = _tooling_lock_context
_tooling_spec.loader.exec_module(_tooling_lock_context)
sys.modules.pop("lock_context", None)

sys.path.insert(0, str(ROOT / "root/setup"))
import publication  # noqa: E402
import root_states  # noqa: E402

sys.path[:] = _original_path
sys.modules["lock_context"] = _tooling_lock_context


def _seed_maintenance(host: Path, **kw) -> dict:
    return seed_maintenance_host(host, publication, **kw)


def _seed_archived_state(host: Path, **kw) -> tuple[str, Path, dict]:
    return seed_archived_state(host, root_states.compute_root_state_id, publication_mod=publication, **kw)


class RootStatesTests(unittest.TestCase):
    def setUp(self):
        self.uid = os.geteuid()

    def _stage_carry_forward(self, host: Path, stage: Path, maint: dict):
        with patch.object(root_states, "live_claim_version",
                          side_effect=lambda _b, c: "2.0+11-1" if c == "seeddesk-host-install" else None), \
                patch.object(root_states, "is_claim_held", return_value=False):
            mutation = root_states.begin_setup_mutation(
                "pacman", stage, (), package_due=False, maintenance_error="", host=host, owner=self.uid
            )
            candidate = root_states.stage_candidate(
                "pacman", stage, (), maint, mutation, host=host, owner=self.uid, stage_anchor=host
            )
        return mutation, candidate

    def _commit(self, candidate, host: Path, *, operation_lock_fn=None):
        with patch.object(root_states.lock_context, "held_flock", return_value=nullcontext()), \
                patch.object(root_states.lock_context, "publish_exclusive_context"):
            return root_states.commit_staged(
                candidate,
                types.SimpleNamespace(pw_uid=self.uid),
                operation_lock_fn=operation_lock_fn or (lambda _a: nullcontext(Mock())),
                host=host,
                owner=self.uid,
            )

    def _sweep_corrupt_heartbeat(self, host: Path, hb_dir: Path, hb_file: Path, sid2: str, content: str) -> str:
        atomic_file.write_text(hb_file, content)
        hb_file.chmod(0o600)
        hb_fd = os.open(hb_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            with patch("sys.stderr", io.StringIO()) as stderr:
                root_states._sweep_and_gc(sid2, hb_fd, host=host, owner=self.uid)
            return stderr.getvalue()
        finally:
            os.close(hb_fd)

    def test_read_current_state_id_handles_all_four_states(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("absent", None))
            current = host / "var/lib/seeddesk/current-root-state-id"
            publication.write(current, b"pending\n", 0o644, owner=self.uid, anchor=host)
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("pending", None))
            valid_id = "f" * 64
            publication.write(current, (valid_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("valid", valid_id))
            for bad in (b"F" * 64 + b"\n", b"short\n", valid_id.encode("ascii")):
                publication.write(current, bad, 0o644, owner=self.uid, anchor=host)
                self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid)[0], "unverified")
            publication.write(current, (valid_id + "\n").encode("ascii"), 0o600, owner=self.uid, anchor=host)
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid)[0], "unverified")

    def test_archive_version_reads_dpkg_pacman_and_dnf_metadata(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            pkg = directory / "seeddesk-host-install.pkg.tar.xz"
            make_pacman_archive(pkg, "seeddesk-host-install", "2.0+abc-1")
            self.assertEqual(root_states.archive_version("pacman", pkg), "2.0+abc-1")
            for backend, name, reply, expected in (
                ("dpkg", "a.deb", "2.0+abc\n", "2.0+abc"),
                ("dnf", "a.rpm", "2.0+abc-1\n", "2.0+abc-1"),
            ):
                with patch.object(root_states.subprocess, "run", return_value=completed(reply)):
                    self.assertEqual(root_states.archive_version(backend, directory / name), expected)

    def test_verify_archived_state_and_strict_needs_archive_repair(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            _seed_maintenance(host)
            # Absent current-root-state-id on a pre-feature host does not trigger repair by itself.
            self.assertFalse(root_states.needs_archive_repair(host=host, owner=self.uid))
            state_id, state_dir, _ = _seed_archived_state(host, backend="pacman", install_version="2.0+1-1")
            current = host / "var/lib/seeddesk/current-root-state-id"
            publication.write(current, (state_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            self.assertEqual(root_states.verify_archived_state(state_id, host=host, owner=self.uid)["root_state_id"], state_id)
            with patch.object(root_states, "live_claim_version", return_value="2.0+1-1"):
                self.assertFalse(root_states.needs_archive_repair(host=host, owner=self.uid))
            # Live claim drift triggers repair.
            with patch.object(root_states, "live_claim_version", return_value="2.0+2-1"):
                self.assertTrue(root_states.needs_archive_repair(host=host, owner=self.uid))
            # Live maintenance drift triggers repair.
            _seed_maintenance(host, root_bytes=b"\x7fELFroot-v2")
            with patch.object(root_states, "live_claim_version", return_value="2.0+1-1"):
                self.assertTrue(root_states.needs_archive_repair(host=host, owner=self.uid))
            _seed_maintenance(host, root_bytes=b"\x7fELFroot-v1")
            # Corrupted archived file triggers repair.
            atomic_file.write_bytes(state_dir / "seeddeskctl-root", b"\x7fELFtampered")
            (state_dir / "seeddeskctl-root").chmod(0o555)
            with patch.object(root_states, "live_claim_version", return_value="2.0+1-1"):
                self.assertTrue(root_states.needs_archive_repair(host=host, owner=self.uid))
            # Pending marker triggers repair.
            publication.write(current, b"pending\n", 0o644, owner=self.uid, anchor=host)
            self.assertTrue(root_states.needs_archive_repair(host=host, owner=self.uid))

    def test_begin_setup_mutation_handles_held_base_without_carry_forward_and_reconciles_phase_b(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            current = host / "var/lib/seeddesk/current-root-state-id"
            old_id = "1" * 64
            publication.write(current, (old_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            with patch.object(root_states, "live_claim_version", return_value="2.0+held-1"), \
                    patch.object(root_states, "is_claim_held", return_value=True), \
                    patch("sys.stderr", io.StringIO()) as stderr:
                mutation = root_states.begin_setup_mutation(
                    "pacman", host, (), package_due=True, maintenance_error="", host=host, owner=self.uid
                )
            self.assertTrue(mutation.withdrew_to_absent)
            self.assertFalse(mutation.wrote_pending)
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("absent", None))
            self.assertIn("seeddesk-host-install is held", stderr.getvalue())

            # A file re-written between the two lock holds is reconciled back to absent in phase B.
            publication.write(current, (old_id + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            republished = []
            maint = _seed_maintenance(host, root_bytes=b"\x7fELFroot-v1")
            _seed_maintenance(host, root_bytes=b"\x7fELFroot-drifted")
            root_states.reconcile_phase_b(
                mutation, maint, maintenance_error="",
                republish_maintenance=lambda: republished.append(True), host=host, owner=self.uid,
            )
            self.assertEqual(republished, [True])
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("absent", None))

    def test_stage_and_commit_with_carry_forward_concurrent_guard_dead_incoming_sweep_and_lru_gc(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            stage = host / "stage"
            stage.mkdir(mode=0o755)
            _seed_maintenance(host)
            # Pre-seed 12 confirmed archived states + 1 unconfirmed + 1 dead .incoming dir + 1 live .incoming dir.
            confirmed_ids, heartbeats = [], {}
            for idx in range(12):
                sid, _, _ = _seed_archived_state(
                    host, backend="pacman", install_version=f"2.0+{idx}-1",
                    root_bytes=f"\x7fELFroot-{idx}".encode("ascii"),
                )
                confirmed_ids.append(sid)
                ts = f"2026-01-{idx + 1:02d}T00:00:00Z"
                heartbeats[sid] = {"first_ran_at": ts, "last_ran_at": ts}
            unconfirmed_id, _, _ = _seed_archived_state(
                host, backend="pacman", install_version="2.0+99-1", root_bytes=b"\x7fELFroot-unconfirmed"
            )
            hb_dir = host / "var/lib/seeddesk/root-state-heartbeats"
            hb_dir.mkdir(parents=True, exist_ok=True)
            hb_dir.chmod(0o700)
            atomic_file.write_bytes(
                hb_dir / "heartbeats-v1.json",
                (json.dumps({"version": 1, "states": heartbeats}, sort_keys=True) + "\n").encode("utf-8"),
            )
            (hb_dir / "heartbeats-v1.json").chmod(0o600)

            states_dir = host / "var/lib/seeddesk/root-states"
            dead_incoming = states_dir / ".incoming-999999-1-deadbeef"
            dead_incoming.mkdir(mode=0o755)
            live_incoming = states_dir / f".incoming-{os.getpid()}-{root_states._self_start_ticks()}-cafebabe"
            live_incoming.mkdir(mode=0o755)

            # Stage a new state using carry-forward for install from confirmed_ids[-1] + new maintenance.
            new_maint = _seed_maintenance(host, root_bytes=b"\x7fELFroot-new")
            mutation, candidate = self._stage_carry_forward(host, stage, new_maint)
            self.assertTrue(mutation.wrote_pending)
            self.assertIsNotNone(candidate)
            assert candidate is not None

            # Concurrent change check: if current-root-state-id is no longer pending, commit aborts cleanly.
            current = host / "var/lib/seeddesk/current-root-state-id"
            publication.write(current, (confirmed_ids[-1] + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)
            with patch("sys.stderr", io.StringIO()):
                committed = self._commit(candidate, host)
            self.assertFalse(committed)
            self.assertFalse(candidate.staging_dir.exists())

            # Re-stage and commit properly; verify LRU GC keeps current + 10 newest confirmed,
            # removes unconfirmed & 2 oldest confirmed & dead incoming, keeps live incoming, and prunes heartbeats.
            _, candidate = self._stage_carry_forward(host, stage, new_maint)
            assert candidate is not None
            with patch.object(root_states, "live_claim_version",
                              side_effect=lambda _b, c: "2.0+11-1" if c == "seeddesk-host-install" else None):
                self.assertTrue(self._commit(candidate, host))
            self.assertEqual(root_states.read_current_state_id(host=host, owner=self.uid), ("valid", candidate.root_state_id))
            self.assertFalse(dead_incoming.exists())
            self.assertTrue(live_incoming.exists())
            for removed in (unconfirmed_id, confirmed_ids[0], confirmed_ids[1]):
                self.assertFalse((states_dir / removed).exists())
            for kept in (*confirmed_ids[2:], candidate.root_state_id):
                self.assertTrue((states_dir / kept).is_dir())
            pruned_hb = json.loads((hb_dir / "heartbeats-v1.json").read_text())["states"]
            self.assertEqual(set(pruned_hb), set(confirmed_ids[2:]))

    def test_corrupt_heartbeats_preserves_all_archived_states_and_corrupt_state_json_is_skipped_in_carry_forward(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            sid1, _, _ = _seed_archived_state(host, backend="pacman", install_version="2.0+1-1", root_bytes=b"\x7fELF1")
            sid2, _, _ = _seed_archived_state(host, backend="pacman", install_version="2.0+2-1", root_bytes=b"\x7fELF2")
            hb_dir = host / "var/lib/seeddesk/root-state-heartbeats"
            hb_dir.mkdir(parents=True, exist_ok=True)
            hb_dir.chmod(0o700)
            hb_file = hb_dir / "heartbeats-v1.json"
            states_dir = host / "var/lib/seeddesk/root-states"

            # Corrupt JSON and a malformed entry inside "states" must both fail closed and abort GC.
            malformed_entry = json.dumps({
                "version": 1,
                "states": {sid1: {"first_ran_at": "2026-01-01T00:00:00Z", "last_ran_at": ""}},
            }) + "\n"
            for bad_content in ("{corrupt json\n", malformed_entry):
                self.assertIn("skipping root-state garbage collection",
                              self._sweep_corrupt_heartbeat(host, hb_dir, hb_file, sid2, bad_content))
                self.assertTrue((states_dir / sid1).is_dir())
                self.assertTrue((states_dir / sid2).is_dir())
                self.assertEqual(hb_file.read_text(), bad_content)

            # A corrupt state directory with non-dict archive metadata must be skipped cleanly, not crash.
            bad_id = "0" * 64
            bad_dir = states_dir / bad_id
            bad_dir.mkdir(mode=0o755)
            atomic_file.write_bytes(
                bad_dir / "state.json",
                json.dumps({
                    "version": 1, "backend": "pacman",
                    "claim_versions": {"seeddesk-host-install": "2.0+2-1"},
                    "archives": {"seeddesk-host-install.pkg.tar.xz": None},
                }).encode(),
            )
            (bad_dir / "state.json").chmod(0o644)
            self.assertEqual(
                root_states.find_carry_forward_archive("pacman", "seeddesk-host-install", "2.0+2-1", bad_id, host=host, owner=self.uid),
                states_dir / sid2 / "seeddesk-host-install.pkg.tar.xz",
            )

    def test_is_claim_held_matches_dnf_globs_comments_and_fails_closed(self):
        commands = []
        def fake_dnf(cmd, **_kwargs):
            commands.append(cmd)
            if cmd == ["/usr/bin/dnf", "--quiet", "versionlock", "list"]:
                return completed("Package name: seeddesk-host-* # pinned by admin\n", args=cmd)
            if cmd == ["/usr/bin/dnf", "--dump-main-config"]:
                return completed("excludepkgs = other-pkg\n", args=cmd)
            raise AssertionError(f"unexpected dnf command: {cmd}")

        with patch.object(root_states.subprocess, "run", side_effect=fake_dnf):
            self.assertTrue(root_states.is_claim_held("dnf", "seeddesk-host-install"))
            self.assertFalse(root_states.is_claim_held("dnf", "unrelated-pkg"))
        self.assertIn(["/usr/bin/dnf", "--dump-main-config"], commands)

        for row, expected in (("hold\tunpacked\n", True), ("hold\tconfig-files\n", False)):
            with patch.object(root_states.subprocess, "run", return_value=completed(row)):
                self.assertEqual(root_states.is_claim_held("dpkg", "seeddesk-host-install"), expected)
        with patch.object(root_states.subprocess, "run", return_value=completed("", "db locked", 2)):
            for backend in ("dpkg", "dnf"):
                with self.assertRaises(ValueError):
                    root_states.is_claim_held(backend, "seeddesk-host-install")

    def test_commit_staged_cleans_incoming_directory_on_failure(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            staging = host / "var/lib/seeddesk/root-states/.incoming-1-1-deadbeef"
            staging.mkdir(parents=True, exist_ok=True)
            candidate = root_states.StagedCandidate(
                staging_dir=staging, root_state_id="a" * 64, wrote_pending=True,
                state={"backend": "pacman", "claim_versions": {}, "maintenance": {}},
            )
            with self.assertRaisesRegex(OSError, "lock interrupted"):
                self._commit(candidate, host, operation_lock_fn=Mock(side_effect=OSError("lock interrupted")))
            self.assertFalse(staging.exists())

    def test_corrupt_pacman_archive_raises_value_error_and_recovers_cleanly(self):
        with tempfile.TemporaryDirectory() as temporary:
            host = Path(temporary)
            host.chmod(0o755)
            _seed_maintenance(host)
            _, state_dir, _ = _seed_archived_state(host, backend="pacman", install_version="2.0+1-1")
            pkg = state_dir / "seeddesk-host-install.pkg.tar.xz"
            atomic_file.write_bytes(pkg, b"not-valid-xz-archive")
            pkg.chmod(0o644)
            # Re-stamp state.json sha256/bytes so archive_version() itself executes on the corrupt file.
            state_doc = json.loads((state_dir / "state.json").read_text())
            state_doc["archives"]["seeddesk-host-install.pkg.tar.xz"] = {
                "sha256": hashlib.sha256(b"not-valid-xz-archive").hexdigest(),
                "bytes": len(b"not-valid-xz-archive"),
            }
            corrupt_sid = root_states.compute_root_state_id("pacman", state_doc["archives"], state_doc["maintenance"])
            state_doc["root_state_id"] = corrupt_sid
            corrupt_dir = state_dir.parent / corrupt_sid
            state_dir.rename(corrupt_dir)
            atomic_file.write_bytes(
                corrupt_dir / "state.json",
                (json.dumps(state_doc, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
            )
            (corrupt_dir / "state.json").chmod(0o644)
            publication.write(host / "var/lib/seeddesk/current-root-state-id",
                              (corrupt_sid + "\n").encode("ascii"), 0o644, owner=self.uid, anchor=host)

            with self.assertRaisesRegex(ValueError, "corrupt pacman archive"):
                root_states.archive_version("pacman", corrupt_dir / "seeddesk-host-install.pkg.tar.xz")
            self.assertTrue(root_states.needs_archive_repair(host=host, owner=self.uid))
            self.assertIsNone(
                root_states.find_carry_forward_archive("pacman", "seeddesk-host-install", "2.0+1-1", corrupt_sid, host=host, owner=self.uid)
            )


if __name__ == "__main__":
    unittest.main()
