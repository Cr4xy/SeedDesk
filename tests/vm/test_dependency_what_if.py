"""
Drives the real Cargo resolver offline against a sparse-index cache fixture over a workspace, shared
app crate, and asset repositories.
Guarantees unmodified trees re-resolve identically, missing releases are named rather than fetched,
and checkouts/clones are never written.
"""

from __future__ import annotations

from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import textwrap
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_location  # noqa: E402
import atomic_file  # noqa: E402
import cargo_lockfile  # noqa: E402
import dependency_record_cache  # noqa: E402
import dependency_security  # noqa: E402
import dependency_updates  # noqa: E402
import dependency_what_if  # noqa: E402
from dependency_security import CRATES_IO_INDEX, PublicRecordCache, sparse_index_path  # noqa: E402

INTERFACE = '{ version = "*", registry = "seeddesk-app-api" }'
GIT = ("/usr/bin/git", "-c", "user.name=Fixture", "-c", "user.email=fixture@invalid")


def checksum(name: str, version: str) -> str:
    return hashlib.sha256(f"{name}-{version}".encode()).hexdigest()


def release(name: str, version: str, *, optional: tuple[str, ...] = (), features: dict | None = None) -> dict:
    return {
        "name": name,
        "vers": version,
        "deps": [{"name": dependency, "req": "^1", "features": [], "optional": True, "default_features": True,
                  "target": None, "kind": "normal"} for dependency in optional],
        "cksum": checksum(name, version),
        "features": features or {},
        "yanked": False,
    }


def cache_record(releases: list[dict], *, version: int = 3) -> bytes:
    """One record as Cargo's sparse-index cache holds it: a version byte, the
    index schema, the index's revision, then each version and its line."""

    body = b'etag: "fixture"\0' + b"".join(
        entry["vers"].encode() + b"\0" + json.dumps(entry, separators=(",", ":")).encode() + b"\0"
        for entry in releases)
    return bytes([version]) + (2).to_bytes(4, "little") + body


#: crates.io as the fixture has it: more releases than any lockfile holds.
CRATES = {
    "settled": [release("settled", version) for version in ("1.0.0", "1.4.0", "1.9.0")],
    "helper": [release("helper", version) for version in ("1.2.0", "1.3.0", "2.0.0")],
    "paint": [release("paint", version) for version in ("1.0.0", "1.1.0")],
    "term": [release("term", "1.0.0", optional=("paint",), features={"color": ["paint"]})],
}


def write_cache(
    home: Path,
    crates: dict[str, list[dict]],
    *,
    directory: str = "index.crates.io-fixture",
    version: int = 3,
) -> None:
    for name, releases in crates.items():
        path = home / "registry/index" / directory / ".cache" / sparse_index_path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, cache_record(releases, version=version))


def sparse_index_body(releases: list[dict]) -> bytes:
    """Crates.io sparse-index JSON-lines payload for one crate."""

    return b"".join(json.dumps(entry, separators=(",", ":")).encode() + b"\n" for entry in releases)


def write_record_cache(
    directory: Path,
    crates: dict[str, list[dict]],
    *,
    clock=None,
    lifetime=None,
    extra_records: dict[str, bytes] | None = None,
) -> dependency_record_cache.GlobalRecordCache:
    """Populate a `GlobalRecordCache` store using the production sparse-index key layout."""

    store = dependency_record_cache.GlobalRecordCache(directory, clock=clock, lifetime=lifetime)
    for name, releases in crates.items():
        identity = PublicRecordCache.key("GET", f"{CRATES_IO_INDEX}/{sparse_index_path(name)}", None)
        store.store(store.key(identity), sparse_index_body(releases))
    for identity, payload in (extra_records or {}).items():
        store.store(store.key(identity), payload)
    return store


def package_manifest(name: str, dependencies: str = "") -> str:
    return (
        f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n\n'
        f"[workspace]\n\n[dependencies]\n{dependencies}"
    )


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, textwrap.dedent(text), encoding="utf-8")


def git(checkout: Path, *arguments: str) -> bytes:
    return subprocess.run([*GIT, "-C", os.fspath(checkout), *arguments], check=True,
                          capture_output=True).stdout


def commit_all(checkout: Path, message: str) -> None:
    git(checkout, "add", "-A")
    git(checkout, "commit", "-qm", message)


def snapshot(*directories: Path) -> dict[str, tuple[int, bytes]]:

    found: dict[str, tuple[int, bytes]] = {}
    for directory in directories:
        for path in sorted(directory.rglob("*")):
            information = path.lstat()
            content = (os.readlink(path).encode() if path.is_symlink()
                       else path.read_bytes() if stat.S_ISREG(information.st_mode) else b"")
            found[os.fspath(path)] = (information.st_mode, content)
    return found


class WhatIfTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="dependency-what-if-")))
        self.home = self.temporary / "cargo-home"
        self.record_cache = self.temporary / "record-cache"
        write_cache(self.home, CRATES)
        self.root = root = self.temporary / "checkout"
        root.mkdir()
        shutil.copy2(ROOT / "rust-toolchain.toml", root / "rust-toolchain.toml")
        write(root / "TestJobDefinitions.json", json.dumps({"app_api_crates": ["fixture-kit"]}))
        write(root / "Cargo.toml", package_manifest(
            "fixture-root", 'term = { version = "1", features = ["color"] }\nsettled = "1"\nhelper = "1"\n'))
        write(root / "src/lib.rs", "")
        write(root / "crates/apps/fixture-kit/Cargo.toml", package_manifest("fixture-kit", 'settled = "1"\n'))
        write(root / "crates/apps/fixture-kit/src/lib.rs", "")
        self.repository = repository = self.temporary / "our-apps"
        write(repository / "notes/seeddesk-app.toml", "")
        write(repository / "notes/Cargo.toml", package_manifest("notes", f"fixture-kit = {INTERFACE}\n"))
        write(repository / "notes/src/main.rs", "fn main() {}\n")
        # One that keeps its own dependencies, which is SeedDesk's to leave alone.
        self.own = own = self.temporary / "own-apps"
        write(own / app_location.REPOSITORY_SETTINGS, "dependency_policy = false\n")
        write(own / "diary/seeddesk-app.toml", "")
        host = self.temporary / "host-input.json"
        atomic_file.write_text(host, json.dumps({"schema": 1, "repositories": [
            {"name": "our-apps", "checkout": os.fspath(repository)},
            {"name": "own-apps", "checkout": os.fspath(own)}]}))
        self.enterContext(patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host)}))
        # The catalog's own parsing is tested elsewhere; here an app is what
        # its repository's top-level directories say.
        self.enterContext(patch.object(dependency_updates, "load_repository_apps", side_effect=lambda _root: [
            SimpleNamespace(identifier=identifier) for named in app_location.host_repositories()
            for identifier in app_location.repository_apps(named)]))
        for manifest in (root / "Cargo.toml", root / "crates/apps/fixture-kit/Cargo.toml",
                         repository / "notes/Cargo.toml"):
            self.lock(manifest)
        for checkout in (root, repository, own):
            git(checkout, "init", "-q", "-b", "main")
            commit_all(checkout, "Fixture")

    def lock(self, manifest: Path) -> None:
        """Write the lockfile beside `manifest` as Cargo resolves it from the
        fixture's cache: the newest release each requirement admits."""

        with tempfile.TemporaryDirectory(dir=self.temporary) as temporary:
            registry, work = Path(temporary) / "registry", Path(temporary) / "work"
            dependency_what_if.CachedIndex.of_cargo_homes([self.home]).write_registry(registry)
            work.mkdir()
            run = cargo_lockfile.cargo_update(
                self.root, self.root, work, manifest, label=manifest.name,
                root_workspace=manifest == self.root / "Cargo.toml",
                crates_io=('source.crates-io.replace-with="fixture"',
                           f"source.fixture.local-registry={json.dumps(os.fspath(registry))}"),
                offline=True, shown_as="")
        self.assertEqual(run.returncode, 0, run.detail)

    def edit(self, path: Path, old: str, new: str) -> None:
        text = path.read_text()
        self.assertIn(old, text)
        atomic_file.write_text(path, text.replace(old, new))

    def patch_of(self, checkout: Path, path: str, old: str, new: str) -> Path:

        self.edit(checkout / path, old, new)
        diff = git(checkout, "diff", "--no-color")
        git(checkout, "checkout", "--", path)
        written = self.temporary / f"change-{len(list(self.temporary.glob('change-*')))}.diff"
        atomic_file.write_bytes(written, diff)
        return written

    def measure(self, change: Path | None, **options) -> dependency_what_if.Report:
        options.setdefault("cargo_homes", [self.home])
        options.setdefault("record_caches", [self.record_cache])
        return dependency_what_if.measure(
            self.root, patch=change.read_bytes() if change is not None else None, **options)

    def by_lockfile(self, report: dependency_what_if.Report) -> dict[str, dependency_what_if.Comparison]:
        return {comparison.lockfile.label: comparison for comparison in report.comparisons}

    @staticmethod
    def named(identities) -> list[str]:
        return [f"{identity.name} {identity.version} {identity.source_label}" for identity in identities]

    def independent_scope(self, directory: Path, *, app=False, dependency="paint"):
        write(directory / "Cargo.toml", package_manifest(directory.name, f'{dependency} = "1"\n'))
        write(directory / "src/lib.rs", "")
        if app:
            write(directory / app_location.APP_MANIFEST, "")
        if dependency in CRATES:
            self.lock(directory / "Cargo.toml")

    def trees(self) -> dict[str, tuple[int, bytes]]:
        return snapshot(self.root, self.repository, self.own)

    def run_cli(self, change: Path, *extra: str) -> tuple[int, str]:
        printed = io.StringIO()
        argv = ["--root", os.fspath(self.root), "--patch", os.fspath(change)]
        if "--cargo-home" not in extra:
            argv += ["--cargo-home", os.fspath(self.home)]
        if "--record-cache" not in extra:
            argv += ["--record-cache", os.fspath(self.record_cache)]
        argv += list(extra)
        with redirect_stdout(printed):
            status = dependency_what_if.main(argv)
        return status, printed.getvalue()

    def added_scope_patch(self, checkout, directory, **options):
        self.independent_scope(directory, **options)
        git(checkout, "add", "-N", "--", os.fspath(directory.relative_to(checkout)))
        patch_bytes = git(checkout, "diff", "--no-color")
        git(checkout, "reset", "-q")
        shutil.rmtree(directory)
        change = self.temporary / "new-scope.diff"
        atomic_file.write_bytes(change, patch_bytes)
        return change

    def test_patch_adds_independent_shared_scope_and_repository_scope(self):
        for checkout, directory, options in (
            (self.root, self.root / "crates/apps/extra", {}),
            (self.repository, self.repository / "extra", {"app": True}),
        ):
            with self.subTest(checkout=checkout):
                change = self.added_scope_patch(checkout, directory, **options)
                before = self.trees()
                report = self.measure(change, repository="our-apps" if checkout == self.repository else None)
                label = ("app-repositories/our-apps/extra/Cargo.lock" if checkout == self.repository
                         else "crates/apps/extra/Cargo.lock")
                comparison = self.by_lockfile(report)[label]
                self.assertTrue(report.complete)
                self.assertFalse(comparison.before)
                self.assertIn("paint 1.1.0 crates.io", self.named(comparison.difference.added))
                self.assertEqual(dependency_what_if.summarize(report).third_party_after, 4)
                self.assertEqual(self.trees(), before)
                self.assertFalse((self.root / app_location.REPOSITORIES_DIRECTORY).exists())

    def test_worktree_additions_and_removed_shared_scope_use_union(self):
        self.independent_scope(self.root / "crates/apps/extra")
        self.independent_scope(self.repository / "extra", app=True)
        shutil.rmtree(self.root / "crates/apps/fixture-kit")
        # The consumer is removed too, so its missing interface cannot mask the inventory result.
        shutil.rmtree(self.repository / "notes")
        before = self.trees()
        report = self.measure(None)
        found = self.by_lockfile(report)
        self.assertTrue(report.complete)
        self.assertFalse(found["crates/apps/extra/Cargo.lock"].before)
        self.assertFalse(found["app-repositories/our-apps/extra/Cargo.lock"].before)
        self.assertFalse(found["crates/apps/fixture-kit/Cargo.lock"].after)
        self.assertFalse(found["app-repositories/our-apps/notes/Cargo.lock"].after)
        self.assertEqual(self.trees(), before)

    def test_proposed_override_removes_built_in_scope_even_when_files_remain(self):
        built_in = self.root / "apps/extra"
        self.independent_scope(built_in, app=True, dependency="helper")
        commit_all(self.root, "Built-in scope")
        change = self.added_scope_patch(self.repository, self.repository / "extra", app=True)
        report = self.measure(change, repository="our-apps")
        found = self.by_lockfile(report)
        self.assertTrue(report.complete)
        self.assertFalse(found["apps/extra/Cargo.lock"].after)
        self.assertTrue((built_in / "Cargo.toml").exists())
        self.assertFalse(found["app-repositories/our-apps/extra/Cargo.lock"].before)
        self.assertIn("paint 1.1.0 crates.io", self.named(found["app-repositories/our-apps/extra/Cargo.lock"].after))

    def test_missing_cached_package_in_added_scope_is_not_compared(self):
        change = self.added_scope_patch(self.repository, self.repository / "extra", app=True, dependency="absent")
        report = self.measure(change, repository="our-apps")
        self.assertFalse(report.complete)
        self.assertEqual(self.by_lockfile(report)["app-repositories/our-apps/extra/Cargo.lock"].status, "not-compared")
        self.assertEqual(self.run_cli(change, "--repository", "our-apps")[0], 1)

    def test_dependency_policy_change_is_refused_without_writing_originals(self):
        change = self.patch_of(self.own, app_location.REPOSITORY_SETTINGS,
                               "dependency_policy = false", "dependency_policy = true")
        before = self.trees()
        with self.assertRaisesRegex(dependency_what_if.WhatIfError, "dependency_policy changes are not supported"):
            self.measure(change, repository="own-apps")
        self.assertEqual(self.trees(), before)

    def test_turning_a_feature_off_drops_the_package_it_brought(self) -> None:
        change = self.patch_of(self.root, "Cargo.toml", 'term = { version = "1", features = ["color"] }',
                               'term = "1"')
        report = self.measure(change)
        self.assertTrue(report.complete)
        self.assertEqual(report.touched, ("Cargo.toml",))
        lockfiles = self.by_lockfile(report)
        self.assertEqual(sorted(lockfiles), ["Cargo.lock", "app-repositories/our-apps/notes/Cargo.lock",
                                             "crates/apps/fixture-kit/Cargo.lock"])
        root = lockfiles["Cargo.lock"]
        self.assertEqual(root.status, "changed")
        self.assertEqual(self.named(root.difference.removed), ["paint 1.1.0 crates.io"])
        self.assertEqual((root.difference.added, root.difference.moved), ((), ()))
        self.assertEqual(lockfiles["crates/apps/fixture-kit/Cargo.lock"].status, "unchanged")
        summary = dependency_what_if.summarize(report)
        self.assertEqual([(self.named([spread.identity]), spread.lockfiles, spread.elsewhere)
                          for spread in summary.removed], [(["paint 1.1.0 crates.io"], ("Cargo.lock",), 0)])
        self.assertEqual((summary.third_party_before, summary.third_party_after), (4, 3))
        text = dependency_what_if.text_report(report)
        self.assertIn("Cargo.lock\n  - paint 1.1.0 (crates.io)\n", text)
        self.assertIn("  - paint 1.1.0 (crates.io): leaves 1 lockfile; no lockfile holds it any more\n", text)
        self.assertIn("Left out: own-apps keeps its own dependencies", text)

    def test_a_shared_crate_s_change_reaches_a_repository_app_s_lockfile(self) -> None:
        change = self.patch_of(self.root, "crates/apps/fixture-kit/Cargo.toml", 'settled = "1"\n', "")
        report = self.measure(change)
        self.assertTrue(report.complete)
        lockfiles = self.by_lockfile(report)
        for label in ("crates/apps/fixture-kit/Cargo.lock", "app-repositories/our-apps/notes/Cargo.lock"):
            self.assertEqual(self.named(lockfiles[label].difference.removed), ["settled 1.9.0 crates.io"], label)
        self.assertEqual(lockfiles["Cargo.lock"].status, "unchanged")
        [spread] = dependency_what_if.summarize(report).removed
        self.assertEqual(spread.lockfiles, ("app-repositories/our-apps/notes/Cargo.lock",
                                            "crates/apps/fixture-kit/Cargo.lock"))
        self.assertEqual(spread.elsewhere, 1, "the root workspace still holds it")
        self.assertIn("  - settled 1.9.0 (crates.io): leaves 2 lockfiles; 1 still hold it\n",
                      dependency_what_if.text_report(report))
        # The repository's lockfile is read, never written.
        self.assertIn(b'name = "settled"', (self.repository / "notes/Cargo.lock").read_bytes())

    def test_a_shared_test_dev_graph_changes_its_own_lock_and_leaves_app_graphs_alone(self) -> None:
        path = "crates/apps/fixture-kit/Cargo.toml"
        manifest = self.root / path
        write(manifest, manifest.read_text() + '\n[dev-dependencies]\nhelper = "1"\n')
        self.lock(manifest)
        commit_all(self.root, "Shared test scope")
        change = self.patch_of(self.root, path, '[dev-dependencies]\nhelper = "1"\n', '[dev-dependencies]\n')
        report = self.measure(change)
        self.assertTrue(report.complete)
        lockfiles = self.by_lockfile(report)
        self.assertEqual(self.named(lockfiles["crates/apps/fixture-kit/Cargo.lock"].difference.removed),
                         ["helper 1.3.0 crates.io"])
        self.assertEqual(lockfiles["app-repositories/our-apps/notes/Cargo.lock"].status, "unchanged")
        self.assertEqual(lockfiles["Cargo.lock"].status, "unchanged")

    def test_a_patch_relative_to_a_repository_reaches_its_lockfile(self) -> None:
        change = self.patch_of(self.repository, "notes/Cargo.toml", f"fixture-kit = {INTERFACE}\n",
                               f'fixture-kit = {INTERFACE}\nhelper = "1"\n')
        report = self.measure(change, repository="our-apps")
        self.assertEqual(report.touched, ("app-repositories/our-apps/notes/Cargo.toml",))
        notes = self.by_lockfile(report)["app-repositories/our-apps/notes/Cargo.lock"]
        self.assertEqual(self.named(notes.difference.added), ["helper 1.3.0 crates.io"])
        [spread] = dependency_what_if.summarize(report).added
        self.assertEqual(spread.elsewhere, 1, "the root workspace held it already")

    def test_a_changed_requirement_moves_the_release(self) -> None:
        change = self.patch_of(self.root, "Cargo.toml", 'helper = "1"', 'helper = "2"')
        report = self.measure(change)
        root = self.by_lockfile(report)["Cargo.lock"]
        self.assertEqual(root.difference.moved, (dependency_what_if.Move(
            "helper", dependency_what_if.CRATES_IO_SOURCE, "1.3.0", "2.0.0"),))
        self.assertEqual((root.difference.removed, root.difference.added), ((), ()))
        self.assertIn("  ~ helper 1.3.0 -> 2.0.0 (crates.io)\n", dependency_what_if.text_report(report))

    def test_uncommitted_edits_are_measured_against_head(self) -> None:
        self.edit(self.root / "Cargo.toml", 'term = { version = "1", features = ["color"] }', 'term = "1"')
        report = self.measure(None)
        self.assertTrue(report.complete)
        self.assertEqual(self.named(self.by_lockfile(report)["Cargo.lock"].difference.removed),
                         ["paint 1.1.0 crates.io"])

    def test_an_unmodified_tree_that_does_not_re_resolve_is_not_compared(self) -> None:
        # The shared crate's manifest no longer asks for settled, but the
        # lockfiles it reaches were never written again: resolving them would
        # drop settled whatever the change does, which must not be counted as
        # the change's.
        change = self.patch_of(self.root, "Cargo.toml", 'helper = "1"', 'helper = "2"')
        self.edit(self.root / "crates/apps/fixture-kit/Cargo.toml", 'settled = "1"\n', "")
        report = self.measure(change)
        self.assertFalse(report.complete)
        lockfiles = self.by_lockfile(report)
        for label in ("crates/apps/fixture-kit/Cargo.lock", "app-repositories/our-apps/notes/Cargo.lock"):
            self.assertEqual(lockfiles[label].status, "not-compared", label)
            self.assertIn("does not re-resolve to the lockfile it holds: resolving it would remove settled 1.9.0",
                          lockfiles[label].note)
            self.assertEqual(lockfiles[label].difference, dependency_what_if.Difference())
        # A lockfile the drift does not reach is still compared.
        self.assertEqual(lockfiles["Cargo.lock"].difference.moved, (dependency_what_if.Move(
            "helper", dependency_what_if.CRATES_IO_SOURCE, "1.3.0", "2.0.0"),))
        text = dependency_what_if.text_report(report)
        # In the order `make lockfiles` writes them.
        self.assertIn("Not compared:\n  app-repositories/our-apps/notes/Cargo.lock:\n", text)
        self.assertIn("\n  crates/apps/fixture-kit/Cargo.lock:\n", text)
        self.assertIn("This leaves out the 2 lockfiles not compared.", text)
        self.assertNotIn("settled 1.9.0 (crates.io): leaves", text)

    def test_a_release_the_cache_lacks_is_named_and_never_fetched(self) -> None:
        write_cache(self.home, {"settled": CRATES["settled"][:2]})
        change = self.patch_of(self.root, "Cargo.toml", 'helper = "1"', 'helper = "1"\nunheard = "1"')
        report = self.measure(change)
        self.assertFalse(report.complete)
        for comparison in report.comparisons:
            self.assertEqual(comparison.status, "not-compared")
            self.assertIn("settled 1.9.0: the cached index record lists no such release; the cache predates it",
                          comparison.note)
        write_cache(self.home, CRATES)
        report = self.measure(change)
        root = self.by_lockfile(report)["Cargo.lock"]
        self.assertEqual(root.status, "not-compared")
        self.assertIn("No local cache holds an index record of unheard, and this never fetches one.", root.note)
        self.assertNotIn("retry without", root.note)
        # Cargo's paths name the tree, never the throwaway mirror.
        self.assertIn("required by package `fixture-root v0.1.0 (.)`", root.note)
        self.assertNotIn("seeddesk-dependency-what-if-", root.note)

    def test_offline_resolution_reads_expired_dependency_records_cache_without_network_or_unlinking(self) -> None:
        empty_home = self.temporary / "empty-cargo-home"
        record_cache = self.temporary / "populated-record-cache"
        # Populate entries whose advisory TTL expired long ago, plus an unrelated OSV entry.
        write_record_cache(
            record_cache,
            CRATES,
            clock=lambda: 1_000_000.0,
            lifetime=lambda: dependency_record_cache.MIN_LIFETIME,
            extra_records={"osv:crates.io:settled:1.9.0": b'{"vulns":[]}'},
        )
        # Make the record cache read-only so any write, lock creation or unlink fails immediately.
        subprocess.run(["/usr/bin/chmod", "-R", "a-w", os.fspath(record_cache)], check=True)
        self.addCleanup(subprocess.run, ["/usr/bin/chmod", "-R", "u+w", os.fspath(record_cache)], check=True)
        before_cache = snapshot(record_cache)
        change = self.patch_of(self.root, "Cargo.toml", 'term = { version = "1", features = ["color"] }',
                               'term = "1"')
        with patch.object(dependency_security, "urlopen", side_effect=AssertionError("must never hit network")):
            report = self.measure(change, cargo_homes=[empty_home], record_caches=[record_cache])
            cli_status, cli_text = self.run_cli(
                change, "--cargo-home", os.fspath(empty_home), "--record-cache", os.fspath(record_cache))
        self.assertTrue(report.complete)
        self.assertEqual(cli_status, 0)
        self.assertEqual(report.records, len(CRATES))
        root = self.by_lockfile(report)["Cargo.lock"]
        self.assertEqual(root.status, "changed")
        self.assertEqual(self.named(root.difference.removed), ["paint 1.1.0 crates.io"])
        self.assertIn("Cargo.lock\n  - paint 1.1.0 (crates.io)\n", cli_text)
        self.assertEqual(snapshot(record_cache), before_cache)

    def test_manifest_change_with_existing_workspace_dependency_resolves_across_split_caches(self) -> None:
        # Simulate read-only ~/.cargo lacking newly adopted crates while dependency-records/v1 holds them.
        stale_home = self.temporary / "stale-cargo-home"
        write_cache(stale_home, {"settled": CRATES["settled"], "helper": CRATES["helper"]})
        record_cache = self.temporary / "split-record-cache"
        write_record_cache(
            record_cache,
            {"paint": CRATES["paint"], "term": CRATES["term"]},
            clock=lambda: 1_000_000.0,
            lifetime=lambda: dependency_record_cache.MIN_LIFETIME,
        )
        # Add an existing workspace dependency (`helper`) to the asset repository app.
        change = self.patch_of(self.repository, "notes/Cargo.toml", f"fixture-kit = {INTERFACE}\n",
                               f'fixture-kit = {INTERFACE}\nhelper = "1"\n')
        with patch.object(dependency_security, "urlopen", side_effect=AssertionError("must never hit network")):
            report = self.measure(change, repository="our-apps", cargo_homes=[stale_home],
                                  record_caches=[record_cache])
        self.assertTrue(report.complete)
        notes = self.by_lockfile(report)["app-repositories/our-apps/notes/Cargo.lock"]
        self.assertEqual(notes.status, "changed")
        self.assertEqual(self.named(notes.difference.added), ["helper 1.3.0 crates.io"])
        self.assertEqual(self.by_lockfile(report)["Cargo.lock"].status, "unchanged")

    def test_missing_cache_diagnostics_are_deduplicated_with_affected_scopes_and_hint(self) -> None:
        # Remove `helper` completely and predate `settled` across all three baseline lockfiles.
        partial_home = self.temporary / "partial-cargo-home"
        write_cache(partial_home, {
            "settled": CRATES["settled"][:2],
            "paint": CRATES["paint"],
            "term": CRATES["term"],
        })
        # Add an independent scope with baseline drift (non-cache failure) alongside cache-missing scopes.
        drifted = self.root / "crates/apps/drifted"
        self.independent_scope(drifted, dependency="paint")
        commit_all(self.root, "Drifted scope")
        change = self.patch_of(self.root, "Cargo.toml", 'term = { version = "1", features = ["color"] }',
                               'term = "1"')
        self.edit(drifted / "Cargo.toml", 'paint = "1"\n', "")
        report = self.measure(change, cargo_homes=[partial_home], record_caches=[self.record_cache])
        self.assertFalse(report.complete)
        text = dependency_what_if.text_report(report)
        self.assertIn(
            "3 lockfiles could not be resolved offline because local caches lack crates.io index records:",
            text,
        )
        # Each missing (crate, version) appears once with all affected scopes.
        self.assertEqual(text.count("settled 1.9.0:"), 1)
        self.assertIn(
            "    - settled 1.9.0: the cached index record lists no such release; the cache predates it "
            "(3 scopes: Cargo.lock, app-repositories/our-apps/notes/Cargo.lock, crates/apps/fixture-kit/Cargo.lock)\n",
            text,
        )
        self.assertEqual(text.count("helper 1.3.0:"), 1)
        self.assertIn(
            "    - helper 1.3.0: no local cache holds an index record of it (1 scope: Cargo.lock)\n",
            text,
        )
        # One concrete actionable cache diagnostic naming how to warm the cache.
        self.assertEqual(text.count("Cache diagnostic:"), 1)
        self.assertIn("~/.cache/seeddesk/dependency-records/v1", text)
        self.assertIn("make lockfiles CHECK=1", text)
        # Non-cache failures remain listed per lockfile.
        self.assertIn("  crates/apps/drifted/Cargo.lock:\n", text)
        self.assertIn("does not re-resolve to the lockfile it holds", text)

        # Missing crate introduced by a proposed change across multiple scopes is also deduplicated.
        self.edit(drifted / "Cargo.toml", "[dependencies]\n", '[dependencies]\npaint = "1"\n')
        proposed_missing = self.patch_of(self.root, "crates/apps/fixture-kit/Cargo.toml", 'settled = "1"\n',
                                         'settled = "1"\nunheard = "1"\n')
        proposed_report = self.measure(proposed_missing)
        self.assertFalse(proposed_report.complete)
        proposed_text = dependency_what_if.text_report(proposed_report)
        self.assertEqual(proposed_text.count("unheard:"), 1)
        self.assertIn(
            "    - unheard: no local cache holds an index record of it "
            "(2 scopes: app-repositories/our-apps/notes/Cargo.lock, crates/apps/fixture-kit/Cargo.lock)\n",
            proposed_text,
        )
        self.assertEqual(proposed_text.count("Cache diagnostic:"), 1)

    def test_a_git_dependency_is_refused_without_reaching_the_network(self) -> None:
        change = self.patch_of(self.root, "Cargo.toml", 'helper = "1"',
                               'helper = "1"\nfar = { git = "https://example.invalid/far" }')
        root = self.by_lockfile(self.measure(change))["Cargo.lock"]
        self.assertEqual(root.status, "not-compared")
        self.assertIn("takes a package from a Git repository, which an offline resolution cannot read", root.note)

    def test_the_checkout_and_the_repositories_are_only_read(self) -> None:
        change = self.patch_of(self.root, "crates/apps/fixture-kit/Cargo.toml", 'settled = "1"\n', "")
        for checkout in (self.root, self.repository, self.own):
            subprocess.run(["/usr/bin/chmod", "-R", "a-w", os.fspath(checkout)], check=True)
            self.addCleanup(subprocess.run, ["/usr/bin/chmod", "-R", "u+w", os.fspath(checkout)], check=True)
        before = self.trees()
        report = self.measure(change)
        self.assertTrue(report.complete)
        self.assertEqual(len(dependency_what_if.summarize(report).removed), 1)
        self.assertEqual(self.trees(), before)
        self.assertFalse((self.root / app_location.REPOSITORIES_DIRECTORY).exists())

    def test_a_patch_that_does_not_apply_is_refused(self) -> None:
        change = self.patch_of(self.root, "Cargo.toml", 'helper = "1"', 'helper = "2"')
        self.edit(self.root / "Cargo.toml", 'helper = "1"', 'helper = "1.2"')
        with self.assertRaisesRegex(dependency_what_if.WhatIfError, "the patch does not apply to the tree"):
            self.measure(change)

    def test_a_change_to_no_manifest_resolves_nothing(self) -> None:
        change = self.patch_of(self.root, "src/lib.rs", "", "pub fn added() {}\n")
        report = self.measure(change)
        self.assertEqual((report.touched, report.comparisons), ((), ()))
        self.assertIn("touches no Cargo manifest or lockfile", dependency_what_if.text_report(report))

    def test_the_command_reports_json_and_exits_by_completeness(self) -> None:
        change = self.patch_of(self.root, "Cargo.toml", 'term = { version = "1", features = ["color"] }',
                               'term = "1"')
        status, printed = self.run_cli(change, "--json")
        self.assertEqual(status, 0)
        document = json.loads(printed)
        self.assertEqual(document["schema"], dependency_what_if.REPORT_SCHEMA)
        self.assertTrue(document["complete"])
        [root] = [entry for entry in document["lockfiles"] if entry["lockfile"] == "Cargo.lock"]
        self.assertEqual(root["removed"], [{"name": "paint", "version": "1.1.0", "source": "crates.io"}])
        self.assertEqual(document["summary"]["removed"], [{
            "name": "paint", "version": "1.1.0", "source": "crates.io", "lockfiles": ["Cargo.lock"],
            "still_held_by": 0}])
        self.edit(self.root / "crates/apps/fixture-kit/Cargo.toml", 'settled = "1"\n', "")
        self.assertEqual(self.run_cli(change)[0], 1, "a lockfile not compared fails the command")


class CachedIndexTests(unittest.TestCase):
    def test_a_record_is_read_whole(self) -> None:
        # A hand-written reader took only the first release of each
        # record and reported crates as missing that the cache held.
        releases = dependency_what_if.parse_cached_record("settled", cache_record(CRATES["settled"]))
        self.assertEqual(sorted(releases), ["1.0.0", "1.4.0", "1.9.0"])
        self.assertEqual(releases["1.4.0"].checksum, checksum("settled", "1.4.0"))
        self.assertEqual(json.loads(releases["1.9.0"].line)["vers"], "1.9.0")

    def test_a_record_in_another_format_is_named_rather_than_guessed(self) -> None:
        with self.assertRaisesRegex(ValueError, "cache format 4, and this reads format 3"):
            dependency_what_if.parse_cached_record("settled", cache_record(CRATES["settled"], version=4))
        with self.assertRaisesRegex(ValueError, "not a release of it"):
            dependency_what_if.parse_cached_record("helper", cache_record(CRATES["settled"]))
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            write_cache(home, {"settled": CRATES["settled"]}, version=4)
            index = dependency_what_if.CachedIndex.of_cargo_homes([home])
            entry = cargo_lockfile.Entry("settled", "1.9.0", dependency_what_if.CRATES_IO_SOURCE,
                                         checksum("settled", "1.9.0"), ())
            [missing] = index.missing([entry])
        self.assertIn("settled 1.9.0: no local cache holds a readable index record of it", missing)
        self.assertIn("cache format 4", missing)

    def test_kept_downloads_come_before_the_shared_home(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            kept, shared = Path(temporary) / "kept", Path(temporary) / "shared"
            newer = release("settled", "2.0.0")
            write_cache(kept, {"settled": [*CRATES["settled"][:1], newer]})
            write_cache(shared, {"settled": [{**CRATES["settled"][0], "yanked": True}, *CRATES["settled"][1:]]})
            index = dependency_what_if.CachedIndex.of_cargo_homes([kept, shared])
            releases = index.releases("Settled")
            self.assertEqual(sorted(releases), ["1.0.0", "1.4.0", "1.9.0", "2.0.0"])
            self.assertFalse(json.loads(releases["1.0.0"].line)["yanked"], "the kept record wins")
            registry = Path(temporary) / "registry"
            index.write_registry(registry)
            lines = (registry / "index" / sparse_index_path("settled")).read_bytes().splitlines()
        self.assertEqual(sorted(json.loads(line)["vers"] for line in lines), ["1.0.0", "1.4.0", "1.9.0", "2.0.0"])

    def test_dependency_record_cache_precedence_and_validation(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            kept, shared, record_cache, missing_dir = (
                root / "kept", root / "shared", root / "records-v1", root / "does-not-exist"
            )
            kept_only = release("settled", "2.0.0")
            dr_only = release("settled", "2.1.0")
            write_cache(kept, {"settled": [{**CRATES["settled"][0], "yanked": False}, kept_only]})
            write_cache(shared, {
                "settled": [{**CRATES["settled"][0], "yanked": True}, *CRATES["settled"][1:]],
                "helper": [{**CRATES["helper"][0], "yanked": False}],
            })
            # Put a fresher `helper` and extra `settled` release in dependency-records/v1 (expired TTL),
            # plus an OSV record, a wrong-keyed spoofed crate record, and a malformed sparse-index record.
            store = write_record_cache(
                record_cache,
                {
                    "settled": [{**CRATES["settled"][0], "yanked": True}, dr_only],
                    "helper": [{**CRATES["helper"][0], "yanked": True}],
                },
                clock=lambda: 1_000_000.0,
                lifetime=lambda: dependency_record_cache.MIN_LIFETIME,
                extra_records={
                    "osv:crates.io:settled:1.9.0": b'{"vulns":[]}',
                    "wrong-key-spoof": sparse_index_body([release("spoofed", "1.0.0")]),
                },
            )
            # Corrupt a second line under a valid crates.io key for `broken`.
            broken_key = dependency_what_if.dependency_record_key("broken")
            store.store(broken_key, json.dumps(release("broken", "1.0.0")).encode() + b"\n{not-json\n")
            # Tamper with a stored record's body so its SHA-256 header no longer matches.
            tampered_key = dependency_what_if.dependency_record_key("tampered")
            store.store(tampered_key, sparse_index_body([release("tampered", "1.0.0")]))
            tampered_path = record_cache / "records" / tampered_key
            header, _, _body = tampered_path.read_bytes().partition(b"\n")
            atomic_file.write_bytes(tampered_path, header + b"\n" + sparse_index_body([release("tampered", "9.9.9")]),
                                    permissions=0o600)

            index = dependency_what_if.CachedIndex.of_local_caches([kept], [missing_dir, record_cache], [shared])
            self.assertFalse(missing_dir.exists(), "missing record cache directories must never be created")
            settled = index.releases("Settled")
            self.assertEqual(sorted(settled), ["1.0.0", "1.4.0", "1.9.0", "2.0.0", "2.1.0"])
            self.assertFalse(json.loads(settled["1.0.0"].line)["yanked"], "kept downloads beat dependency-records/v1")
            helper = index.releases("helper")
            self.assertTrue(json.loads(helper["1.2.0"].line)["yanked"],
                            "dependency-records/v1 beats stale shared Cargo home")
            self.assertEqual(index.releases("spoofed"), {})
            self.assertEqual(index.releases("tampered"), {})
            broken_entry = cargo_lockfile.Entry("broken", "1.0.0", dependency_what_if.CRATES_IO_SOURCE,
                                                checksum("broken", "1.0.0"), ())
            [missing] = index.missing([broken_entry])
            self.assertIn("broken 1.0.0: no local cache holds a readable index record of it", missing)
            self.assertIn("not JSON", missing)


class DifferenceTests(unittest.TestCase):
    def test_a_release_that_leaves_and_one_that_enters_are_one_move(self) -> None:
        source = dependency_what_if.CRATES_IO_SOURCE
        identity = dependency_what_if.Identity
        before = {identity("x", "0.3.1", source), identity("x", "0.4.0", source), identity("y", "1.0.0", None)}
        after = {identity("x", "0.4.2", source), identity("z", "1.0.0", source), identity("y", "1.0.0", None)}
        change = dependency_what_if.difference(before, after)
        # The same compatibility line first; what is left over simply leaves.
        self.assertEqual(change.moved, (dependency_what_if.Move("x", source, "0.4.0", "0.4.2"),))
        self.assertEqual(change.removed, (identity("x", "0.3.1", source),))
        self.assertEqual(change.added, (identity("z", "1.0.0", source),))
        across = dependency_what_if.difference({identity("x", "1.2.0", source)}, {identity("x", "2.0.0", source)})
        self.assertEqual(across.moved, (dependency_what_if.Move("x", source, "1.2.0", "2.0.0"),))
