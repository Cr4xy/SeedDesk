"""
Tools see only the asset repositories named by the trusted host via SEEDDESK_APP_REPOSITORIES.
Tests isolate repositories in temporary directories because the SeedDesk tree and these tests must
record nothing about real asset repositories.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
from repo_test_support import (
    clean_environ,
    git as run_git,
    job_def,
    temp_dir,
    write_file,
    write_files,
    write_host_repositories,
)

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import app_catalog  # noqa: E402
import app_checks  # noqa: E402
import asset_repository  # noqa: E402
import app_location  # noqa: E402
import checkpoint_unittest  # noqa: E402
import dependency_security  # noqa: E402
import dependency_security_attempt  # noqa: E402
import rust_formatting  # noqa: E402
import rust_test_runtime  # noqa: E402
import test_job_coverage  # noqa: E402
import gate_plan  # noqa: E402
import test_job_model  # noqa: E402
import test_job_runner  # noqa: E402
import third_party_archives  # noqa: E402
import third_party_licenses  # noqa: E402
import third_party_notices  # noqa: E402
from pool_host_stand_in import OfflineSDScheduler, StandInSDScheduler, fixture_run  # noqa: E402

GIT_ENVIRONMENT = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
}


def git(directory: Path, *arguments: str) -> str:
    return run_git(directory, *arguments, env={**os.environ, **GIT_ENVIRONMENT})


def commit(directory: Path, files: dict[str, object] | None = None, message: str = "change") -> str:
    if not (directory / ".git").exists():
        directory.mkdir(parents=True, exist_ok=True)
        git(directory, "init", "-q", "-b", "main")
    if files:
        write_files(directory, files)
    git(directory, "add", "-A")
    git(directory, "commit", "-q", "--allow-empty", "-m", message)
    return git(directory, "rev-parse", "HEAD")


def job(identifier: str, kind: str = "check") -> dict:
    return job_def(identifier, "true", kind=kind, description=f"Runs {identifier}.")


# SeedDesk's side of every composed tree: one job an app's files may name,
# one they may not, and the slot the app checks stand in.
ROOT_DEFINITIONS = {
    "jobs": [job("app-catalog"), job("tests-root", "tests")],
    "groups": {"all": []},
    "hub_files": [],
    "app_job_slots": {"check-app-": "app-catalog"},
    "app_facing_jobs": ["app-catalog"],
}


def app_files(app: str, prefix: str = "") -> dict[str, object]:

    return {
        f"{prefix}{app}/seeddesk-app.toml": "",
        f"{prefix}{app}/TestJobDefinitions.json": {"jobs": [job(f"check-app-{app}")]},
        f"{prefix}{app}/main.rs": "fn main() {}\n",
        f"{prefix}{app}/tjm.json": {
            "main.rs": {"jobs": [f"check-app-{app}"]},
            "seeddesk-app.toml": {"jobs": [f"check-app-{app}", "app-catalog"]},
        },
    }


@contextmanager
def host_input(directory: Path, *repositories: tuple[str, Path] | tuple[str, Path, str | None]):

    entries = [(name, checkout, rest[0] if rest else None) for name, checkout, *rest in repositories]
    path = write_host_repositories(directory / "host.json", entries)
    with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(path)}):
        yield path


@contextmanager
def scheduled(store: Path | None):

    variables = {gate_plan.STORE_ENVIRONMENT: os.fspath(store)} if store is not None else {}
    scheduler = StandInSDScheduler()
    with mock.patch.dict(os.environ, variables), scheduler.install():
        if store is None:
            os.environ.pop(gate_plan.STORE_ENVIRONMENT, None)
        try:
            yield
        finally:
            scheduler.shutdown()


def planned(fixture: "Fixture", head: str, base: str | None, store: Path | None = None) -> gate_plan.PendingPlan:

    with scheduled(store):
        return gate_plan.scheduler_plan(fixture.seeddesk, head, base)


def prove(store: Path, key: str, job: str, commit: str) -> None:
    del job, commit
    OfflineSDScheduler(store).run("proofs", "record-job", document={"key": key})


class Fixture:

    def __init__(self, test: unittest.TestCase):
        self.directory = temp_dir(test, prefix="asset-repositories-")
        self.seeddesk = self.directory / "seeddesk"
        self.base = commit(self.seeddesk, {
            "TestJobDefinitions.json": ROOT_DEFINITIONS,
            "tjm.json": {"README": {"jobs": []}, "root.py": {"jobs": ["tests-root"]}},
            "README": "",
            "root.py": "",
            **app_files("lamp", "apps/"),
            **app_files("notepad", "apps/"),
        }, "base")

    def repository(self, name: str, files: dict[str, object]) -> Path:
        checkout = self.directory / "repositories" / name
        commit(checkout, files, "repository")
        return checkout


class HostInputTests(unittest.TestCase):
    def test_without_the_variable_no_repository_is_named(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
            self.assertEqual(app_location.host_repositories(), ())

    def test_the_rust_side_and_this_one_read_one_format(self) -> None:
        fixture = ROOT / "crates/seeddesk-asset-repositories/src/host_input_fixture.json"
        self.assertEqual(app_location.parse_host_input(fixture.read_bytes()), (
            app_location.HostRepository("our-apps", Path("/home/someone/work/our-apps"),
                                        "0123456789abcdef0123456789abcdef01234567"),
            app_location.HostRepository("tools.v2", Path("/srv/clones/tools"), None),
        ))

    def test_an_input_a_tool_could_not_use_is_refused(self) -> None:
        for document, why in (
            ({"schema": 2, "repositories": []}, "schema 1"),
            ({"schema": 1, "repositories": [{"name": "seeddesk", "checkout": "/x"}]}, "no repository may have"),
            ({"schema": 1, "repositories": [{"name": "a", "checkout": "x"}]}, "absolute"),
            ({"schema": 1, "repositories": [{"name": "a", "checkout": "/x/../y"}]}, "absolute"),
            ({"schema": 1, "repositories": [{"name": "a", "checkout": "/x", "base": "main"}]}, "exact commit"),
            ({"schema": 1, "repositories": [{"name": "a", "checkout": "/x"}, {"name": "a", "checkout": "/y"}]},
             "twice"),
            ({"schema": 1, "repositories": [{"name": "a", "checkout": "/x", "url": "u"}]}, "optionally"),
        ):
            with self.subTest(document=document), self.assertRaisesRegex(app_location.HostInputError, why):
                app_location.parse_host_input(json.dumps(document).encode())

    def test_a_repository_keeps_seeddesks_policies_unless_it_opts_out(self) -> None:
        self.assertEqual(app_location.parse_settings(b""), app_location.RepositorySettings(True, True))
        self.assertEqual(app_location.parse_settings(b"permissive_licenses = false\n"),
                         app_location.RepositorySettings(False, True))
        self.assertEqual(app_location.parse_settings(b"dependency_policy = false\n"),
                         app_location.RepositorySettings(True, False))
        for text in (b"dependency_policy = 0\n", b"licenses = false\n", b"[x\n"):
            with self.subTest(text=text), self.assertRaises(app_location.HostInputError):
                app_location.parse_settings(text)
        self.assertEqual(app_location.repository_settings(temp_dir(self)), app_location.RepositorySettings())

    def test_a_test_never_sees_the_gates_repositories(self) -> None:
        self.assertEqual(checkpoint_unittest.ASSET_REPOSITORIES_ENV, app_location.HOST_REPOSITORIES_ENVIRONMENT)
        self.assertEqual(rust_test_runtime.ASSET_REPOSITORIES_ENV, app_location.HOST_REPOSITORIES_ENVIRONMENT)
        self.assertIn(app_location.HOST_REPOSITORIES_ENVIRONMENT, rust_test_runtime.OBSERVER_ENVIRONMENT)


class LocationTests(unittest.TestCase):
    def test_a_repository_app_wins_and_one_identifier_names_one_app(self) -> None:
        fixture = Fixture(self)
        first = fixture.repository("our-apps", {**app_files("lamp"), **app_files("clock")})
        second = fixture.repository("more", app_files("clock"))
        with host_input(fixture.directory, ("our-apps", first)):
            roots = app_location.app_roots(fixture.seeddesk)
            self.assertEqual(roots.shadowed(), {"lamp"})
            self.assertEqual(roots.locate("lamp").directory, first / "lamp")
            self.assertEqual(roots.locate("lamp").path, "app-repositories/our-apps/lamp")
            self.assertEqual(roots.locate("notepad").directory, fixture.seeddesk / "apps/notepad")
            # Every app the process sees, once each, the repository's winning.
            self.assertEqual([(location.identifier, location.path, location.directory)
                              for location in roots.locations()],
                             [("clock", "app-repositories/our-apps/clock", first / "clock"),
                              ("lamp", "app-repositories/our-apps/lamp", first / "lamp"),
                              ("notepad", "apps/notepad", fixture.seeddesk / "apps/notepad")])
            self.assertEqual(app_location.application_directory(fixture.seeddesk, "clock"), first / "clock")
            self.assertEqual(app_location.build_identity_root(fixture.seeddesk, first / "clock"), first)
            self.assertEqual(app_location.build_identity_root(fixture.seeddesk, fixture.seeddesk / "apps/notepad"),
                             fixture.seeddesk)
        with host_input(fixture.directory, ("our-apps", first), ("more", second)), \
                self.assertRaisesRegex(app_location.HostInputError, "both offer the app clock"):
            app_location.app_roots(fixture.seeddesk)

    def test_the_links_follow_the_host_input_and_nothing_else(self) -> None:
        fixture = Fixture(self)
        first = fixture.repository("our-apps", app_files("clock"))
        second = fixture.repository("more", app_files("dial"))
        links = fixture.seeddesk / app_location.REPOSITORIES_DIRECTORY
        repositories = app_location.parse_host_input(json.dumps({"schema": 1, "repositories": [
            {"name": "our-apps", "checkout": os.fspath(first)}]}).encode())
        app_location.link_repositories(fixture.seeddesk, repositories)
        self.assertEqual(os.readlink(links / "our-apps"), os.fspath(first))
        self.assertTrue((links / "our-apps/clock/main.rs").is_file())
        # A later input adds its names and takes none: the builds of several
        # host lists share one checkout, each reading through its own link.
        app_location.link_repositories(fixture.seeddesk, (app_location.HostRepository("more", second),))
        self.assertEqual(sorted(entry.name for entry in links.iterdir()), ["more", "our-apps"])
        moved = fixture.repository("moved", app_files("dial"))
        app_location.link_repositories(fixture.seeddesk, (app_location.HostRepository("more", moved),))
        self.assertEqual(os.readlink(links / "more"), os.fspath(moved))
        # Without a named repository nothing is touched, so a tool run without
        # the input never takes a link from a gate that runs with it.
        app_location.link_repositories(fixture.seeddesk, ())
        self.assertEqual(os.readlink(links / "more"), os.fspath(moved))
        (links / "more").unlink()
        (links / "more").mkdir()
        with self.assertRaisesRegex(app_location.HostInputError, "no link"):
            app_location.link_repositories(fixture.seeddesk, (app_location.HostRepository("more", second),))

    def test_existing_matching_link_succeeds_without_creating_directory(self) -> None:
        fixture = Fixture(self)
        first = fixture.repository("our-apps", app_files("clock"))
        repositories = (app_location.HostRepository("our-apps", first),)
        app_location.link_repositories(fixture.seeddesk, repositories)
        # Inside a read-only bind-mounted sandbox, mkdir(exist_ok=True) on an existing
        # directory fails with EROFS; link_repositories must skip mkdir when already present.
        with mock.patch.object(Path, "mkdir", side_effect=OSError(30, "Read-only file system")):
            app_location.link_repositories(fixture.seeddesk, repositories)

    def test_concurrent_link_creation_does_not_mistake_symlink_for_real_directory(self) -> None:
        fixture = Fixture(self)
        first = fixture.repository("our-apps", app_files("clock"))
        repositories = (app_location.HostRepository("our-apps", first),)
        links = fixture.seeddesk / app_location.REPOSITORIES_DIRECTORY
        links.mkdir()
        link = links / "our-apps"
        real_lstat = os.lstat
        raced = False

        def racing_lstat(path, *args, **kwargs):
            nonlocal raced
            if not raced and Path(path) == link:
                raced = True
                os.symlink(os.fspath(first), link)
                raise FileNotFoundError(path)
            return real_lstat(path, *args, **kwargs)

        with mock.patch.object(app_location.os, "lstat", side_effect=racing_lstat):
            app_location.link_repositories(fixture.seeddesk, repositories)
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), os.fspath(first))

    def test_only_the_stand_alone_link_command_retires_the_names_its_input_no_longer_holds(self) -> None:
        fixture, first, second = self.shared_checkout()
        links = fixture.seeddesk / app_location.REPOSITORIES_DIRECTORY
        with host_input(fixture.directory, ("more", second)):
            self.assertEqual(app_location.main(["link", "--root", os.fspath(fixture.seeddesk)]), 0)
        self.assertEqual(sorted(entry.name for entry in links.iterdir()), ["more"])

    def shared_checkout(self) -> tuple[Fixture, Path, Path]:
        """The builder's one checkout as two builds share it: the link one build's
        job made to `our-apps`, and `more`, which another build's host input names."""

        fixture = Fixture(self)
        first = fixture.repository("our-apps", app_files("clock"))
        second = fixture.repository("more", app_files("dial"))
        app_location.link_repositories(fixture.seeddesk, (app_location.HostRepository("our-apps", first),))
        return fixture, first, second

    def assert_both_links(self, fixture: Fixture, first: Path, second: Path, tool: str) -> None:
        links = fixture.seeddesk / app_location.REPOSITORIES_DIRECTORY
        self.assertEqual(os.readlink(links / "more"), os.fspath(second))
        kept = links / "our-apps"
        self.assertTrue(kept.is_symlink() and os.readlink(kept) == os.fspath(first),
                        f"{tool} in one build's job took the link another build's job reads through")

    def test_a_job_leaves_the_links_of_other_host_lists_in_a_shared_checkout(self) -> None:
        fixture, first, second = self.shared_checkout()
        with host_input(fixture.directory, ("more", second)) as path:
            environment = {**os.environ, app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(path)}
            result = test_job_runner.run_job(fixture.seeddesk, test_job_model.Job("check-fixture", "check", "true", "fixture"),
                                             environment=environment)
        self.assertTrue(result.passed)
        self.assert_both_links(fixture, first, second, "the job runner")

    def test_the_lockfile_check_leaves_other_builds_links(self) -> None:
        # Every repository's osv-app job ends with `scripts/cargo.sh lock --check`, run
        # in the builder's one checkout with a host input naming only its own clone.
        import cargo_lockfile
        fixture, first, second = self.shared_checkout()
        with host_input(fixture.directory, ("more", second)):
            mirror = temp_dir(self) / "mirror"
            cargo_lockfile.mirror_checkout(fixture.seeddesk, mirror)
            self.assertTrue((mirror / "app-repositories/more/dial/seeddesk-app.toml").is_file())
        self.assert_both_links(fixture, first, second, "the lockfile check")

    def test_the_dependency_tools_leave_other_builds_links(self) -> None:
        import dependency_updates
        fixture, first, second = self.shared_checkout()
        with host_input(fixture.directory, ("more", second)):
            self.assertEqual([repository.name for repository in dependency_updates.named_repositories(fixture.seeddesk)],
                             ["more"])
            self.assert_both_links(fixture, first, second, "the dependency updater's list of repositories")
            # Its inventory links before it reads anything this fixture lacks.
            with mock.patch.object(dependency_updates, "load_catalog"), \
                    mock.patch.object(dependency_updates, "load_repository_apps"), \
                    mock.patch.object(dependency_updates, "scope_paths", return_value=()) as scoped:
                self.assertEqual(dependency_updates.inventory_scopes(fixture.seeddesk), ())
            self.assertEqual([repository.name for repository in scoped.call_args.args[1]], ["more"])
        self.assert_both_links(fixture, first, second, "the dependency updater's inventory")

    def test_the_style_gallery_leaves_other_builds_links(self) -> None:
        import style_gallery
        fixture, first, second = self.shared_checkout()
        with host_input(fixture.directory, ("more", second)):
            notes = style_gallery.render_repositories(fixture.seeddesk, temp_dir(self), None, dict(os.environ),
                                                      app="nowhere/none")
        self.assertEqual(notes, [])
        self.assert_both_links(fixture, first, second, "the style gallery")

    def test_cargos_admission_of_a_repository_app_leaves_other_builds_links(self) -> None:
        fixture, _, second = self.shared_checkout()
        links = fixture.seeddesk / app_location.REPOSITORIES_DIRECTORY
        with host_input(fixture.directory, ("more", second)):
            completed = subprocess.run(
                [sys.executable, "-I", "-B", os.fspath(SCRIPTS / "app_location.py"), "repository-app",
                 "--root", os.fspath(fixture.seeddesk), "--", os.fspath(second / "dial")],
                capture_output=True, text=True, check=False)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(os.readlink(links / "more"), os.fspath(second))
        self.assertTrue((links / "our-apps").is_symlink(),
                        "scripts/cargo.sh inside one build's job took the link another build's job reads through")

    def test_seeddesk_ignores_the_links(self) -> None:
        completed = subprocess.run(["git", "-C", os.fspath(ROOT), "check-ignore", "-q", "--no-index",
                                    "app-repositories/our-apps"], check=False)
        self.assertEqual(completed.returncode, 0, "the links below app-repositories/ are never a change of SeedDesk's")

    def test_cargo_admits_an_app_of_a_named_repository_through_its_link(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", {**app_files("clock"), "seeddesk-app-repository.toml":
                                                   "dependency_policy = false\n", "docs/notes": ""})
        command = [sys.executable, "-I", "-B", os.fspath(SCRIPTS / "app_location.py"), "repository-app",
                   "--root", os.fspath(fixture.seeddesk), "--"]
        environment = clean_environ(drop_names=(app_location.HOST_REPOSITORIES_ENVIRONMENT,))

        def run_admission(directory: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
            return subprocess.run([*command, os.fspath(directory)], capture_output=True, text=True, env=env, check=False)

        refused = run_admission(checkout / "clock", environment)
        self.assertEqual(refused.returncode, 1)
        self.assertIn("names no asset repository", refused.stderr)
        # A list naming nothing, as an agent is shown before any repository
        # has a commit, refuses the same way.
        with host_input(fixture.directory) as path:
            refused = run_admission(checkout / "clock", {**environment, app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(path)})
        self.assertEqual(refused.returncode, 1)
        self.assertIn("names no asset repository", refused.stderr)
        with host_input(fixture.directory, ("our-apps", checkout)) as path:
            environment[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(path)
            for directory in (checkout / "clock", fixture.seeddesk / "app-repositories/our-apps/clock"):
                admitted = run_admission(directory, environment)
                self.assertEqual(admitted.returncode, 0, admitted.stderr)
                self.assertEqual(admitted.stdout.strip().split("\t"),
                                 ["our-apps", "clock", "0", "app-repositories/our-apps/clock"])
            for directory in (checkout / "docs", checkout, fixture.seeddesk / "apps/lamp"):
                self.assertEqual(run_admission(directory, environment).returncode, 1, directory)

    def test_refused_workspace_sibling_path_suggests_runner_relative_app_path(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", {**app_files("clock"), "docs/notes": ""})
        command = [sys.executable, "-I", "-B", os.fspath(SCRIPTS / "app_location.py"), "repository-app",
                   "--root", os.fspath(fixture.seeddesk), "--"]
        environment = clean_environ(drop_names=(app_location.HOST_REPOSITORIES_ENVIRONMENT,))
        with host_input(fixture.directory, ("our-apps", checkout)) as path:
            environment[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(path)
            # On a runner whose checkout is separate from the configured repo mount,
            # `../our-apps/clock` resolves beside the checkout rather than to `checkout`.
            sibling = fixture.seeddesk / "../our-apps/clock"
            refused = subprocess.run([*command, os.fspath(sibling)], capture_output=True, text=True,
                                     env=environment, check=False)
            self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
            self.assertIn("app-repositories/our-apps/clock", refused.stderr)
            self.assertIn('make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test', refused.stderr)
            with self.assertRaises(app_location.HostInputError) as raised:
                app_location.admitted_repository_app(fixture.seeddesk, sibling, environment)
            self.assertIn("app-repositories/our-apps/clock", str(raised.exception))
            self.assertIn('make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test',
                          str(raised.exception))
            # Unknown repositories and non-app directories must not falsely suggest a runner path.
            for other in (
                    fixture.seeddesk / "../unknown-repo/clock",
                    fixture.seeddesk / "../our-apps/docs",
                    checkout / "docs",
                    fixture.seeddesk / "app-repositories/our-apps/docs"):
                with self.subTest(other=other):
                    denied = subprocess.run([*command, os.fspath(other)], capture_output=True, text=True,
                                            env=environment, check=False)
                    self.assertEqual(denied.returncode, 1, denied.stdout + denied.stderr)
                    self.assertNotIn("On a runner", denied.stderr)
                    self.assertNotIn("SEEDDESK_ROOT", denied.stderr)
                    if "app-repositories/" not in os.fspath(other):
                        self.assertNotIn("app-repositories/", denied.stderr)
            # Actual checkout and link admission stay unchanged.
            for admitted_dir in (checkout / "clock", fixture.seeddesk / "app-repositories/our-apps/clock"):
                admitted = subprocess.run([*command, os.fspath(admitted_dir)], capture_output=True, text=True,
                                          env=environment, check=False)
                self.assertEqual(admitted.returncode, 0, admitted.stderr)
                self.assertEqual(admitted.stdout.strip().split("\t"),
                                 ["our-apps", "clock", "1", "app-repositories/our-apps/clock"])

    def test_the_wrapper_refuses_an_app_outside_every_named_repository(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", app_files("clock"))
        # Copy the real wrapper's closure, then deliberately remove the Rust
        # pin: past repository admission it must stop at that missing input.
        scripts = fixture.seeddesk / "scripts"
        scripts.mkdir()
        copy_gate_scripts(fixture.seeddesk, "cargo.sh")
        (fixture.seeddesk / "rust-toolchain.toml").unlink()
        write_files(checkout, {"clock/Makefile": "all:\n", "clock/Cargo.toml": '[package]\nname = "clock"\n'})
        environment = clean_environ(drop_names=(app_location.HOST_REPOSITORIES_ENVIRONMENT,))
        command = [os.fspath(scripts / "cargo.sh"), "--app-directory", os.fspath(checkout / "clock"),
                   "--target-dir", os.fspath(fixture.directory / "target"), "build"]
        refused = fixture_run(command, capture_output=True, text=True, env=environment, check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("at the top of an asset repository the host names", refused.stderr)
        with host_input(fixture.directory, ("our-apps", checkout)) as path:
            environment[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(path)
            admitted = fixture_run(command, capture_output=True, text=True, env=environment, check=False)
        self.assertNotEqual(admitted.returncode, 0)
        self.assertNotIn("at the top of an asset repository", admitted.stderr)
        self.assertIn("names no exact Rust release", admitted.stderr)
        self.assertTrue((fixture.seeddesk / "app-repositories/our-apps").is_symlink())


class JobModelTests(unittest.TestCase):
    def composed(self, fixture: Fixture, *repositories: tuple[str, Path, str | None], side: str = "head"):
        named = tuple(app_location.HostRepository(name, checkout, base) for name, checkout, base in repositories)
        tree = test_job_model.CommitTree(fixture.seeddesk, git(fixture.seeddesk, "rev-parse", "HEAD"))
        return test_job_model.with_repositories(fixture.seeddesk, tree, side=side, repositories=named)

    def test_without_the_host_input_the_tree_is_seeddesks_alone(self) -> None:
        fixture = Fixture(self)
        tree = test_job_model.CommitTree(fixture.seeddesk, fixture.base)
        os.environ.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
        self.assertIs(test_job_model.with_repositories(fixture.seeddesk, tree), tree)
        snapshot = test_job_model.read_snapshot(tree)
        self.assertEqual(test_job_model.validate(snapshot), [])
        self.assertEqual([item.id for item in snapshot.definitions.jobs],
                         ["app-catalog", "check-app-lamp", "check-app-notepad", "tests-root"])

    def test_a_repository_joins_below_its_name_and_takes_its_apps_place(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", {
            **app_files("lamp"), **app_files("clock"),
            "seeddesk-app-repository.toml": "",
            "tjm.json": json.dumps({"seeddesk-app-repository.toml": {"jobs": ["check-app-lamp", "check-app-clock"]}}),
        })
        snapshot = test_job_model.read_snapshot(self.composed(fixture, ("our-apps", checkout, None)))
        self.assertEqual(test_job_model.validate(snapshot), [])
        self.assertEqual([item.id for item in snapshot.definitions.jobs],
                         ["app-catalog", "check-app-notepad", "check-app-clock", "check-app-lamp", "tests-root"])
        self.assertEqual(snapshot.definitions.source("check-app-lamp"),
                         "app-repositories/our-apps/lamp/TestJobDefinitions.json")
        files = snapshot.tree.files()
        self.assertNotIn("apps/lamp/main.rs", files)
        self.assertIn("app-repositories/our-apps/lamp/main.rs", files)
        self.assertEqual(snapshot.tree.read("app-repositories/our-apps/clock/main.rs"), b"fn main() {}\n")
        self.assertEqual(test_job_coverage.repository_apps(files),
                         {"clock": "app-repositories/our-apps/clock", "lamp": "app-repositories/our-apps/lamp",
                          "notepad": "apps/notepad"})

    def test_every_mapping_rule_holds_inside_a_repository(self) -> None:
        fixture = Fixture(self)
        commit(fixture.seeddesk, {"tjm.json": json.dumps({"README": {"jobs": ["check-app-clock"]},
                                                          "root.py": {"jobs": ["tests-root"]}})})
        first = fixture.repository("our-apps", {
            **app_files("clock"),
            "clock/extra.rs": "",
            "clock/tjm.json": json.dumps({
                "main.rs": {"jobs": ["check-app-clock", "tests-root"]},
                "seeddesk-app.toml": {"jobs": ["check-app-clock", "app-catalog"]},
                "extra.rs": {"jobs": ["check-app-dial"]},
            }),
            "unmapped.txt": "",
        })
        second = fixture.repository("more", {**app_files("dial"), **app_files("clock")})
        snapshot = test_job_model.read_snapshot(
            self.composed(fixture, ("our-apps", first, None), ("more", second, None)))
        problems = test_job_model.validate(snapshot)
        expected = {
            "app-repositories/our-apps/clock/main.rs": "SeedDesk's job 'tests-root'",
            "app-repositories/our-apps/clock/extra.rs": "a job of asset repository more",
            "README": "SeedDesk's own files name no job of an asset repository",
            "app-repositories/our-apps/unmapped.txt": "does not exist",
            "app-repositories/more/clock/seeddesk-app.toml": "both offer the app clock",
        }
        for path, words in expected.items():
            self.assertTrue(any(problem.path == path and words in problem for problem in problems),
                            f"{path}: {words}\n" + "\n".join(problems))
        self.assertEqual(len(problems), len(expected), "\n".join(problems))

    def test_a_repository_declares_jobs_only_in_its_app_and_theme_folders(self) -> None:
        fixture = Fixture(self)
        tools = app_files("tools")
        del tools["tools/seeddesk-app.toml"]
        tools["tools/tjm.json"] = json.dumps({"main.rs": {"jobs": ["check-app-tools"]}})
        checkout = fixture.repository("our-apps", {**app_files("clock"), **tools})
        problems = test_job_model.validate(test_job_model.read_snapshot(
            self.composed(fixture, ("our-apps", checkout, None))))
        self.assertEqual(problems, [
            "app-repositories/our-apps/tools/TestJobDefinitions.json declares jobs in a folder that is neither an "
            "app nor a theme: app-repositories/our-apps/tools has no seeddesk-app.toml or seeddesk-asset.toml"])

    def test_seeddesk_keeps_no_file_where_repositories_appear(self) -> None:
        fixture = Fixture(self)
        commit(fixture.seeddesk, {"app-repositories/x/y": "", "app-repositories/x/tjm.json": "{}"})
        problems = test_job_model.validate(test_job_model.read_snapshot(test_job_model.WorkingTree(fixture.seeddesk)))
        self.assertTrue(any(problem.path == "app-repositories/x/y" and "SeedDesk keeps no file there" in problem
                            for problem in problems), problems)

    def test_seeddesk_depends_on_no_job_or_app_only_a_repository_has(self) -> None:
        """
        SeedDesk itself must not reference jobs or apps that exist only in an asset repository.
        Otherwise composed gates would pass while standalone tools without host input would break.
        """

        fixture = Fixture(self)
        definitions = json.loads(json.dumps(ROOT_DEFINITIONS))
        definitions["groups"]["clocks"] = []
        definitions["jobs"] += [job("uses-clock"), job("uses-lamp"), job("uses-clocks")]
        definitions["jobs"][-3]["depends_on"] = ["check-app-clock"]
        definitions["jobs"][-2]["depends_on"] = ["check-app-lamp"]
        definitions["jobs"][-1]["depends_on"] = ["@clocks"]
        commit(fixture.seeddesk, {
            "TestJobDefinitions.json": json.dumps(definitions),
            "tjm.json": json.dumps({"README": {"jobs": []},
                                    "root.py": {"jobs": ["tests-root", "uses-clock", "uses-lamp", "uses-clocks"]}}),
        })
        clock = app_files("clock")
        clock["clock/TestJobDefinitions.json"] = json.dumps({"jobs": [job("check-app-clock")],
                                                             "groups": {"clocks": ["check-app-clock"]}})
        checkout = fixture.repository("our-apps", {**clock, **app_files("lamp")})
        snapshot = test_job_model.read_snapshot(self.composed(fixture, ("our-apps", checkout, None)))
        # Only the job naming the repository's own app: `lamp` takes the place
        # of SeedDesk's own, which SeedDesk alone still has, and the group is
        # one the repository's app chose to join.
        self.assertEqual([problem for problem in test_job_model.validate(snapshot)
                          if "depend on no asset repository" in problem],
                         ["job 'uses-clock' depends on 'check-app-clock', a job of app clock in asset repository "
                          "our-apps; SeedDesk's own jobs depend on no asset repository, so SeedDesk alone would name "
                          "a job it does not have"])

        registry = {"full": (
            test_job_coverage.DeclaredCase("clock", "acceptance", (), ("clock",)),
            test_job_coverage.DeclaredCase("lamp", "acceptance", (), ("lamp", "notepad")),
            test_job_coverage.DeclaredCase("everything", "acceptance"),
        )}
        problems = test_job_coverage.inventory_problems(fixture.seeddesk, snapshot, registry=registry)
        self.assertEqual([problem for problem in problems if "launches" in problem], [
            "VM case full/clock launches clock, an app of asset repository our-apps; SeedDesk's own VM cases launch "
            "only SeedDesk's own apps, because SeedDesk depends on no asset repository"])
        self.assertTrue(all(problem.path == test_job_coverage.REGISTRY_FILE
                            for problem in problems if "launches" in problem))
        declared = [case.applications for cases in test_job_coverage.read_registry(ROOT).values() for case in cases]
        self.assertTrue(any(applications for applications in declared), declared)
        self.assertTrue(all(applications is None or all(isinstance(app, str) for app in applications)
                            for applications in declared))

    def test_a_shared_crates_change_runs_the_tests_of_every_app_that_uses_it(self) -> None:
        """
        A shared crate's file names only its crate groups, and each app's uses joins them via the
        root's real app_job_template.
        Changing that file makes tests pending for every using app (built-in or repository) while
        leaving non-users untouched.
        """

        real = json.loads((ROOT / test_job_model.DEFINITIONS_FILE).read_text(encoding="utf-8"))
        template = real[test_job_model.TEMPLATE_FIELD]
        # Every group the template's entries join, SeedDesk's own apps' `builtin_groups` too, as the real root
        # declares them: SDScheduler refuses a membership in a group the root does not declare.
        groups = {name: [] for entry in template for field in ("groups", "builtin_groups")
                  for name in entry.get(field, []) if "{uses}" not in name}
        groups.update({f"{prefix}shared": [] for prefix in
                       ("app-payloads-using-", "app-test-builds-using-", "app-checks-exercising-")})
        definitions = {
            **ROOT_DEFINITIONS,
            "groups": groups,
            "hub_files": ["crates/apps/shared/"],
            "app_job_slots": {prefix: "app-catalog" for prefix in real[test_job_model.SLOTS_FIELD]},
            test_job_model.TEMPLATE_FIELD: template,
        }

        def standard_app(app: str, uses: tuple[str, ...], prefix: str = "") -> dict[str, str]:
            return {
                f"{prefix}{app}/seeddesk-app.toml": "",
                f"{prefix}{app}/TestJobDefinitions.json": json.dumps({"standard_jobs": {
                    "uses": list(uses), "formatted": [{"suffix": "", "package": app}], "unit": ["--all-targets"],
                    "tests": [{"suffix": "", "package": app, "target": f"bin:{app}"}]}}),
                f"{prefix}{app}/main.rs": "fn main() {}\n",
                f"{prefix}{app}/tjm.json": json.dumps({
                    "main.rs": {"jobs": [f"build-app-{app}", f"build-rust-app-{app}", f"tests-app-{app}"]},
                    "seeddesk-app.toml": {"jobs": [f"check-app-{app}", "app-catalog"]},
                }),
            }

        fixture = Fixture(self)
        base = commit(fixture.seeddesk, {
            test_job_model.DEFINITIONS_FILE: json.dumps(definitions),
            "crates/apps/shared/src/lib.rs": "pub fn shine() {}\n",
            "crates/apps/shared/src/tjm.json": json.dumps({"lib.rs": {"jobs": [
                "@app-payloads-using-shared", "@app-test-builds-using-shared", "@app-checks-exercising-shared"]}}),
            **standard_app("lamp", ("shared",), "apps/"),
            **standard_app("notepad", (), "apps/"),
        }, "apps use the shared crate")
        head = commit(fixture.seeddesk, {"crates/apps/shared/src/lib.rs": "pub fn shine() { glow(); }\n"},
                      "the shared crate changes")
        checkout = fixture.repository("our-apps", standard_app("clock", ("shared",)))
        with host_input(fixture.directory, ("our-apps", checkout, git(checkout, "rev-parse", "HEAD"))):
            plan = planned(fixture, head, base)
        pending = {item.job.id: [reason.describe() for reason in item.reasons] for item in plan.pending}
        changed = "crates/apps/shared/src/lib.rs changed"
        for app in ("lamp", "clock"):
            self.assertEqual(pending.get(f"tests-app-{app}"), [f"{changed} (through @app-checks-exercising-shared)"])
            self.assertEqual(pending.get(f"build-rust-app-{app}"), [
                f"{changed} (through @app-test-builds-using-shared)", f"pulled in by tests-app-{app}"])
            self.assertNotIn(f"build-app-{app}", pending, "no consumer needs the release payload")
            self.assertEqual(pending.get(f"check-production-app-{app}"), [
                f"{changed} (through @app-payloads-using-shared)"])
        self.assertEqual(set(pending), {f"{job}-{app}" for job in (
            "check-production-app", "build-rust-app", "tests-app")
                                        for app in ("lamp", "clock")})

    def test_each_repository_is_compared_with_its_own_base(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", {**app_files("clock"), **app_files("dial")})
        base = git(checkout, "rev-parse", "HEAD")
        commit(checkout, {"clock/main.rs": "fn main() { tick(); }\n"})
        with host_input(fixture.directory, ("our-apps", checkout, base)):
            plan = planned(fixture, fixture.base, fixture.base)
        self.assertEqual([item.job.id for item in plan.pending], ["check-app-clock"])
        self.assertEqual([reason.describe() for reason in plan.pending[0].reasons],
                         ["app-repositories/our-apps/clock/main.rs changed"])
        self.assertEqual(plan.unkeyed, frozenset())
        # Without a base, the repository is new in every job it reaches, and a
        # proof of the same key stands, as on a canonical checkout.
        proofs = fixture.directory / "proofs"
        with host_input(fixture.directory, ("our-apps", checkout)), scheduled(None):
            dial = gate_plan.named_keys(fixture.seeddesk, {"check-app-dial"})["check-app-dial"]
        prove(proofs, dial, "check-app-dial", fixture.base)
        with host_input(fixture.directory, ("our-apps", checkout)):
            plan = planned(fixture, fixture.base, fixture.base, proofs)
        self.assertEqual([item.job.id for item in plan.pending], ["app-catalog", "check-app-clock"])
        self.assertEqual(plan.proven, ("check-app-dial",))

    def test_a_repository_with_uncommitted_changes_runs_its_jobs_without_proofs(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", {**app_files("clock"), **app_files("dial")})
        base = git(checkout, "rev-parse", "HEAD")
        write_file(checkout / "clock/new.rs", "")
        proofs = fixture.directory / "proofs"
        with host_input(fixture.directory, ("our-apps", checkout, base)):
            plan = planned(fixture, fixture.base, fixture.base, proofs)
            for identifier, key in plan.keys.items():
                prove(proofs, key, identifier, fixture.base)
            again = planned(fixture, fixture.base, fixture.base, proofs)
        reached = {"app-catalog", "check-app-clock", "check-app-dial"}
        for result in (plan, again):
            self.assertEqual({item.job.id for item in result.pending}, reached)
            self.assertEqual(result.unkeyed, reached)
            self.assertEqual(result.proven, ())
        self.assertIn("app-repositories/our-apps has uncommitted changes",
                      again.pending[0].reasons[0].describe())

    def test_the_gate_writes_no_proof_and_keeps_no_output_for_a_dirty_repository(self) -> None:
        import test_job_gate

        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", app_files("clock"))
        write_file(checkout / "clock/new.rs", "")
        store = fixture.directory / "proofs"
        with host_input(fixture.directory, ("our-apps", checkout)), scheduled(store), \
                mock.patch.object(test_job_gate, "resolve_base", return_value=fixture.base):
            plan = test_job_gate.plan_gate(fixture.seeddesk, full_repository=False, store=store, failed=())
        by_id = {item.id: item for item in plan.jobs}
        self.assertIsNone(by_id["check-app-clock"].key)
        self.assertNotIn("check-app-clock", plan.keys)
        self.assertIn("our-apps with its uncommitted changes", plan.note)

    def test_a_job_command_reaches_the_repository_through_its_link(self) -> None:
        fixture = Fixture(self)
        checkout = fixture.repository("our-apps", app_files("clock"))
        with host_input(fixture.directory, ("our-apps", checkout)) as path:
            environment = {**os.environ, app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(path)}
            self.assertIsNone(test_job_runner.link_repositories(fixture.seeddesk, environment))
            self.assertEqual((fixture.seeddesk / "app-repositories/our-apps/clock/main.rs").read_text(),
                             "fn main() {}\n")
            (fixture.seeddesk / "app-repositories/our-apps").unlink()
            write_file(fixture.seeddesk / "app-repositories/our-apps", "")
            problem = test_job_runner.link_repositories(fixture.seeddesk, environment)
        self.assertIn("cannot be reached from this checkout", problem)


class CatalogTests(unittest.TestCase):
    def repository_with_a_copy_of(self, fixture_directory: Path, app: str, name: str = "our-apps",
                                  settings: str = "") -> Path:
        checkout = fixture_directory / name
        # Byte for byte, as `asset_repository.py move-out` moves an app: nothing
        # in its directory says where it lies, its workloads' sources included.
        shutil.copytree(ROOT / "apps" / app, checkout / app, ignore=shutil.ignore_patterns("target"))
        # Outside SeedDesk the fixture owns its participation inventory too;
        # central declarations apply only while an app is built in.
        prefix = f"apps/{app}/"
        tree = test_job_model.WorkingTree(ROOT)
        snapshot = test_job_model.read_snapshot(tree)
        contents = {path[len(prefix):]: data for path, data in tree.read_many(
            path for path in tree.files() if path.startswith(prefix)).items()}
        updates, _ = asset_repository.participation_updates(tree, app, contents,
            (job.id for job in snapshot.definitions.jobs if job.kind == "tests"
             and snapshot.definitions.source(job.id).startswith(prefix)))
        write_files(checkout / app, updates)
        write_files(checkout, {"seeddesk-app-repository.toml": settings})
        commit(checkout)
        return checkout

    def setUp(self) -> None:
        self.directory = temp_dir(self, prefix="asset-repositories-catalog-")
        def download(name, version, _checksum, _destination):
            raise AssertionError(f"a catalog test downloaded {name} {version}")
        self.enterContext(mock.patch.object(third_party_archives, "download_crate", side_effect=download))
        # License/notice checks normally read crate archives from cache or crates.io.
        # Mock crate_evidence to return MIT with no notice for lockfile crates so tests check the
        # app's own licensing without network access.
        def archive_evidence(_root, packages, _cache):
            return {package["sha256"]: ({"name": package["name"], "version": package["version"], "license": "MIT"}, {})
                    for package in packages}
        self.enterContext(mock.patch.object(third_party_notices, "crate_evidence", side_effect=archive_evidence))

    def test_a_repository_app_is_the_user_layer_beside_seeddesks_own(self) -> None:
        checkout = self.repository_with_a_copy_of(self.directory, "stopwatch")
        built_in = {app.identifier for app in app_catalog.load_catalog(ROOT)}
        with host_input(self.directory, ("our-apps", checkout)):
            self.assertEqual({app.identifier for app in app_catalog.load_catalog(ROOT)}, built_in - {"stopwatch"})
            self.assertEqual([app.directory for app in app_catalog.load_repository_apps(ROOT)],
                             [checkout / "stopwatch"])
            every = app_catalog.load_every_app(ROOT)
            self.assertEqual([app.identifier for app in every].count("stopwatch"), 1)
            self.assertEqual([app.identifier for app in app_catalog.load_changed_apps(ROOT, {"stopwatch"})],
                             ["stopwatch"])
            self.assertEqual(app_catalog.load_changed_apps(ROOT, {"stopwatch"})[0].directory, checkout / "stopwatch")
            self.assertEqual(app_catalog.app_build_id(ROOT, every[[app.identifier for app in every]
                                                                .index("stopwatch")]),
                             git(checkout, "rev-parse", "HEAD"))
            units = rust_formatting.application_units(ROOT, ROOT / "target")
            self.assertIn(checkout / "stopwatch/Cargo.toml", [unit.manifest for unit in units])
            self.assertIn("app-repositories/our-apps/stopwatch", third_party_notices.scopes(ROOT))
            self.assertNotIn("apps/stopwatch", third_party_notices.scopes(ROOT))
            self.assertEqual(third_party_notices.scope_directory(ROOT, "app-repositories/our-apps/stopwatch"),
                             checkout / "stopwatch")
            self.assertNotIn("app-repositories/our-apps/stopwatch",
                             third_party_notices.scopes(ROOT, repositories=False))
        self.assertEqual({app.identifier for app in app_catalog.load_catalog(ROOT)}, built_in)
        self.assertEqual(third_party_notices.tracked_inputs(["app-repositories/r/clock/Cargo.toml",
                                                             "app-repositories/r/clock/Cargo.lock"]),
                         {"app-repositories/r/clock/Cargo.lock": "app-repositories/r/clock"})

    def test_the_comparison_of_every_app_takes_the_repositories_apps_as_the_user_layer(self) -> None:
        checkout = self.repository_with_a_copy_of(self.directory, "stopwatch")
        shutil.copytree(checkout / "stopwatch", checkout / "second-watch")
        manifest = checkout / "second-watch/seeddesk-app.toml"
        write_file(manifest, manifest.read_text().replace('id = "stopwatch"', 'id = "second-watch"'))
        commit(checkout)

        def validate() -> subprocess.CompletedProcess[str]:
            with host_input(self.directory, ("our-apps", checkout)) as path:
                env = {**os.environ, app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(path)}
                return subprocess.run(
                    [sys.executable, "-B", os.fspath(SCRIPTS / "app_catalog.py"), "validate", "--root",
                     os.fspath(ROOT), "--target-directory", os.fspath(self.directory / "target")],
                    capture_output=True, text=True, env=env, check=False)

        completed = validate()
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("share the title", completed.stderr)
        shutil.rmtree(checkout / "second-watch")
        commit(checkout)
        completed = validate()
        self.assertEqual(completed.returncode, 0, completed.stderr)

    def test_an_app_of_a_repository_is_checked_by_its_directory_and_may_keep_its_own_licensing(self) -> None:
        checkout = self.repository_with_a_copy_of(self.directory, "stopwatch")
        manifest = checkout / "stopwatch/Cargo.toml"
        with host_input(self.directory, ("our-apps", checkout)):
            self.assertEqual(app_checks.check(ROOT, checkout / "stopwatch"), [])
            third_party_licenses.check_app_directory(ROOT, checkout / "stopwatch")
            write_file(manifest, manifest.read_text().replace('license = "MIT"', 'license = "GPL-3.0-only"'))
            commit(checkout)
            problems = app_checks.check(ROOT, checkout / "stopwatch")
            self.assertTrue(any(problem.startswith("its license: ") for problem in problems), problems)
            commit(checkout, {"seeddesk-app-repository.toml": "permissive_licenses = false\n"})
            self.assertEqual(app_checks.check(ROOT, checkout / "stopwatch"), [])

    def test_a_repositorys_own_exceptions_alone_except_its_files(self) -> None:
        checkout = self.directory / "our-apps"
        shutil.copytree(ROOT / "apps/stopwatch", checkout / "stopwatch", ignore=shutil.ignore_patterns("target"))
        app = checkout / "stopwatch"
        write_files(app, {"fonts/face.ttf": "font", "third-party-licenses.json":
                          {"schema": 1, "files": {"fonts/face.ttf": "GPL-3.0-only"}}})
        with self.assertRaisesRegex(third_party_licenses.LicensePolicyError,
                                    "stopwatch/fonts/face.ttf is declared 'GPL-3.0-only'.*"
                                    "stopwatch/third-party-license-exceptions.json"):
            third_party_licenses.check_app_directory(ROOT, app)
        digest = third_party_notices.digest(b"font")
        write_files(app, {"third-party-license-exceptions.json": {"schema": 1, "file_exceptions": [{
            "path": "fonts/face.ttf", "sha256": digest, "license": "GPL-3.0-only", "approved": "2026-10-03",
            "reason": "A test's own approval."}]}})
        third_party_licenses.check_app_directory(ROOT, app)

    def test_the_dependency_tools_reach_a_repositorys_apps_unless_it_keeps_its_own(self) -> None:
        import dependency_updates

        root = self.directory / "seeddesk"
        commit(root, {"Cargo.toml": '[package]\nname = "x"\n', "Cargo.lock": "version = 4\n",
                      "TestJobDefinitions.json": ROOT_DEFINITIONS})
        checkout = self.repository_with_a_copy_of(self.directory, "stopwatch")
        with host_input(self.directory, ("our-apps", checkout)):
            scopes = dependency_updates.inventory_scopes(root)
            self.assertEqual([(scope.identifier, scope.manifest) for scope in scopes[1:]],
                             [("app:stopwatch", root / "app-repositories/our-apps/stopwatch/Cargo.toml")])
            self.assertIn(root / "app-repositories/our-apps/stopwatch/Cargo.toml",
                          dependency_updates._repository_manifests(root))
            commit(checkout, {"seeddesk-app-repository.toml": "dependency_policy = false\n"})
            self.assertEqual([scope.identifier for scope in dependency_updates.inventory_scopes(root)], ["root"])
        os.environ.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
        self.assertEqual([scope.identifier for scope in dependency_updates.inventory_scopes(root)], ["root"])

    def test_a_repository_apps_payload_is_a_component_of_its_own_revision(self) -> None:
        import runtime_components

        checkout = self.repository_with_a_copy_of(self.directory, "stopwatch")
        with host_input(self.directory, ("our-apps", checkout)):
            item = runtime_components.component(ROOT, "build-app-stopwatch")
            self.assertEqual(item.app.directory, checkout / "stopwatch")
            self.assertEqual(runtime_components.identity_head(ROOT, item, "f" * 40), git(checkout, "rev-parse", "HEAD"))
            write_files(checkout, {"stopwatch/new.rs": ""})
            with self.assertRaisesRegex(runtime_components.ComponentError, "uncommitted changes"):
                runtime_components.identity_head(ROOT, item, "f" * 40)
            # SeedDesk's own runtime never holds a repository's app.
            self.assertNotIn("stopwatch", [app.identifier for app in runtime_components.load_apps(ROOT)])
        built_in = runtime_components.component(ROOT, "build-app-stopwatch")
        self.assertEqual(runtime_components.identity_head(ROOT, built_in, "f" * 40), "f" * 40)

    def test_a_repository_may_keep_its_own_dependencies(self) -> None:
        root = self.directory / "seeddesk"
        checkout = self.directory / "our-apps"
        write_files(checkout, {"clock/Cargo.toml": "", "seeddesk-app-repository.toml": "dependency_policy = false\n"})
        (root / "scripts").mkdir(parents=True)
        (root / "app-repositories").mkdir()
        (root / "app-repositories/our-apps").symlink_to(checkout)
        manifest = root / "app-repositories/our-apps/clock/Cargo.toml"
        with mock.patch.object(dependency_security, "_SCRIPTS_DIRECTORY", root / "scripts"):
            self.assertEqual(dependency_security.repository_keeping_its_own_dependencies(manifest), "our-apps")
            write_files(checkout, {"seeddesk-app-repository.toml": ""})
            self.assertIsNone(dependency_security.repository_keeping_its_own_dependencies(manifest))
            self.assertIsNone(dependency_security.repository_keeping_its_own_dependencies(ROOT / "Cargo.toml"))
        write_files(checkout, {"clock/Cargo.lock": ""})
        self.assertEqual(dependency_security_attempt._manifest_identity(root, manifest),
                         ("repository-app", "our-apps/clock", manifest))
        identity, found = dependency_security_attempt._manifest_for_request(root, "repository-app", "our-apps/clock")
        self.assertEqual((identity, found), (("repository-app", "our-apps/clock"), manifest))
        with self.assertRaises(dependency_security_attempt.AttemptError):
            dependency_security_attempt._manifest_identity(root, root / "app-repositories/our-apps/Cargo.toml")
        (root / "app-repositories/our-apps").unlink()
        shutil.copytree(checkout, root / "app-repositories/our-apps")
        with self.assertRaisesRegex(dependency_security_attempt.AttemptError, "only through the link"):
            dependency_security_attempt._manifest_identity(root, manifest)
