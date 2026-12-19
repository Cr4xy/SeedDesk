"""
Tests `scripts/asset_repository.py move-out` using isolated temp SeedDesk checkouts and target asset
repositories.
SeedDesk's tree records nothing about any asset repository, so test fixtures follow the same rule.
"""

from __future__ import annotations

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import stat
import subprocess
import unittest
from unittest import mock

from repo_test_support import (
    ROOT,
    add_worktree,
    capture_streams,
    commit_all,
    git,
    init_git_repo,
    read_json,
    temp_dir,
    write_files,
)

import app_location  # noqa: E402
import app_test_capabilities  # noqa: E402
import asset_repository  # noqa: E402
import test_job_model  # noqa: E402

GIT_ENVIRONMENT = {
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@example.invalid",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@example.invalid",
}


def commit(directory: Path, files: dict[str, str] | None = None, message: str = "change") -> str:
    if not (directory / ".git").exists():
        init_git_repo(directory, user_name=None, user_email=None)
    if files:
        write_files(directory, files)
    return commit_all(directory, message)


def job(identifier: str, kind: str = "check", command: str = "true", **extra: object) -> dict:
    return {"id": identifier, "kind": kind, "command": command, "description": f"Runs {identifier}.", **extra}


def definitions_with_app_tests() -> dict:
    definitions = json.loads(json.dumps(DEFINITIONS))
    definitions["app_job_template"].append(job("tests-app-{app}", "tests"))
    definitions["app_job_slots"]["tests-app-"] = "app-catalog"
    return definitions


# The checks SeedDesk's job model requires of every app, in the shape the
# root's real template gives them: a payload probe, an advisory check, Clippy
# and the app's own check.
TEMPLATE = [
    job("build-app-{app}", "build", "python3 -B scripts/test_job_apps.py probe {app}", skip_hashing=True,
        groups=["all", "app-payloads"]),
    job("osv-app-{app}", "check", "python3 -B scripts/dependency_security.py --manifest {directory}/Cargo.toml",
        skip_hashing=True, groups=["all"]),
    job("clippy-app-{app}", "check", './scripts/cargo.sh --app-directory "$PWD/{directory}" clippy',
        groups=["all"]),
    job("check-app-{app}", "check", "python3 -B scripts/app_checks.py {directory}", groups=["all"]),
]
DEFINITIONS = {
    "jobs": [
        job("app-catalog", command="python3 -B scripts/app_catalog.py validate"),
        job("tests-root"),
        # The runtime builds every app's payload through a group its apps
        # join, as the real `build-runtime` does.
        job("build-runtime", "build", skip_hashing=True, depends_on=["@app-payloads"]),
    ],
    "groups": {"all": ["app-catalog", "tests-root", "build-runtime"], "app-payloads": []},
    "hub_files": [],
    "app_job_slots": {"build-app-": "app-catalog", "osv-app-": "app-catalog", "clippy-app-": "app-catalog",
                      "check-app-": "app-catalog"},
    "app_job_template": TEMPLATE,
    "app_facing_jobs": ["app-catalog"],
    "app_api_crates": ["seeddesk-ui"],
}
STANDARD_JOBS = {
    "standard_jobs": {
        "uses": [],
        "formatted": [{"suffix": "", "package": "lamp"}],
        "unit": ["--all-targets"],
        "tests": [{"suffix": "", "package": "lamp", "target": "bin:lamp"}],
    },
}
# One VM case that launches nothing and one that launches `launched`, read by
# the registry probe exactly as the real registry is.
REGISTRY = """\
from types import SimpleNamespace


def case(case_id, applications):
    return SimpleNamespace(case_id=case_id, kind=SimpleNamespace(value="acceptance"), depends_on=(),
                           applications=applications)


VM_SCENARIO_GRAPHS = {"full": SimpleNamespace(cases=[case("idle", ()), case("launch", ("launched",))])}
"""


def lamp(**extra: str) -> dict[str, str]:

    return {
        "apps/lamp/seeddesk-app.toml": 'schema = 1\nid = "lamp"\ntitle = "Desk Lamp"\n',
        "apps/lamp/TestJobDefinitions.json": json.dumps(STANDARD_JOBS),
        "apps/lamp/main.rs": "fn main() {}\n",
        "apps/lamp/run.sh": "#!/bin/sh\nexec true\n",
        "apps/lamp/tjm.json": json.dumps({
            "main.rs": {"jobs": ["check-app-lamp", "clippy-app-lamp"]},
            "run.sh": {"jobs": ["check-app-lamp"]},
            "seeddesk-app.toml": {"jobs": ["check-app-lamp", "app-catalog"]},
        }),
        **extra,
    }


class Fixture:

    def __init__(self, test: unittest.TestCase, files: dict[str, str] | None = None):
        self.directory = temp_dir(test, prefix="app-move-out-").resolve()
        test.enterContext(mock.patch.dict(os.environ, GIT_ENVIRONMENT))
        self.seeddesk = self.directory / "seeddesk"
        init_git_repo(self.seeddesk, user_name=None, user_email=None)
        write_files(self.seeddesk, {
            "TestJobDefinitions.json": json.dumps(DEFINITIONS),
            "tjm.json": json.dumps({".gitignore": {"jobs": []}, "README": {"jobs": []},
                                    "catalog.py": {"jobs": ["app-catalog"]}, "root.py": {"jobs": ["tests-root"]}}),
            ".gitignore": "target/\n",
            "README": "SeedDesk.\n",
            "catalog.py": "",
            "root.py": "",
            "tests/vm/vm_acceptance/registry.py": REGISTRY,
            "tests/vm/vm_acceptance/tjm.json": json.dumps({"registry.py": {"jobs": []}}),
            **lamp(),
            **(files or {}),
        }, executable=("apps/lamp/run.sh",))
        self.base = commit_all(self.seeddesk, "base", allow_empty=False)

    def repository(self, name: str = "our-apps", files: dict[str, str] | None = None) -> Path:

        checkout = self.directory / "repositories" / name
        init_git_repo(checkout, user_name=None, user_email=None)
        if files is not None:
            commit(checkout, files, "repository")
        return checkout

    def move(self, repository: Path, *options: str, app: str = "lamp") -> tuple[int, str, str]:
        with capture_streams() as (output, errors):
            status = asset_repository.main(["move-out", *options, "--root", os.fspath(self.seeddesk), app,
                                            os.fspath(repository)])
        return status, output.getvalue(), errors.getvalue()

    def state(self, checkout: Path) -> tuple[str, str]:

        files = sorted(os.path.relpath(os.path.join(directory, name), checkout)
                       for directory, _directories, names in os.walk(checkout) if ".git" not in directory
                       for name in names)
        return git(checkout, "status", "--porcelain", "--untracked-files=all", "--ignored"), "\n".join(files)


def printed_commands(output: str) -> list[list[str]]:

    return [shlex.split(line.strip()) for line in output.splitlines() if line.strip().startswith("git -C ")]


class MoveOutTests(unittest.TestCase):
    def test_existing_app_generates_and_maps_its_source_inventory_without_moving(self) -> None:
        fixture = Fixture(self)
        commit(fixture.seeddesk, {
            "TestJobDefinitions.json": json.dumps(definitions_with_app_tests()),
            "config/test-capabilities.json": json.dumps({"schema": 1, "capabilities": {"fixture-device": "A device"}, "skips": []}),
        })
        helper = {"path": "main.rs", "function": "child", "reason": "parent-launched helper: child result checked by the parent"}
        source = ('#[cfg(test)] mod tests { #[test] #[ignore = "manual diagnostic; run by hand"] '
                  'fn sweep() {} fn child() { if missing() { return; } } }')
        files = {path.removeprefix("apps/"): value for path, value in lamp().items()}
        files.update({"lamp/main.rs": source,
                      "lamp/Cargo.toml": '[package]\nname="lamp"\nversion="0.1.0"\n',
                      "lamp/test-capabilities.json": '{"schema":1,"skips":[]}',
                      "lamp/test-exclusions.json": json.dumps({"schema": 1, "rust_ignored": [], "rust_helpers": [helper]})})
        repository = fixture.repository(files=files)
        directory = repository / "lamp"
        before = fixture.state(repository)
        with self.assertRaisesRegex(ValueError, "test-exclusions.json.*declare-tests"):
            app_test_capabilities.check_app(fixture.seeddesk, directory)
        status, lines = asset_repository.declare_tests(fixture.seeddesk, directory, checking=True)
        self.assertEqual(status, 0, lines)
        self.assertEqual(fixture.state(repository), before)
        capabilities = (directory / "test-capabilities.json").read_bytes()
        with redirect_stdout(io.StringIO()):
            self.assertEqual(asset_repository.main(["declare-tests", "--root", os.fspath(fixture.seeddesk),
                                                    os.fspath(directory)]), 0)
        inventory = read_json(directory / "test-exclusions.json")
        self.assertEqual(inventory["rust_ignored"], [{"path": "main.rs", "function": "sweep",
                                                     "reason": "manual diagnostic; run by hand"}])
        self.assertEqual(inventory["rust_helpers"], [helper])
        self.assertEqual((directory / "test-capabilities.json").read_bytes(), capabilities)
        mapping = read_json(directory / "tjm.json")
        self.assertEqual(mapping["test-exclusions.json"]["jobs"], ["check-app-lamp", "tests-app-lamp"])
        self.assertEqual(git(repository, "diff", "--cached", "--name-only"), "")
        app_test_capabilities.check_app(fixture.seeddesk, directory)
        after = fixture.state(repository)
        self.assertEqual(asset_repository.declare_tests(fixture.seeddesk, directory, checking=False)[0], 0)
        self.assertEqual(fixture.state(repository), after)
        for attribute in ('#[ignore]', '#[ignore = "needs a device"]'):
            write_files(directory, {"main.rs": source.replace('#[ignore = "manual diagnostic; run by hand"]', attribute)})
            invalid = fixture.state(repository)
            status, lines = asset_repository.declare_tests(fixture.seeddesk, directory, checking=False)
            self.assertEqual(status, 1, lines)
            self.assertEqual(fixture.state(repository), invalid)

    def test_stopwatch_ignored_test_contract_survives_move_out(self) -> None:
        fixture = Fixture(self)
        shutil.copytree(ROOT / "apps/stopwatch", fixture.seeddesk / "apps/stopwatch",
                        ignore=shutil.ignore_patterns("target"))
        inventory = read_json(ROOT / "config/test-exclusions.json")
        inventory = {"schema": 1, **{key: [entry for entry in inventory.get(key, ())
                                         if entry["path"].startswith("apps/stopwatch/")]
                                    for key in ("rust_ignored", "rust_helpers")}}
        self.assertTrue(inventory["rust_ignored"])
        commit(fixture.seeddesk, {
            "TestJobDefinitions.json": json.dumps(definitions_with_app_tests()),
            "config/test-exclusions.json": json.dumps(inventory),
            "config/test-capabilities.json": json.dumps({"schema": 1, "capabilities": {"fixture-device": "A device"}, "skips": []}),
            "config/tjm.json": json.dumps({"test-exclusions.json": {"jobs": ["tests-root"]},
                                          "test-capabilities.json": {"jobs": ["tests-root"]}}),
        })
        repository = fixture.repository()
        # The sparse fixture has none of Stopwatch's shared crate fleet. This
        # test runs the real move and participation check, independently of those
        # unrelated build/interface checks covered by the model fixtures below.
        with mock.patch.object(asset_repository, "tree_problems", return_value=[]):
            status, output, errors = fixture.move(repository, app="stopwatch")
        self.assertEqual(status, 0, errors)
        self.assertIn("test participation declarations move", output)
        app_test_capabilities.check_app(fixture.seeddesk, repository / "stopwatch")
        local = read_json(repository / "stopwatch/test-exclusions.json")
        self.assertEqual(local["rust_ignored"], [{**entry, "path": entry["path"].removeprefix("apps/stopwatch/")}
                                                 for entry in inventory["rust_ignored"]])
        self.assertEqual(read_json(fixture.seeddesk / "config/test-exclusions.json")["rust_ignored"], [])
        mapping = read_json(repository / "stopwatch/tjm.json")
        self.assertIn("check-app-stopwatch", mapping["test-exclusions.json"]["jobs"])
        self.assertIn("tests-app-stopwatch", mapping["test-exclusions.json"]["jobs"])
        self.assertIn("config/test-exclusions.json", git(fixture.seeddesk, "diff", "--cached", "--name-only"))

    def test_migration_moves_skip_probes_and_helpers_and_keeps_other_owners(self) -> None:
        entry = {"runner": "rust", "package": "lamp", "target": "lib:lamp", "test": "tests::draws",
                 "capability": "fixture-device", "reason": "Requires the test device"}
        other = {**entry, "package": "other", "capability": "other-device"}
        helper = {"path": "apps/lamp/src/lib.rs", "function": "child", "reason": "parent-launched helper checked by the parent"}
        document = {"schema": 1, "capabilities": {"fixture-device": "A device", "other-device": "Another device"},
                    "skips": [entry, other], "probes": {"fixture-device": {"kind": "kvm"}, "other-device": {"kind": "user-xattrs"}}}
        contents = {"Cargo.toml": b'[package]\nname="lamp"\nversion="0.1.0"\n',
                    "seeddesk-app.toml": b'id="lamp"\n', "tjm.json": b'{}',
                    "src/lib.rs": b'#[cfg(test)] mod tests { #[test] fn draws() {} fn child() { if missing() { return; } } }'}
        tree = app_test_capabilities.AppTree({
            "config/test-capabilities.json": json.dumps(document).encode(),
            "config/test-exclusions.json": json.dumps({"schema": 1, "rust_ignored": [], "rust_helpers": [helper]}).encode(),
            **{"apps/lamp/" + path: data for path, data in contents.items()},
        })
        updates, central = asset_repository.participation_updates(tree, "lamp", contents, iter(["tests-app-lamp"]))
        local = json.loads(updates["test-capabilities.json"])
        self.assertEqual(local["skips"], [entry])
        self.assertEqual(local["probes"], {"fixture-device": {"kind": "kvm"}})
        remaining = json.loads(central["config/test-capabilities.json"])
        self.assertEqual(remaining["skips"], [other])
        self.assertEqual(remaining["probes"], {"other-device": {"kind": "user-xattrs"}})
        self.assertEqual(remaining["capabilities"], document["capabilities"])
        self.assertEqual(json.loads(updates["test-exclusions.json"])["rust_helpers"], [{**helper, "path": "src/lib.rs"}])
        self.assertEqual(json.loads(central["config/test-exclusions.json"])["rust_helpers"], [])
        self.assertEqual(json.loads(updates["tjm.json"])["test-capabilities.json"]["jobs"], ["check-app-lamp", "tests-app-lamp"])
        self.assertEqual(json.loads(updates["tjm.json"])["test-exclusions.json"]["jobs"], ["check-app-lamp", "tests-app-lamp"])
        shared = {**document, "skips": [entry, {**other, "capability": "fixture-device"}]}
        tree.contents["config/test-capabilities.json"] = json.dumps(shared).encode()
        contents["test-capabilities.json"] = json.dumps({"schema": 1, "skips": [entry]}).encode()
        updates, central = asset_repository.participation_updates(tree, "lamp", contents, ["tests-app-lamp"])
        self.assertEqual(json.loads(updates["test-capabilities.json"])["skips"], [entry])
        self.assertEqual(json.loads(central["config/test-capabilities.json"])["probes"], document["probes"])

    def test_an_app_moves_into_a_repository_with_no_commit_and_the_two_commits_complete_it(self) -> None:
        fixture = Fixture(self)
        write_files(fixture.seeddesk, {"apps/lamp/target/lamp": "built\n"})
        repository = fixture.repository()

        status, output, errors = fixture.move(repository)

        self.assertEqual(status, 0, errors)
        for path in ("seeddesk-app.toml", "TestJobDefinitions.json", "main.rs", "run.sh", "tjm.json"):
            committed = subprocess.run(["git", "-C", os.fspath(fixture.seeddesk), "show",
                                        f"{fixture.base}:apps/lamp/{path}"], capture_output=True, check=True)
            self.assertEqual((repository / "lamp" / path).read_bytes(), committed.stdout)
        self.assertTrue((repository / "lamp/run.sh").stat().st_mode & stat.S_IXUSR)
        self.assertFalse((repository / "lamp/main.rs").stat().st_mode & stat.S_IXUSR)
        self.assertEqual((repository / ".gitignore").read_text(), "target/\n")
        settings = app_location.parse_settings((repository / app_location.REPOSITORY_SETTINGS).read_bytes())
        self.assertTrue(settings.permissive_licenses)
        self.assertTrue(settings.dependency_policy)
        self.assertIn("Asset Repositories", (repository / "README.md").read_text())
        self.assertEqual(read_json(repository / "tjm.json"), {
            ".gitignore": {"jobs": []},
            "README.md": {"jobs": []},
            "seeddesk-app-repository.toml": {"jobs": ["check-app-lamp", "osv-app-lamp"]},
        })
        # Staged in both, and what Git ignored in the old directory is gone
        # with it, so no tool takes `apps/lamp/` for an app any more.
        self.assertEqual(git(repository, "diff", "--cached", "--name-only").splitlines(), [
            ".gitignore", "README.md", "lamp/TestJobDefinitions.json", "lamp/main.rs", "lamp/run.sh",
            "lamp/seeddesk-app.toml", "lamp/tjm.json", "seeddesk-app-repository.toml", "tjm.json"])
        self.assertEqual(git(fixture.seeddesk, "diff", "--cached", "--name-status").splitlines(), [
            "D\tapps/lamp/TestJobDefinitions.json", "D\tapps/lamp/main.rs", "D\tapps/lamp/run.sh",
            "D\tapps/lamp/seeddesk-app.toml", "D\tapps/lamp/tjm.json"])
        self.assertFalse((fixture.seeddesk / "apps/lamp").exists())
        self.assertIn("went with it: target", output)

        # The two commits it prints complete the move: the repository's names
        # the SeedDesk commit the app came from, SeedDesk's names no
        # repository, and together they leave both trees whole.
        commands = printed_commands(output)
        self.assertEqual([words[:4] for words in commands], [
            ["git", "-C", os.fspath(repository), "commit"],
            ["git", "-C", os.fspath(fixture.seeddesk), "commit"]])
        self.assertIn(fixture.base, " ".join(commands[0]))
        self.assertNotIn("our-apps", " ".join(commands[1][3:]))
        self.assertNotIn(os.fspath(repository), " ".join(commands[1][3:]))
        for words in commands:
            subprocess.run(words, check=True, capture_output=True)
        self.assertEqual(git(repository, "rev-list", "--count", "HEAD"), "1")
        self.assertIn(fixture.base, git(repository, "log", "-1", "--format=%B"))
        self.assertEqual(git(repository, "log", "-1", "--format=%s"), "Add Desk Lamp, moved out of SeedDesk")
        self.assertEqual(git(fixture.seeddesk, "ls-tree", "-r", "--name-only", "HEAD", "--", "apps"), "")
        self.assertEqual(git(repository, "status", "--porcelain"), "")
        self.assertEqual(git(fixture.seeddesk, "status", "--porcelain"), "")
        seeddesk = test_job_model.CommitTree(fixture.seeddesk, git(fixture.seeddesk, "rev-parse", "HEAD"))
        composed = test_job_model.with_repositories(fixture.seeddesk, seeddesk, repositories=(
            app_location.HostRepository("our-apps", repository, None),))
        snapshot = test_job_model.read_snapshot(composed)
        self.assertEqual(test_job_model.validate(snapshot), [])
        self.assertEqual(snapshot.definitions.source("check-app-lamp"),
                         "app-repositories/our-apps/lamp/TestJobDefinitions.json")
        self.assertEqual(test_job_model.validate(test_job_model.read_snapshot(seeddesk)), [])

    def test_check_reports_the_move_and_changes_nothing(self) -> None:
        fixture = Fixture(self)
        repository = fixture.repository()
        before = fixture.state(fixture.seeddesk), fixture.state(repository)
        # A chat's own shell is shown the host's list of repositories; the
        # move reads none of it, so a list no tool could use changes nothing.
        unusable = fixture.directory / "host.json"
        write_files(fixture.directory, {"host.json": "not a host input"})

        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(unusable)}):
            status, output, errors = fixture.move(repository, "--check")

        self.assertEqual(status, 0, errors)
        self.assertIn("would move apps/lamp/", output)
        self.assertIn(fixture.base[:12], output)
        self.assertEqual(len(printed_commands(output)), 2)
        self.assertEqual((fixture.state(fixture.seeddesk), fixture.state(repository)), before)

    def test_an_app_naming_a_root_job_outside_app_facing_jobs_is_refused_and_nothing_moves(self) -> None:
        fixture = Fixture(self, {"apps/lamp/tjm.json": json.dumps({
            "main.rs": {"jobs": ["check-app-lamp", "clippy-app-lamp", "tests-root"]},
            "run.sh": {"jobs": ["check-app-lamp", "tests-root"]},
            "seeddesk-app.toml": {"jobs": ["check-app-lamp", "app-catalog"]},
        })})
        repository = fixture.repository()
        before = fixture.state(fixture.seeddesk), fixture.state(repository)

        status, output, errors = fixture.move(repository)

        self.assertEqual(status, 1, output)
        self.assertIn("Change this in SeedDesk's apps/lamp/ and commit it", errors)
        # Said once for the entries of one `tjm.json`, in SeedDesk's paths,
        # which is where it is changed.
        self.assertIn("apps/lamp/tjm.json entries 'main.rs', 'run.sh' name SeedDesk's job 'tests-root'", errors)
        self.assertIn("app_facing_jobs", errors)
        self.assertNotIn("app-repositories/", errors)
        self.assertEqual((fixture.state(fixture.seeddesk), fixture.state(repository)), before)

    def test_an_app_depending_on_seeddesk_outside_its_interface_is_refused(self) -> None:
        manifest = (
            '[package]\nname = "lamp"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n\n'
            '[[bin]]\nname = "lamp"\npath = "main.rs"\n\n[dependencies]\n'
            'seeddesk-ui = { version = "*", registry = "seeddesk-app-api" }\n'
            'seeddesk-secret = { version = "*", registry = "seeddesk-app-api" }\n'
            'seeddesk-other = { path = "../../crates/seeddesk-other" }\n')
        crate = '[package]\nname = "{0}"\nversion = "0.1.0"\nedition = "2021"\n'
        fixture = Fixture(self, {
            "apps/lamp/Cargo.toml": manifest,
            "apps/lamp/tjm.json": json.dumps({
                "Cargo.toml": {"jobs": ["check-app-lamp", "clippy-app-lamp"]},
                "main.rs": {"jobs": ["check-app-lamp", "clippy-app-lamp"]},
                "run.sh": {"jobs": ["check-app-lamp"]},
                "seeddesk-app.toml": {"jobs": ["check-app-lamp", "app-catalog"]},
            }),
            **{f"crates/{name}/Cargo.toml": crate.format(name)
               for name in ("seeddesk-ui", "seeddesk-secret", "seeddesk-other")},
            **{f"crates/{name}/tjm.json": json.dumps({"Cargo.toml": {"jobs": ["tests-root"]}})
               for name in ("seeddesk-ui", "seeddesk-secret", "seeddesk-other")},
        })
        repository = fixture.repository()
        before = fixture.state(fixture.seeddesk), fixture.state(repository)

        status, output, errors = fixture.move(repository)

        self.assertEqual(status, 1, output)
        self.assertIn("apps/lamp/Cargo.toml depends on 'seeddesk-secret', which is not one of the SeedDesk "
                      "packages an app may depend on", errors)
        # The path leads elsewhere from the repository, but out of the app either way.
        self.assertRegex(errors, r"apps/lamp/Cargo\.toml depends on \S*crates/seeddesk-other by its path, which says "
                                 "where something outside the app lies")
        self.assertNotIn("'seeddesk-ui'", errors)
        self.assertEqual((fixture.state(fixture.seeddesk), fixture.state(repository)), before)

    def test_what_still_names_the_app_in_seeddesk_is_listed_for_seeddesks_commit(self) -> None:
        definitions = json.loads(json.dumps(DEFINITIONS))
        definitions["jobs"].append(job("tests-lamp-launch", depends_on=["build-app-lamp"]))
        definitions["groups"]["all"].append("tests-lamp-launch")
        fixture = Fixture(self, {
            "TestJobDefinitions.json": json.dumps(definitions),
            "tjm.json": json.dumps({".gitignore": {"jobs": []}, "README": {"jobs": []},
                                    "catalog.py": {"jobs": ["app-catalog"]},
                                    "root.py": {"jobs": ["tests-root", "tests-lamp-launch"]}}),
            "README": "SeedDesk. Try `make -C apps/lamp unit`; seeddesk-app-lamp is its executable.\n",
            "tests/vm/vm_acceptance/registry.py": REGISTRY.replace('("launched",)', '("lamp",)'),
        })
        repository = fixture.repository()

        status, output, errors = fixture.move(repository)

        # SeedDesk's side is SeedDesk's own commit to change, so the app moves.
        self.assertEqual(status, 0, errors)
        self.assertIn("Without lamp, SeedDesk's own checks would still say this", output)
        self.assertIn("job 'tests-lamp-launch' depends on 'build-app-lamp', a job of app lamp in asset repository "
                      "our-apps", output)
        self.assertIn("VM case full/launch launches lamp", output)
        self.assertIn("README:1:SeedDesk. Try `make -C apps/lamp unit`", output)
        # The runtime reaches the app's payload through a group the app
        # joined, which is the app's own choice and nothing to change.
        self.assertNotIn("build-runtime", output)
        self.assertIn("once it also changes everything above that still names the app", output)

    def test_a_repository_that_holds_apps_keeps_its_root_files_and_its_settings_entry_gains_the_app(self) -> None:
        fixture = Fixture(self)
        clock = {path.replace("apps/lamp/", "clock/"): text.replace("lamp", "clock").replace("Desk Lamp", "Clock")
                 for path, text in lamp().items()}
        root = {
            # It ignores what is about to arrive, which was tracked in SeedDesk
            # and is tracked here all the same.
            ".gitignore": "target/\n/lamp/\n",
            "README.md": "Our apps.\n",
            "seeddesk-app-repository.toml": "dependency_policy = false\n",
            "tjm.json": json.dumps({".gitignore": {"jobs": []}, "README.md": {"jobs": []},
                                    "seeddesk-app-repository.toml": {"jobs": ["check-app-clock", "osv-app-clock"]}}),
        }
        repository = fixture.repository(files={**clock, **root})
        (repository / "clock/run.sh").chmod(0o755)
        commit(repository, message="executable")

        status, output, errors = fixture.move(repository)

        self.assertEqual(status, 0, errors)
        self.assertNotIn("root files too", output)
        self.assertIn("names the app's own checks in its entry for seeddesk-app-repository.toml", output)
        for path in (".gitignore", "README.md", "seeddesk-app-repository.toml"):
            self.assertEqual((repository / path).read_text(), root[path])
        self.assertEqual(read_json(repository / "tjm.json")["seeddesk-app-repository.toml"],
                         {"jobs": ["check-app-clock", "osv-app-clock", "check-app-lamp", "osv-app-lamp"]})
        self.assertEqual(git(repository, "diff", "--cached", "--name-only").splitlines(), [
            "lamp/TestJobDefinitions.json", "lamp/main.rs", "lamp/run.sh", "lamp/seeddesk-app.toml",
            "lamp/tjm.json", "tjm.json"])

    def test_uncommitted_work_a_second_app_and_seeddesk_itself_are_refused(self) -> None:
        cases = {
            "the app's directory holds uncommitted work": (
                lambda fixture, repository: write_files(fixture.seeddesk, {"apps/lamp/main.rs": "fn main() { }\n"}),
                1, "apps/lamp/ holds uncommitted changes (apps/lamp/main.rs)"),
            "the app's directory holds an untracked file": (
                lambda fixture, repository: write_files(fixture.seeddesk, {"apps/lamp/notes.txt": "x\n"}),
                1, "apps/lamp/ holds uncommitted changes (apps/lamp/notes.txt)"),
            "the repository holds uncommitted work": (
                lambda fixture, repository: write_files(repository, {"draft.txt": "x\n"}),
                1, "holds uncommitted changes; commit or discard them first, so that its commit holds the move"),
            "the repository has an app of that identifier": (
                lambda fixture, repository: commit(repository, {"lamp/seeddesk-app.toml": ""}),
                1, "the repository cannot take a second app lamp"),
        }
        for label, (prepare, expected, sentence) in cases.items():
            with self.subTest(label):
                fixture = Fixture(self)
                repository = fixture.repository()
                prepare(fixture, repository)
                before = fixture.state(fixture.seeddesk), fixture.state(repository)
                status, output, errors = fixture.move(repository)
                self.assertEqual(status, expected, output)
                self.assertIn(sentence, errors)
                self.assertEqual((fixture.state(fixture.seeddesk), fixture.state(repository)), before)

        fixture = Fixture(self)
        worktree = add_worktree(fixture.seeddesk, fixture.directory / "second-seeddesk", detach=True)
        repository = fixture.repository()
        (repository / "sub").mkdir()
        for target, app_name, sentence in (
            (fixture.seeddesk, "lamp", "is a checkout of SeedDesk itself"),
            (worktree, "lamp", "is a checkout of SeedDesk itself"),
            (repository / "sub", "lamp", "is not the top of a Git checkout"),
            (repository, "desk", "has no app desk"),
        ):
            status, _output, errors = fixture.move(target, app=app_name)
            self.assertEqual(status, 2)
            self.assertIn(sentence, errors)

    def test_an_app_holding_a_symbolic_link_is_refused(self) -> None:
        fixture = Fixture(self)
        (fixture.seeddesk / "apps/lamp/link").symlink_to("main.rs")
        commit(fixture.seeddesk, message="link")
        repository = fixture.repository()

        status, output, errors = fixture.move(repository)

        self.assertEqual(status, 1, output)
        self.assertIn("apps/lamp/link is not a regular file", errors)
        self.assertEqual(fixture.state(repository)[1], "")
