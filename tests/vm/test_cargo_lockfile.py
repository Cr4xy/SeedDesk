"""
Tests scripts/cargo_lockfile.py with the real Cargo resolver over an offline crates.io fixture (no
downloads).
Guards against lockfile entries landing under the wrong package, shared-crate dep propagation,
dropped unused deps, and moving pinned or unpinned releases.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
from contextlib import redirect_stdout
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import cargo_lockfile  # noqa: E402
import crate_standing  # noqa: E402
import dependency_security  # noqa: E402
import rust_toolchain  # noqa: E402
from gate_script_fixture import copy_gate_scripts  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402
from dependency_security import CRATES_IO_SOURCE  # noqa: E402

INTERFACE = '{ version = "*", registry = "seeddesk-app-api" }'


def checksum(name: str, version: str) -> str:
    return hashlib.sha256(f"{name}-{version}".encode()).hexdigest()


def index_record(name: str, version: str, *, cksum: str | None = None) -> bytes:
    value = {
        "name": name,
        "vers": version,
        "deps": [],
        "cksum": cksum or checksum(name, version),
        "features": {},
        "yanked": False,
        "pubtime": "2026-01-01T00:00:00Z",
    }
    return json.dumps(value, separators=(",", ":")).encode() + b"\n"


class FixtureRecords:
    """crates.io's index as the fixture has it: more releases than any
    lockfile pins, so a test sees which ones Cargo was offered."""

    def __init__(self, extra: dict[str, bytes] | None = None) -> None:
        self.index = {
            "settled": b"".join(index_record("settled", version)
                                for version in ("1.0.0", "1.4.0", "1.9.0")),
            "helper": b"".join(index_record("helper", version) for version in ("1.2.0", "1.3.0")),
            "unheard": index_record("unheard", "1.0.0"),
        }
        self.index.update(extra or {})
        self.asked: list[str] = []

    def registry_index_name(self, name: str) -> bytes:
        self.asked.append(name)
        return self.index[name]


class AdoptionRecords(FixtureRecords):
    """Only public network/table providers are fixtures; real checks execute."""
    def __init__(self, failure: str | None = None):
        super().__init__()
        direct = json.loads(index_record("unheard", "1.0.0"))
        direct["deps"] = [{"name": "new-helper", "req": "1", "features": [], "optional": False,
                           "default_features": True, "target": None, "kind": "normal", "registry": None}]
        self.index["unheard"] = json.dumps(direct).encode() + b"\n"
        self.index["new-helper"] = index_record("new-helper", "1.0.0")
        self.failure = failure
        self.checked = []

    def registry_index(self, package):
        self.checked.append(package.name)
        if package.name == "new-helper" and self.failure == "registry-unavailable":
            raise dependency_security.PrecheckError("fixture registry unavailable")
        raw = self.registry_index_name(package.name)
        if package.name == "new-helper" and self.failure == "registry-refusal":
            record = json.loads(raw)
            record["yanked"] = True
            return json.dumps(record).encode() + b"\n"
        return raw

    def osv_query(self, packages):
        if self.failure == "osv-unavailable":
            raise dependency_security.PrecheckError("fixture OSV unavailable")
        return {"results": [{"vulns": [{"id": "RUSTSEC-2026-9999"}]} if
                package.name == "new-helper" and self.failure == "osv-refusal" else {} for package in packages]}

    def osv_advisory(self, advisory):
        return {"id": advisory, "summary": "Fixture vulnerability", "affected": [
            {"package": {"ecosystem": "crates.io", "name": "new-helper"}, "versions": ["1.0.0"]}]}

    def crate_standing_source(self):
        if self.failure == "standing-unavailable":
            raise crate_standing.StandingUnavailable("fixture standing unavailable")
        if self.failure == "standing-refusal":
            from datetime import datetime, timezone
            return crate_standing.FixedStanding(crate_standing.StandingTable({},
                dump_time=datetime(2026, 1, 1, tzinfo=timezone.utc)))
        return crate_standing.FixedStanding.everything_established()


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, textwrap.dedent(text), encoding="utf-8")


def _git(cwd: Path, *arguments: str) -> None:
    subprocess.run(["/usr/bin/git", *arguments], cwd=cwd, check=True)


def _commit_fixture(root: Path) -> None:
    """The wrapper identifies an app by its checkout's revision."""
    _git(root, "add", "-A")
    _git(root, "-c", "user.name=Fixture", "-c", "user.email=fixture@invalid", "commit", "-qm", "Fixture")


def _package_manifest(name: str, dependencies: str = "") -> str:
    body = f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n'
    return f"{body}\n[dependencies]\n{dependencies}\n" if dependencies else body


def locked(name: str, version: str) -> str:
    return (f'\n[[package]]\nname = "{name}"\nversion = "{version}"\n'
            f'source = "{CRATES_IO_SOURCE}"\nchecksum = "{checksum(name, version)}"\n')


class LockfileTests(unittest.TestCase):
    def setUp(self) -> None:
        self.enterContext(patch.object(cargo_lockfile.app_location,
            "host_repositories", return_value=()))
        self.root = root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="cargo-lockfile-"))) / "checkout"
        root.mkdir()
        write(root / ".gitignore", "/app-repositories/\n")
        shutil.copy2(ROOT / "rust-toolchain.toml", root / "rust-toolchain.toml")
        write(root / "TestJobDefinitions.json",
              json.dumps({"app_api_crates": ["fixture-kit", "fixture-mark"]}))
        write(root / "Cargo.toml", _package_manifest("fixture-root", 'helper = "1"\nsettled = "1"'))
        write(root / "src/lib.rs", "")
        # The root pins the releases the rest of SeedDesk uses, not the newest.
        write(root / "Cargo.lock", "version = 4\n\n"
              '[[package]]\nname = "fixture-root"\nversion = "0.1.0"\n'
              'dependencies = [\n "helper",\n "settled",\n]\n'
              + locked("helper", "1.2.0") + locked("settled", "1.4.0"))
        write(root / "crates/fixture-mark/Cargo.toml", _package_manifest("fixture-mark"))
        write(root / "crates/fixture-mark/src/lib.rs", "")
        self.kit_manifest(dependencies='settled = "1"')
        write(root / "crates/apps/fixture-kit/src/lib.rs", "")
        write(root / "apps/demo/Cargo.toml",
              _package_manifest("demo", f"fixture-kit = {INTERFACE}\nfixture-mark = {INTERFACE}"))
        write(root / "apps/demo/src/main.rs", "fn main() {}\n")
        _git(root, "init", "-q", "-b", "main")
        self.lockfile = root / "apps/demo/Cargo.lock"
        self.demo = cargo_lockfile.scope_for(root, root / "apps/demo/Cargo.toml")
        self.everything = (cargo_lockfile.scope_for(root, root / "Cargo.toml"), self.demo)

    def kit_manifest(self, *, dependencies: str) -> None:
        write(self.root / "crates/apps/fixture-kit/Cargo.toml", _package_manifest("fixture-kit", dependencies))

    def run_demo(self, *, check: bool = False, records: FixtureRecords | None = None,
                 adopt_exact: dict[str, str] | None = None):
        return cargo_lockfile.run(
            self.root, (self.demo,), check=check, everything=() if check else self.everything,
            records=records or FixtureRecords(), adopt_exact=adopt_exact)

    def run_lock(self, *, check: bool, records: FixtureRecords | None = None):
        outcomes = self.run_demo(check=check, records=records)
        printed = io.StringIO()
        with redirect_stdout(printed):
            fine = cargo_lockfile.report(outcomes, self.root, check=check)
        return fine, printed.getvalue()

    def written(self) -> bytes:
        fine, text = self.run_lock(check=False)
        self.assertTrue(fine, text)
        return self.lockfile.read_bytes()

    def test_lockfile_writer_refuses_inheritance_before_running_cargo(self) -> None:
        app = self.root / "apps/demo"
        for extra in ('[workspace.dependencies]\n',
                      '[dependencies]\nfixture-kit = { workspace = true }\n',
                      '[target.\'cfg(unix)\'.build-dependencies]\nordinary = { workspace = true }\n'):
            for member in (False, True):
                with self.subTest(extra=extra, member=member):
                    package = '[package]\nname = "demo"\nversion = "0.1.0"\n'
                    write(app / 'Cargo.toml', package + ('[workspace]\nmembers = ["member"]\n' if member else extra))
                    if member:
                        write(app / 'member/Cargo.toml', package.replace('"demo"', '"member"') + extra)
                    # Account/toolchain discovery also uses subprocess.run;
                    # give this refusal test its environment without mocking
                    # that discovery as though it were the Cargo invocation.
                    with patch.object(cargo_lockfile.dependency_updates, '_cargo_environment',
                                      return_value={'RUSTUP_TOOLCHAIN': 'fixture'}), \
                            patch.object(cargo_lockfile.subprocess, 'run') as cargo:
                        with self.assertRaisesRegex(cargo_lockfile.LockfileError, 'declares every dependency directly'):
                            cargo_lockfile.cargo_update(
                                self.root, self.root, self.root / 'scratch', app / 'Cargo.toml',
                                label='demo', root_workspace=False, crates_io=(), shown_as='checkout/')
                        cargo.assert_not_called()

    def test_a_new_lockfile_takes_the_release_seeddesk_pins_not_the_newest(self) -> None:
        records = FixtureRecords()
        fine, text = self.run_lock(check=False, records=records)
        self.assertTrue(fine, text)
        lock = self.lockfile.read_text()
        self.assertIn('name = "settled"\nversion = "1.4.0"', lock)
        self.assertNotIn("1.9.0", lock)
        self.assertIn(f'checksum = "{checksum("settled", "1.4.0")}"', lock)
        self.assertIn("adds settled 1.4.0, which Cargo.lock pins", text)
        self.assertEqual(sorted(set(records.asked)), ["settled"])
        fine, text = self.run_lock(check=True)
        self.assertTrue(fine, text)
        self.assertIn("apps/demo/Cargo.lock matches its manifests.", text)

    def test_a_withdrawn_release_a_lockfile_holds_stays_and_still_matches(self) -> None:
        # A release under a withdrawal exception passes the precheck, and the
        # same Test Job then compares its lockfile.
        before = self.written()
        records = FixtureRecords()
        records.index["settled"] = records.index["settled"].replace(b'"yanked":false', b'"yanked":true')
        for check in (True, False):
            fine, text = self.run_lock(check=check, records=records)
            self.assertTrue(fine, text)
            self.assertEqual(self.lockfile.read_bytes(), before)

    def test_discovery_can_bootstrap_a_repository_apps_first_lockfile(self) -> None:
        repository = self.root.parent / "repository"
        repository.mkdir()
        app = repository / "demo"
        (self.root / "apps/demo").rename(app)
        write(repository / "seeddesk-app-repository.toml", "dependency_policy = true\n")
        write(app / "seeddesk-app.toml", 'schema = 1\nid = "demo"\n')
        _git(repository, "init", "-q", "-b", "main")
        named = cargo_lockfile.app_location.HostRepository("fixture", repository)
        with patch.object(cargo_lockfile.app_location, "host_repositories", return_value=(named,)):
            scopes = cargo_lockfile.every_scope(self.root)
            demo = next(scope for scope in scopes if scope.manifest.parent.name == "demo")
            self.assertFalse(demo.lockfile.exists())
            outcomes = cargo_lockfile.run(self.root, (demo,), check=False,
                everything=scopes, records=FixtureRecords())
        self.assertFalse(outcomes[0].refusals, outcomes[0])
        self.assertIsNone(outcomes[0].unresolved, outcomes[0])
        lock = (app / "Cargo.lock").read_text()
        self.assertIn('name = "settled"\nversion = "1.4.0"', lock)
        self.assertNotIn("1.9.0", lock)

    def test_a_path_entry_under_the_wrong_package_is_named_and_written_back(self) -> None:
        # A new SeedDesk crate's lockfile line was added under the
        # shared crate instead of the app, and only a locked build of the app
        # an hour into the gate noticed.
        correct = self.written()
        text = correct.decode()
        app_entry = 'name = "demo"\nversion = "0.1.0"\ndependencies = [\n "fixture-kit",\n "fixture-mark",\n]'
        kit_entry = 'name = "fixture-kit"\nversion = "0.1.0"\ndependencies = [\n "settled",\n]'
        self.assertIn(app_entry, text)
        self.assertIn(kit_entry, text)
        misplaced = text.replace(app_entry, app_entry.replace(' "fixture-mark",\n', "")).replace(
            kit_entry, kit_entry.replace(' "settled",\n', ' "fixture-mark",\n "settled",\n'))
        atomic_file.write_text(self.lockfile, misplaced)

        fine, report = self.run_lock(check=True)
        self.assertFalse(fine)
        self.assertIn("apps/demo/Cargo.lock does not match its manifests.", report)
        self.assertIn("fixture-kit 0.1.0 no longer depends on fixture-mark", report)
        self.assertIn("demo 0.1.0 now depends on fixture-mark", report)
        self.assertIn("Write it with: ./scripts/cargo.sh --manifest-path apps/demo/Cargo.toml lock", report)
        self.assertEqual(self.lockfile.read_text(), misplaced, "a check writes nothing")

        fine, report = self.run_lock(check=False)
        self.assertTrue(fine, report)
        self.assertEqual(self.lockfile.read_bytes(), correct)

    def test_a_shared_crate_s_new_dependency_comes_at_the_release_another_lockfile_pins(self) -> None:
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\nhelper = "1"')

        fine, report = self.run_lock(check=True)
        self.assertFalse(fine)
        self.assertIn("apps/demo/Cargo.lock does not hold what its manifests need", report)
        self.assertIn("apps/demo/Cargo.lock holds no release of helper.", report)
        self.assertNotIn("--adopt-exact", report, "another lockfile already pins helper")
        self.assertEqual(self.lockfile.read_bytes(), before, "a check offers only the lockfile's own releases")

        fine, report = self.run_lock(check=False)
        self.assertTrue(fine, report)
        self.assertIn("adds helper 1.2.0, which Cargo.lock pins", report)
        self.assertIn("fixture-kit 0.1.0 now depends on helper", report)
        lock = self.lockfile.read_text()
        self.assertIn('name = "helper"\nversion = "1.2.0"', lock)
        self.assertNotIn("1.3.0", lock)
        self.assertTrue(self.run_lock(check=True)[0])

    def test_what_nothing_needs_any_more_is_removed(self) -> None:
        self.written()
        self.kit_manifest(dependencies="")
        fine, report = self.run_lock(check=False)
        self.assertTrue(fine, report)
        self.assertIn("removes settled 1.4.0, which nothing needs any more", report)
        self.assertNotIn('name = "settled"', self.lockfile.read_text())

    def test_an_upstream_lockfile_beside_a_vendored_crate_pins_nothing(self) -> None:
        before = self.written()
        vendor = self.root / "third-party" / "vendor" / "Cargo.lock"
        write(vendor, "version = 4\n" + locked("unheard", "1.0.0"))
        vendor_before = vendor.read_bytes()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "=1.0.0"')
        for check in (True, False):
            fine, report = self.run_lock(check=check)
            self.assertFalse(fine, report)
            self.assertNotIn("which third-party/vendor/Cargo.lock pins", report)
            self.assertEqual(self.lockfile.read_bytes(), before)
        self.assertEqual(vendor.read_bytes(), vendor_before)

    def test_a_release_the_lockfile_holds_never_moves(self) -> None:
        # The app holds settled 1.0.0, as a lockfile SeedDesk accepted can.
        written = self.written().decode()
        atomic_file.write_text(self.lockfile, written.replace(
            f'version = "1.4.0"\nsource = "{CRATES_IO_SOURCE}"\nchecksum = "{checksum("settled", "1.4.0")}"',
            f'version = "1.0.0"\nsource = "{CRATES_IO_SOURCE}"\nchecksum = "{checksum("settled", "1.0.0")}"'))
        before = self.lockfile.read_bytes()
        self.assertTrue(self.run_lock(check=True)[0])
        self.kit_manifest(dependencies='settled = "1.4"')
        fine, report = self.run_lock(check=False)
        self.assertFalse(fine)
        self.assertIn("Left apps/demo/Cargo.lock as it was", report)
        self.assertIn("settled would move from 1.0.0 to 1.4.0", report)
        self.assertIn("Moving a release is a dependency upgrade, which this never makes", report)
        self.assertEqual(self.lockfile.read_bytes(), before)

    def test_a_crate_no_seeddesk_lockfile_pins_is_named_and_never_chosen(self) -> None:
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        records = FixtureRecords()
        fine, report = self.run_lock(check=False, records=records)
        self.assertFalse(fine)
        self.assertIn("Cargo could not resolve its manifests", report)
        self.assertIn("No SeedDesk lockfile pins unheard", report)
        self.assertNotIn("unheard", records.asked, "crates.io is never asked about a crate nobody pins")
        self.assertNotIn("/seeddesk-cargo-lockfile-", report, "Cargo's paths name the checkout")
        self.assertEqual(self.lockfile.read_bytes(), before)

    def test_make_lockfiles_prints_runnable_adoption_commands_for_root_and_app(self) -> None:
        self.written()
        _commit_fixture(self.root)
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        root_manifest = self.root / "Cargo.toml"
        write(root_manifest, root_manifest.read_text() + 'new-helper = "1"\n')
        write(self.root / "apps/demo/seeddesk-app.toml", 'schema = 1\nid = "demo"\n')
        shutil.copy2(ROOT / "scripts/account.mk", self.root / "Makefile")
        copy_gate_scripts(self.root, "cargo.sh", stand_ins=("cargo_lockfile.py",))
        (self.root / "config/programs.json").unlink()
        # The wrapper starts an isolated interpreter. Supply only the public
        # records there and pass its arguments straight to the real writer.
        write(self.root / "scripts/cargo_lockfile.py", f"""
            import sys
            from unittest.mock import patch
            sys.path.insert(0, {str(Path(__file__).parent.resolve())!r})
            from test_cargo_lockfile import AdoptionRecords, cargo_lockfile
            with patch.object(cargo_lockfile.PublicRecords, "globally_cached", return_value=AdoptionRecords()):
                raise SystemExit(cargo_lockfile.main())
        """)

        def invoke(command: list[str]) -> subprocess.CompletedProcess:
            return fixture_run(command, cwd=self.root, text=True, capture_output=True,
                               env=dict(os.environ, SEEDDESK_APP_REPOSITORIES=""))

        refused = invoke(["make", "lockfiles"])
        self.assertNotEqual(refused.returncode, 0)
        commands = [line.strip() for line in refused.stdout.splitlines() if "--adopt-exact" in line]
        self.assertEqual(commands, [
            "./scripts/cargo.sh lock --adopt-exact=new-helper@VERSION",
            "./scripts/cargo.sh --manifest-path apps/demo/Cargo.toml lock --adopt-exact=unheard@VERSION",
        ], refused.stdout + refused.stderr)
        for command, scope in zip(commands, self.everything, strict=True):
            result = invoke(shlex.split(command.replace("VERSION", "1.0.0")))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(f"Wrote {scope.label}", result.stdout)
        checked = invoke(["make", "lockfiles", "CHECK=1"])
        self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)

    def test_a_checksum_crates_io_does_not_give_the_pinned_release_stops_everything(self) -> None:
        records = FixtureRecords({"settled": index_record("settled", "1.4.0", cksum="0" * 64)})
        with self.assertRaisesRegex(cargo_lockfile.LockfileError,
                                    "crates.io's index gives settled 1.4.0 another checksum than Cargo.lock pins"):
            self.run_demo(records=records)
        self.assertFalse(self.lockfile.exists())

    def test_explicit_adoption_keeps_existing_releases_and_checks_new_selection(self) -> None:
        self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        with patch.object(cargo_lockfile, "precheck_adoption") as precheck:
            outcomes = self.run_demo(adopt_exact={"unheard": "1.0.0"})
        self.assertFalse(outcomes[0].refusals)
        self.assertIsNone(outcomes[0].unresolved)
        selected = precheck.call_args.args[0]
        self.assertEqual([(item.name, item.version) for item in selected], [("unheard", "1.0.0")])
        written = self.lockfile.read_text()
        self.assertIn('name = "settled"\nversion = "1.4.0"', written)
        self.assertNotIn('version = "1.9.0"', written)
        self.assertIn('name = "unheard"\nversion = "1.0.0"', written)

    def test_adoption_precheck_failure_preserves_lockfile_bytes(self) -> None:
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        with patch.object(cargo_lockfile, "precheck_adoption",
                          side_effect=cargo_lockfile.LockfileError("new dependency precheck refused")):
            with self.assertRaisesRegex(cargo_lockfile.LockfileError, "precheck refused"):
                self.run_demo(adopt_exact={"unheard": "1.0.0"})
        self.assertEqual(self.lockfile.read_bytes(), before)

    def test_adoption_does_not_offer_young_requested_releases(self) -> None:
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "=1.0.0"')
        young = index_record("unheard", "1.0.0").replace(b"2026-01-01", b"2099-01-01")
        with patch.object(cargo_lockfile, "precheck_adoption") as precheck:
            outcomes = self.run_demo(records=FixtureRecords({"unheard": young}), adopt_exact={"unheard": "1.0.0"})
        self.assertIsNotNone(outcomes[0].unresolved)
        self.assertEqual(self.lockfile.read_bytes(), before)
        precheck.assert_not_called()

    def test_adoption_cannot_change_an_already_pinned_crate_name(self) -> None:
        before = self.written()
        with self.assertRaisesRegex(cargo_lockfile.LockfileError, "only crate names no SeedDesk lockfile pins"):
            self.run_demo(adopt_exact={"settled": "1.9.0"})
        self.assertEqual(self.lockfile.read_bytes(), before)

    def test_real_adoption_checks_every_new_transitive_before_publication(self) -> None:
        self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        records = AdoptionRecords()
        outcomes = self.run_demo(records=records, adopt_exact={"unheard": "1.0.0"})
        self.assertIsNone(outcomes[0].unresolved)
        self.assertFalse(outcomes[0].refusals)
        self.assertEqual(set(records.checked), {"unheard", "new-helper"})
        written = self.lockfile.read_text()
        self.assertIn('name = "new-helper"\nversion = "1.0.0"', written)
        self.assertIn('name = "settled"\nversion = "1.4.0"', written)

    def test_real_adoption_refusals_and_unavailable_providers_preserve_original_lock(self) -> None:
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\nunheard = "1"')
        for failure in ("registry-refusal", "registry-unavailable", "osv-refusal", "osv-unavailable",
                        "standing-refusal", "standing-unavailable"):
            with self.subTest(failure=failure):
                records = AdoptionRecords(failure)
                with self.assertRaises(cargo_lockfile.LockfileError):
                    self.run_demo(records=records, adopt_exact={"unheard": "1.0.0"})
                self.assertEqual(self.lockfile.read_bytes(), before)

    def test_two_lockfiles_pinning_one_release_differently_is_refused(self) -> None:
        entry = cargo_lockfile.Entry("settled", "1.4.0", CRATES_IO_SOURCE, checksum("settled", "1.4.0"), ())
        pins: cargo_lockfile.Pins = {}
        cargo_lockfile.add_pins(pins, (entry,), "Cargo.lock")
        other = cargo_lockfile.Entry("settled", "1.4.0", CRATES_IO_SOURCE, "f" * 64, ())
        with self.assertRaisesRegex(cargo_lockfile.LockfileError,
                                    "Cargo.lock and apps/demo/Cargo.lock pin settled 1.4.0 with different checksums"):
            cargo_lockfile.add_pins(pins, (other,), "apps/demo/Cargo.lock")

    def test_another_source_and_a_changed_checksum_are_refused(self) -> None:
        pins: cargo_lockfile.Pins = {}
        held = cargo_lockfile.Entry("settled", "1.4.0", CRATES_IO_SOURCE, checksum("settled", "1.4.0"), ())
        changed = cargo_lockfile.Entry("settled", "1.4.0", CRATES_IO_SOURCE, "f" * 64, ())
        foreign = cargo_lockfile.Entry("outside", "0.1.0", "git+https://example.invalid/outside", None, ())
        _, refusals = cargo_lockfile.judge((held,), (changed, foreign), pins)
        self.assertEqual(refusals, [
            "outside 0.1.0 would come from git+https://example.invalid/outside; SeedDesk takes registry "
            "packages from crates.io only",
            "settled 1.4.0 would change its checksum",
        ])

    def test_a_shared_crate_without_a_lockfile_is_locked_through_its_apps(self) -> None:
        with self.assertRaisesRegex(cargo_lockfile.LockfileError,
                                    "crates/apps/fixture-kit has no lockfile of its own"):
            cargo_lockfile.scope_for(self.root, self.root / "crates/apps/fixture-kit/Cargo.toml")

    def test_shared_dev_dependencies_have_a_generated_checked_standalone_test_lock(self) -> None:
        # An app graph does not own the dependency package's dev graph.
        before = self.written()
        self.kit_manifest(dependencies='settled = "1"\n\n[dev-dependencies]\nhelper = "1"')
        manifest = self.root / "crates/apps/fixture-kit/Cargo.toml"
        scope = cargo_lockfile.scope_for(self.root, manifest)
        lockfile = manifest.with_name("Cargo.lock")
        outcomes = cargo_lockfile.run(self.root, (scope,), check=True, records=FixtureRecords())
        self.assertEqual(outcomes[0].unresolved, "It has no lockfile yet.")
        self.assertFalse(lockfile.exists())
        outcomes = cargo_lockfile.run(self.root, (scope,), check=False, everything=self.everything,
                                      records=FixtureRecords())
        self.assertIsNone(outcomes[0].unresolved)
        self.assertEqual(outcomes[0].refusals, ())
        entries = {entry.name: entry for entry in cargo_lockfile.read_entries(lockfile, lockfile.read_bytes())}
        self.assertEqual(entries["helper"].version, "1.2.0")
        self.assertEqual(entries["fixture-kit"].dependencies, ("helper", "settled"))
        self.assertEqual(self.lockfile.read_bytes(), before, "the app still owns only its production graph")
        self.assertFalse(cargo_lockfile.run(self.root, (scope,), check=True, records=FixtureRecords())[0].changed)
        self.kit_manifest(dependencies='settled = "1"\n\n[dev-dependencies]\nhelper = "1"\nunheard = "1"')
        held = lockfile.read_bytes()
        outcome = cargo_lockfile.run(self.root, (scope,), check=True, records=FixtureRecords())[0]
        self.assertIsNotNone(outcome.unresolved, "missing dev graph is detected")
        self.assertEqual(lockfile.read_bytes(), held)
        outcome = cargo_lockfile.run(self.root, (scope,), check=False, everything=self.everything,
                                     records=FixtureRecords())[0]
        self.assertIn("No SeedDesk lockfile pins", outcome.unresolved or "")
        self.assertEqual(lockfile.read_bytes(), held)

    def test_locked_targeted_shared_tests_use_the_real_dev_dependency_context(self) -> None:
        self.kit_manifest(dependencies="")
        self.written()
        self.kit_manifest(dependencies='\n[dev-dependencies]\nfixture-peer = { path = "../../../peer" }')
        write(self.root / "peer/Cargo.toml", '[package]\nname="fixture-peer"\nversion="0.1.0"\n[workspace]\n')
        write(self.root / "peer/src/lib.rs", "pub fn value() -> u32 { 42 }\n")
        manifest = self.root / "crates/apps/fixture-kit/Cargo.toml"
        write(manifest.parent / "src/lib.rs", '#[test]\nfn peer() { assert_eq!(fixture_peer::value(), 42); }\n')
        scope = cargo_lockfile.scope_for(self.root, manifest)
        outcome = cargo_lockfile.run(self.root, (scope,), check=False, everything=self.everything,
                                     records=FixtureRecords())[0]
        self.assertIsNone(outcome.unresolved)
        lock = manifest.with_name("Cargo.lock").read_bytes()
        with tempfile.TemporaryDirectory() as directory:
            scratch = Path(directory)
            def targeted(selected: Path, name: str):
                environment = cargo_lockfile.dependency_updates._cargo_environment(scratch / name, self.root)
                cargo_lockfile.app_api.prepare_cargo_home(self.root, selected, scratch / name)
                return subprocess.run(
                    [*rust_toolchain.rustup_command(), "run", environment["RUSTUP_TOOLCHAIN"], "cargo", "test",
                     "--manifest-path", os.fspath(selected), "--locked", "--offline", "--no-run", "-p", "fixture-kit",
                     "--target-dir", os.fspath(scratch / "target")], cwd="/", env=environment,
                    capture_output=True, text=True, check=False)
            app_result = targeted(self.demo.manifest, "app-home")
            self.assertNotEqual(app_result.returncode, 0)
            self.assertIn("requires dev-dependencies and is not a member of the workspace", app_result.stderr)
            own_result = targeted(manifest, "own-home")
            self.assertEqual(own_result.returncode, 0, own_result.stderr)
        self.assertEqual(manifest.with_name("Cargo.lock").read_bytes(), lock)
        # The normal wrapper uses that same context, both for a direct
        # own-manifest command and an app's isolated shared-package selection.
        copy_gate_scripts(self.root, "cargo.sh", stand_ins=("app_catalog.py",))
        write(self.root / "scripts/app_catalog.py", "raise SystemExit(0)\n")
        _commit_fixture(self.root)
        # Inside an admission of the test's own (`fixture_run`): the wrapper asks no pool.
        environment = dict(os.environ, SEEDDESK_RESOURCE_CLASS="background",
                           SEEDDESK_GATE_PROGRESS_DIRECTORY="", SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="")
        for selected in (manifest, self.demo.manifest):
            result = fixture_run(
                [os.fspath(self.root / "scripts/cargo.sh"), "--manifest-path", os.fspath(selected),
                 "--target-dir", os.fspath(self.root / "target/fixture-tests"),
                 "test", "--locked", "--offline", "--no-run", "-p", "fixture-kit"],
                cwd=self.root, env=environment, capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(manifest.with_name("Cargo.lock").read_bytes(), lock)

    def test_an_asset_repository_keeping_its_own_dependencies_is_left_to_it(self) -> None:
        # As the precheck in the same advisory job: its dependencies are its own.
        manifest = os.fspath(self.root / "apps/demo/Cargo.toml")
        printed = io.StringIO()
        with patch.object(cargo_lockfile, "repository_keeping_its_own_dependencies",
                          return_value="our-apps"), redirect_stdout(printed):
            self.assertEqual(cargo_lockfile.main(
                ["--root", os.fspath(self.root), "--manifest", manifest, "--check"]), 0)
            self.assertEqual(cargo_lockfile.main(["--root", os.fspath(self.root), "--manifest", manifest]), 1)
        self.assertIn("Asset repository our-apps keeps its own dependencies", printed.getvalue())
        self.assertFalse(self.lockfile.exists())

    def test_the_mirror_copies_manifests_and_leaves_every_source_empty(self) -> None:
        # Resolving reads no source, so a mirror of the whole checkout costs
        # only its manifests and lockfiles, and the checkout is never touched.
        write(self.root / "apps/demo/src/main.rs", 'fn main() { "never compiled" }\n')
        before = {path: path.read_bytes() for path in self.root.rglob("*") if path.is_file()
                  and ".git" not in path.parts}
        with tempfile.TemporaryDirectory() as temporary:
            mirror = Path(temporary) / "mirror"
            cargo_lockfile.mirror_checkout(self.root, mirror)
            self.assertEqual((mirror / "apps/demo/Cargo.toml").read_bytes(),
                             (self.root / "apps/demo/Cargo.toml").read_bytes())
            self.assertEqual((mirror / "Cargo.lock").read_bytes(), (self.root / "Cargo.lock").read_bytes())
            self.assertEqual((mirror / "TestJobDefinitions.json").read_bytes(),
                             (self.root / "TestJobDefinitions.json").read_bytes())
            self.assertEqual((mirror / "apps/demo/src/main.rs").read_bytes(), b"")
        after = {path: path.read_bytes() for path in self.root.rglob("*") if path.is_file()
                 and ".git" not in path.parts}
        self.assertEqual(after, before)


class WrapperTests(unittest.TestCase):
    """`scripts/cargo.sh lock` hands the helper nothing but its own options."""

    def test_lock_refuses_an_unrelated_option(self) -> None:
        result = fixture_run(
            [os.fspath(ROOT / "scripts/cargo.sh"), "lock", "--manifest", "/etc/Cargo.toml"],
            cwd=ROOT, capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("The lock command takes --check, --all and --adopt-exact=CRATE@VERSION: --manifest", result.stderr)
        self.assertIn("scripts/cargo.sh lock --all [--check]", result.stderr)
