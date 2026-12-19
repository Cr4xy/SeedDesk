"""Tests scripts/repository_compatibility.py against SDScheduler first-build records across gate,
flake-gate, gate-info, tree-check, and fleet gallery. Uses temp Git repos (main=canonical, chat=chat
branch, un-opened asset repo) through the real runner.
"""

from __future__ import annotations

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest import mock

TESTS = Path(__file__).resolve().parent
if os.fspath(TESTS) not in sys.path:
    sys.path.insert(0, os.fspath(TESTS))
from repo_test_support import (  # noqa: E402
    add_worktree, commit_all, init_git_repo, read_json, temp_dir, write_files,
    write_host_repositories, write_json,
)
import app_location  # noqa: E402
import atomic_file  # noqa: E402
import flake_gate  # noqa: E402
from process_scope import cancellation_scope  # noqa: E402
import repository_compatibility  # noqa: E402
import style_gallery  # noqa: E402
import test_job_gate  # noqa: E402
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
from pool_host_stand_in import OfflineSDScheduler, fixture_host_requirements  # noqa: E402
import test_jobs  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from test_test_job_gate import GateTestCase, git, job, record  # noqa: E402

COMMONS = "crates/apps/fixture-commons"
LOCALE = "crates/fixture-locale"
DESKTOP = "crates/fixture-desktop"
DEFINITIONS = {
    "groups": {}, "hub_files": [],
    "app_api_crates": ["fixture-commons"],
    "app_job_slots": {"check-app-": "check-shared"},
    "app_facing_jobs": ["check-shared"],
    "jobs": [job("check-before", record("check-before")),
             job("check-shared", record("check-shared"), depends_on=["check-before"])],
}
BASE_FILES = {
    ".gitignore": "/.artifacts/\n/target/\n/app-repositories/\n",
    "TestJobDefinitions.json": json.dumps(DEFINITIONS, indent=1) + "\n",
    "tjm.json": json.dumps({".gitignore": {"jobs": []}, "a.txt": {"jobs": ["check-before"]}}),
    "config/host-requirements.json": fixture_host_requirements(),
    "config/tjm.json": json.dumps({"host-requirements.json": {"jobs": []}}),
    "a.txt": "a\n",
    # The crate apps are offered, which reaches the locale crate by path.
    f"{COMMONS}/Cargo.toml": ('[package]\nname = "fixture-commons"\nversion = "0.1.0"\n\n[dependencies]\n'
                              'fixture-locale = { path = "../../fixture-locale" }\n'),
    f"{COMMONS}/src/lib.rs": "pub fn shared() {}\n",
    f"{COMMONS}/tjm.json": json.dumps({"Cargo.toml": {"jobs": ["check-shared"]}}),
    f"{COMMONS}/src/tjm.json": json.dumps({"lib.rs": {"jobs": ["check-shared"]}}),
    f"{LOCALE}/Cargo.toml": '[package]\nname = "fixture-locale"\nversion = "0.1.0"\n',
    f"{LOCALE}/src/lib.rs": "pub fn locale() {}\n",
    f"{LOCALE}/tjm.json": json.dumps({"Cargo.toml": {"jobs": ["check-shared"]}}),
    f"{LOCALE}/src/tjm.json": json.dumps({"lib.rs": {"jobs": ["check-shared"]}}),
    # A crate no app reaches.
    f"{DESKTOP}/Cargo.toml": '[package]\nname = "fixture-desktop"\nversion = "0.1.0"\n',
    f"{DESKTOP}/tjm.json": json.dumps({"Cargo.toml": {"jobs": ["check-before"]}}),
}
NEEDS = "needs a newer SeedDesk than this commit"
MAY_NEED = "may need a newer SeedDesk than this commit"


class CompatibilityTestCase(GateTestCase):
    def fixture(self, canonical: dict[str, str], *, check: str = "true",
                clone_files: dict[str, str] | None = None,
                base_files: dict[str, str] | None = None) -> SimpleNamespace:

        root = self.directory / "seeddesk"
        init_git_repo(root, user_name="Compatibility")
        write_files(root, {**BASE_FILES, **(base_files or {})})
        base = commit_all(root, "base")
        write_files(root, canonical)
        canonical_commit = commit_all(root, "canonical")
        git(root, "switch", "-q", "-c", "chat", base)
        # A changed dependency definition makes the app's check pending.
        changed = json.loads(json.dumps(DEFINITIONS))
        changed["jobs"][1]["command"] += "; true"
        write_files(root, {"TestJobDefinitions.json": json.dumps(changed, indent=1) + "\n", "a.txt": "chat\n"})
        head = commit_all(root, "the chat's work")

        clone = self.directory / "clone"
        init_git_repo(clone, user_name="Compatibility")
        write_files(clone, {
            "tjm.json": "{}", "lamp/seeddesk-app.toml": "",
            "lamp/TestJobDefinitions.json": json.dumps({"jobs": [
                job("check-app-lamp", f"{check} && {record('check-app-lamp')}", depends_on=["check-shared"])]}),
            "lamp/tjm.json": json.dumps({"seeddesk-app.toml": {"jobs": ["check-app-lamp"]}}),
            **(clone_files or {}),
        })
        repository_commit = commit_all(clone, "landed")
        host_input = write_host_repositories(
            self.directory / "repositories.json", [("fixture", clone, repository_commit)])
        workspace = self.directory / "workspace"
        workspace.mkdir()
        return SimpleNamespace(root=root, base=base, canonical=canonical_commit, head=head, clone=clone,
                               commit=repository_commit, environment={
                                   STORE_ENVIRONMENT: os.fspath(self.store_directory),
                                   "SEEDDESK_MUTATOR_WORKTREE": os.fspath(root),
                                   "SEEDDESK_MUTATOR_BASE_OID": base,
                                   "SEEDDESK_MUTATOR_BASE_BRANCH": "main",
                                   test_job_gate.WORKSPACE_ENVIRONMENT: os.fspath(workspace),
                                   app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)})

    def built(self, fixture: SimpleNamespace, seeddesk: str) -> None:

        self.assertTrue(OfflineSDScheduler(self.store_directory).run("proofs", "record-first-build", document={
            "seeddesk": seeddesk, "repository": "fixture", "commit": fixture.commit})["recorded"])

    def run_gate(self, fixture: SimpleNamespace) -> tuple[int, list[str]]:
        lines: list[str] = []
        with mock.patch.dict(os.environ, fixture.environment), cancellation_scope():
            status = test_job_gate.run(fixture.root, hand_over=None, full_repository=False, say=lines.append)
        return status, lines

    def gate_info(self, fixture: SimpleNamespace, output_format: str = "human") -> str:
        output = io.StringIO()
        with mock.patch.dict(os.environ, fixture.environment), \
                mock.patch.object(test_jobs, "pending_estimate", return_value=(None, [], None, [])), \
                redirect_stdout(output):
            self.assertEqual(test_jobs.pending(fixture.root, output_format), 0, output.getvalue())
        return output.getvalue()

    def compatibility(self, fixture: SimpleNamespace) -> list[dict]:
        return json.loads(self.gate_info(fixture, "json"))["app_repository_compatibility"]

    def tree_check(self, fixture: SimpleNamespace) -> tuple[int, str]:
        """Runs make tree-check on the fixture's jobs and mappings while stubbing whole-tree
        inventory checks (formatting, VM registry, unused deps) omitted from small fixtures.
        """

        output = io.StringIO()
        with mock.patch.dict(os.environ, fixture.environment), \
                mock.patch.object(test_jobs, "inventory_problems", return_value=[]), \
                mock.patch.object(test_jobs, "unused_dependency_problems", return_value=[]), \
                redirect_stdout(output):
            status = test_jobs.check(fixture.root)
        return status, output.getvalue()


class GateTests(CompatibilityTestCase):
    def test_the_gate_says_before_it_queues_and_again_under_the_failure_that_canonical_is_the_repair(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"]
                                + 'fixture-desktop = { path = "../../fixture-desktop" }\n'}, check="false")
        self.built(fixture, fixture.canonical)
        status, lines = self.run_gate(fixture)
        self.assertEqual(status, 1, lines)
        opening = [index for index, line in enumerate(lines) if NEEDS in line and "Merge canonical before" in line]
        failure = next(index for index, line in enumerate(lines) if line.startswith("FAILED: check-app-lamp"))
        self.assertEqual(len(opening), 1, lines)
        self.assertLess(opening[0], failure, lines)
        said = lines[opening[0]]
        self.assertTrue(said.startswith(f"Asset repository fixture at {fixture.commit[:12]} {NEEDS}: SeedDesk's "
                                        f"builder of repository apps first built it whole against SeedDesk "
                                        f"{fixture.canonical[:12]}, which this commit does not contain, and canonical "
                                        f"changed the manifest of fixture-commons since {fixture.base[:12]}"), said)
        self.assertTrue(said.endswith(f"git merge {fixture.canonical}"), said)
        repeated = [line for line in lines[failure:] if NEEDS in line]
        self.assertEqual(len(repeated), 1, lines)
        self.assertIn(f"Merge canonical (git merge {fixture.canonical}) and run the check again", repeated[0])

    def test_a_clone_first_built_against_an_ancestor_of_head_gets_no_line(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"},
                               check="false")
        self.built(fixture, fixture.base)
        status, lines = self.run_gate(fixture)
        self.assertEqual(status, 1, lines)
        self.assertTrue(any(line.startswith("FAILED: check-app-lamp") for line in lines), lines)
        self.assertFalse(any(NEEDS in line or MAY_NEED in line for line in lines), lines)

    def test_a_clone_no_build_is_recorded_for_gets_no_line(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"},
                               check="false")
        status, lines = self.run_gate(fixture)
        self.assertEqual(status, 1, lines)
        self.assertFalse(any(NEEDS in line or MAY_NEED in line for line in lines), lines)

    def test_a_new_public_function_warns_in_gate_info_and_before_pool_admission_until_merged(self) -> None:
        fixture = self.fixture({f"{COMMONS}/src/lib.rs": "pub fn shared() {}\npub fn gained() {}\n"}, check="false")
        self.built(fixture, fixture.canonical)
        # This is precisely the source-only case: the manifest is unchanged.
        self.assertEqual(git(fixture.root, "diff", fixture.base, fixture.canonical, "--", f"{COMMONS}/Cargo.toml"), "")
        human = self.gate_info(fixture)
        said = next(line for line in human.splitlines() if NEEDS in line)
        self.assertIn(f"git merge {fixture.canonical}", said)
        finding = self.compatibility(fixture)[0]
        self.assertEqual(finding["manifests"], [])
        self.assertEqual(finding["packages"], ["fixture-commons"])
        self.assertTrue(finding["before_gate"])
        self.assertEqual(finding["text"], said)
        real_submit = sds.submit

        def submitted(*args, **kwargs):
            self.assertIn(said, recorded_lines)
            return real_submit(*args, **kwargs)

        recorded_lines: list[str] = []
        with mock.patch.dict(os.environ, fixture.environment), cancellation_scope(), \
                mock.patch.object(sds, "submit", side_effect=submitted):
            status = test_job_gate.run(fixture.root, hand_over=None, full_repository=False, say=recorded_lines.append)
        lines = recorded_lines
        self.assertEqual(status, 1, lines)
        failure = next(index for index, line in enumerate(lines) if line.startswith("FAILED: check-app-lamp"))
        under = [line for line in lines[failure:] if NEEDS in line]
        self.assertEqual(len(under), 1, lines)
        self.assertIn("canonical changed app-facing packages fixture-commons since", under[0])
        self.assertIn(f"git merge {fixture.canonical}", under[0])

        git(fixture.root, "merge", "--no-edit", fixture.canonical)
        self.assertNotIn(NEEDS, self.gate_info(fixture))
        self.assertEqual(self.compatibility(fixture), [])
        status, lines = self.run_gate(fixture)
        self.assertEqual(status, 1, lines)
        self.assertFalse(any(NEEDS in line or MAY_NEED in line for line in lines), lines)

    def test_a_passing_gate_still_says_it_before_it_queues(self) -> None:
        # The warning is advice: the gate runs every pending job as ever.
        fixture = self.fixture({f"{LOCALE}/Cargo.toml": BASE_FILES[f"{LOCALE}/Cargo.toml"] + "# moved\n"})
        self.built(fixture, fixture.canonical)
        status, lines = self.run_gate(fixture)
        self.assertEqual(status, 0, lines)
        self.assertIn("check-app-lamp", self.ran())
        said = [line for line in lines if NEEDS in line]
        self.assertEqual(len(said), 1, lines)
        # The locale crate is app-facing because the offered crate reaches it.
        self.assertIn("the manifest of fixture-locale since", said[0])


class GateInfoTests(CompatibilityTestCase):
    def test_source_changes_in_a_transitive_path_package_warn(self) -> None:
        fixture = self.fixture({f"{LOCALE}/src/lib.rs": "pub fn locale() {}\npub fn gained() {}\n"})
        self.built(fixture, fixture.canonical)
        human = self.gate_info(fixture)
        self.assertIn(NEEDS, human)
        self.assertIn("app-facing packages fixture-locale", human)
        self.assertIn(f"git merge {fixture.canonical}", human)

    def test_a_new_transitive_path_package_warns_about_lockfile_symptoms(self) -> None:
        engine = "crates/fixture-engine"
        fixture = self.fixture({
            f"{LOCALE}/Cargo.toml": BASE_FILES[f"{LOCALE}/Cargo.toml"] +
            '\n[dependencies]\nfixture-engine = { path = "../fixture-engine" }\n',
            f"{engine}/Cargo.toml": '[package]\nname = "fixture-engine"\nversion = "0.1.0"\n',
            f"{engine}/src/lib.rs": "pub fn gained() {}\n",
        })
        self.built(fixture, fixture.canonical)
        finding = self.compatibility(fixture)[0]
        self.assertEqual(finding["packages"], ["fixture-engine", "fixture-locale"])
        self.assertEqual(finding["manifests"], ["fixture-engine", "fixture-locale"])
        self.assertTrue(finding["before_gate"])
        self.assertIn("Cargo.lock not matching its manifests in an osv check", finding["text"])
        self.assertIn("--locked", finding["text"])
        self.assertIn(f"git merge {fixture.canonical}", finding["text"])

    def test_a_transitive_manifest_feature_removal_warns(self) -> None:
        fixture = self.fixture({f"{LOCALE}/Cargo.toml": BASE_FILES[f"{LOCALE}/Cargo.toml"] +
                                '\n[dependencies]\ntracing-subscriber = "0.3"\n'},
                               base_files={f"{LOCALE}/Cargo.toml": BASE_FILES[f"{LOCALE}/Cargo.toml"] +
                                           '\n[dependencies]\ntracing-subscriber = { version = "0.3", features = ["env-filter"] }\n'})
        self.built(fixture, fixture.canonical)
        finding = self.compatibility(fixture)[0]
        self.assertEqual(finding["manifests"], ["fixture-locale"])
        self.assertIn("--locked", finding["text"])
        self.assertIn(f"git merge {fixture.canonical}", finding["text"])

    def test_gate_info_says_what_the_gate_would_and_names_the_commit_to_merge(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"})
        self.built(fixture, fixture.canonical)
        human = self.gate_info(fixture)
        said = [line for line in human.splitlines() if NEEDS in line]
        self.assertEqual(len(said), 1, human)
        self.assertTrue(said[0].endswith(f"Merge canonical before gating: git merge {fixture.canonical}"), human)
        self.assertEqual(self.compatibility(fixture), [{
            "repository": "fixture", "commit": fixture.commit, "built_against": fixture.canonical,
            "shared": fixture.base, "merge": fixture.canonical, "manifests": ["fixture-commons"],
            "packages": ["fixture-commons"], "before_gate": True, "text": said[0]}])

    def test_gate_info_says_nothing_of_a_crate_no_app_reaches(self) -> None:
        fixture = self.fixture({f"{DESKTOP}/Cargo.toml": BASE_FILES[f"{DESKTOP}/Cargo.toml"] + "# moved\n"})
        self.built(fixture, fixture.canonical)
        self.assertNotIn(NEEDS, self.gate_info(fixture))
        self.assertEqual(self.compatibility(fixture), [])

    def test_gate_info_says_nothing_of_a_clone_it_built_against_head_itself(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"})
        self.built(fixture, fixture.head)
        self.assertNotIn(NEEDS, self.gate_info(fixture))


class DiagnosticTests(CompatibilityTestCase):
    def source_fixture(self) -> SimpleNamespace:
        fixture = self.fixture({f"{COMMONS}/src/lib.rs": "pub fn shared() {}\npub fn gained() {}\n"})
        self.built(fixture, fixture.canonical)
        return fixture

    def _assert_gallery_advises(self, argv: list[str], expected: str, *, expect_app_none: bool = False) -> None:
        fixture = self.source_fixture()
        output = io.StringIO()

        class DrawingReached(Exception):
            pass

        def render(*args, app=None, **kwargs):
            if expect_app_none:
                self.assertIsNone(app)
            self.assertIn(NEEDS, output.getvalue())
            self.assertIn(expected.format(canonical=fixture.canonical), output.getvalue())
            raise DrawingReached

        with mock.patch.dict(os.environ, fixture.environment), \
                mock.patch.object(style_gallery, "ROOT", fixture.root), \
                mock.patch.object(sys, "argv", argv), \
                mock.patch.object(style_gallery, "render", side_effect=render), redirect_stdout(output):
            with self.assertRaises(DrawingReached):
                style_gallery.main()

    def test_gallery_advises_before_drawing_repositories_area(self) -> None:
        self._assert_gallery_advises(
            ["style_gallery.py", "--area", "repositories"],
            "before running this diagnostic: git merge {canonical}",
        )

    def test_flake_gate_warns_for_a_clone_reached_by_a_selected_test_before_scheduler_submission(self) -> None:
        fixture = self.fixture({f"{COMMONS}/src/lib.rs": "pub fn shared() {}\npub fn gained() {}\n"},
                               clone_files={"lamp/tjm.json": json.dumps({"seeddesk-app.toml": {
                                   "jobs": ["check-app-lamp", "check-shared"]}})})
        self.built(fixture, fixture.canonical)
        definitions = read_json(fixture.root / "TestJobDefinitions.json")
        definitions["jobs"][1]["kind"] = "tests"
        write_files(fixture.root, {
            "TestJobDefinitions.json": json.dumps(definitions),
            "tjm.json": json.dumps({".gitignore": {"jobs": []},
                                    "a.txt": {"jobs": ["check-shared"], "flake": True}}),
        })
        commit_all(fixture.root, "change a flagged test reaching the clone")
        lines = []

        class SubmissionReached(Exception):
            pass

        def submit(*args, **kwargs):
            lines.append("fixture scheduler submitted")
            raise SubmissionReached

        output = io.StringIO()
        with mock.patch.dict(os.environ, fixture.environment), \
                mock.patch.object(test_jobs, "inventory_problems", return_value=[]), \
                mock.patch.object(test_jobs, "unused_dependency_problems", return_value=[]), \
                mock.patch.object(sds, "submit", side_effect=submit), \
                redirect_stdout(output), cancellation_scope():
            try:
                flake_gate.run(fixture.root, lines.append)
            except SubmissionReached:
                pass
            else:
                self.fail(f"The Flake Gate did not reach scheduler submission: {lines}\n{output.getvalue()}")
        warning = next(line for line in lines if NEEDS in line)
        self.assertIn(f"git merge {fixture.canonical}", warning)
        self.assertLess(lines.index(warning), lines.index("fixture scheduler submitted"))

    def test_focused_gallery_advises_before_drawing_any_area(self) -> None:
        self._assert_gallery_advises(["style_gallery.py"], "git merge {canonical}", expect_app_none=True)

    def test_a_gallery_without_repository_apps_does_not_assess_clones(self) -> None:
        class DrawingReached(Exception):
            pass

        with mock.patch.object(sys, "argv", ["style_gallery.py", "--area", "widgets"]), \
                mock.patch.object(style_gallery, "render", side_effect=DrawingReached), \
                mock.patch.object(repository_compatibility, "diagnostic_findings") as assess:
            with self.assertRaises(DrawingReached):
                style_gallery.main()
        assess.assert_not_called()

    def test_diagnostics_do_not_warn_for_opened_repositories_or_without_build_evidence(self) -> None:
        fixture = self.source_fixture()
        with mock.patch.dict(os.environ, fixture.environment):
            self.assertEqual(list(repository_compatibility.diagnostic_findings(fixture.root)), ["fixture"])
            workspace = Path(fixture.environment[test_job_gate.WORKSPACE_ENVIRONMENT])
            add_worktree(fixture.clone, workspace / "fixture", start_point=fixture.commit, detach=True)
            self.assertEqual(repository_compatibility.diagnostic_findings(fixture.root), {})
            git(fixture.clone, "worktree", "remove", os.fspath(workspace / "fixture"))
            with mock.patch.dict(os.environ, {STORE_ENVIRONMENT: os.fspath(self.directory / "empty-store")}):
                self.assertEqual(repository_compatibility.diagnostic_findings(fixture.root), {})
            with mock.patch.dict(os.environ, {test_job_gate.WORKSPACE_ENVIRONMENT: ""}):
                self.assertEqual(repository_compatibility.diagnostic_findings(fixture.root), {})
            git(fixture.root, "merge", "--no-edit", fixture.canonical)
            self.assertEqual(repository_compatibility.diagnostic_findings(fixture.root), {})


class TjmCheckTests(CompatibilityTestCase):
    STALE = {"lamp/tjm.json": json.dumps({"seeddesk-app.toml": {"jobs": ["check-app-lamp", "check-retired"]}})}

    def test_problems_only_in_a_clone_the_chat_did_not_open_point_at_canonical_not_at_the_entries(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"},
                               clone_files=self.STALE)
        self.built(fixture, fixture.canonical)
        status, output = self.tree_check(fixture)
        self.assertEqual(status, test_jobs.CLONE_PROBLEMS_STATUS, output)
        self.assertIn("app-repositories/fixture/lamp/tjm.json", output)
        self.assertIn(f"Asset repository fixture at {fixture.commit[:12]} {NEEDS}", output)
        self.assertIn(f"Merge canonical (git merge {fixture.canonical}) and run the check again", output)
        self.assertIn("Every problem above lies in the clone of the asset repository fixture, which this chat did "
                      "not open and cannot change: no entry of its own repairs them.", output)

    def test_without_a_recorded_build_the_check_still_says_canonical_moved(self) -> None:
        fixture = self.fixture({"a.txt": "canonical\n"}, clone_files=self.STALE)
        status, output = self.tree_check(fixture)
        self.assertEqual(status, test_jobs.CLONE_PROBLEMS_STATUS, output)
        self.assertNotIn(NEEDS, output)
        self.assertIn(f"Canonical has moved since this commit's base, and that clone may stand at a commit made "
                      f"for the newer SeedDesk: merge canonical (git merge {fixture.canonical})", output)

    def test_a_problem_of_the_chats_own_keeps_the_ordinary_status(self) -> None:
        fixture = self.fixture({"a.txt": "canonical\n"}, clone_files=self.STALE)
        atomic_file.write_text(fixture.root / "b.txt", "no entry\n")
        status, output = self.tree_check(fixture)
        self.assertEqual(status, 1, output)
        self.assertIn("b.txt", output)
        self.assertNotIn("Every problem above lies in the clone", output)

    def test_outside_a_chat_nothing_is_said_of_clones(self) -> None:
        fixture = self.fixture({"a.txt": "canonical\n"}, clone_files=self.STALE)
        del fixture.environment[test_job_gate.WORKSPACE_ENVIRONMENT]
        status, output = self.tree_check(fixture)
        self.assertEqual(status, 1, output)
        self.assertNotIn("Every problem above lies in the clone", output)


class AssessTests(CompatibilityTestCase):
    def assess(self, fixture: SimpleNamespace, built_against: str, *, branch: str | None = "main"):
        environment = {} if branch is None else {"SEEDDESK_MUTATOR_BASE_BRANCH": branch}
        return repository_compatibility.assess(fixture.root, fixture.head, "fixture", fixture.commit,
                                               built_against, environment)

    def test_without_a_base_branch_the_commit_built_against_is_the_one_to_merge(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"})
        self.assertEqual(self.assess(fixture, fixture.canonical).merge, fixture.canonical)
        git(fixture.root, "switch", "-q", "main")
        later = commit_all(fixture.root, "canonical moved on")
        git(fixture.root, "switch", "-q", "chat")
        self.assertEqual(self.assess(fixture, fixture.canonical).merge, later)
        self.assertEqual(self.assess(fixture, fixture.canonical, branch=None).merge, fixture.canonical)

    def test_an_unknown_commit_and_an_unconfigured_store_say_nothing(self) -> None:
        fixture = self.fixture({f"{COMMONS}/Cargo.toml": BASE_FILES[f"{COMMONS}/Cargo.toml"] + "# moved\n"})
        self.assertIsNone(self.assess(fixture, None))
        with mock.patch.dict(os.environ):
            os.environ.pop(STORE_ENVIRONMENT, None)
            self.assertEqual(repository_compatibility.assess_repositories(
                fixture.root, fixture.head, {"fixture": fixture.commit}), {})
        OfflineSDScheduler(self.store_directory).run("proofs", "record-first-build", document={
            "seeddesk": "e" * 40, "repository": "fixture", "commit": fixture.commit})
        with mock.patch.dict(os.environ, {STORE_ENVIRONMENT: os.fspath(self.store_directory)}):
            self.assertEqual(repository_compatibility.assess_repositories(
                fixture.root, fixture.head, {"fixture": fixture.commit}), {})


class FirstBuildRecordTests(unittest.TestCase):
    """SDScheduler's record of the first SeedDesk commit a clone commit built against, read and written through
    the program this checkout builds, as the builder's host process records it."""

    def setUp(self) -> None:
        self.directory = temp_dir(self)
        self.store = OfflineSDScheduler(self.directory)

    def record(self, seeddesk: str, repository: str, commit: str) -> bool:
        return self.store.run("proofs", "record-first-build", document={
            "seeddesk": seeddesk, "repository": repository, "commit": commit})["recorded"]

    def first_build(self, repository: str, commit: str) -> dict | None:
        reply = self.store.run("proofs", "first-build", document={"repository": repository, "commit": commit})
        return reply["record"] if reply["recorded"] else None

    def test_the_first_record_of_a_repository_commit_stands(self) -> None:
        self.assertIsNone(self.first_build("apps", "a" * 40))
        self.assertTrue(self.record("b" * 40, "apps", "a" * 40))
        self.assertFalse(self.record("c" * 40, "apps", "a" * 40))
        self.assertEqual(self.first_build("apps", "a" * 40)["seeddesk"], "b" * 40)
        self.assertIsNone(self.first_build("other", "a" * 40))

    def test_a_record_that_names_another_commit_or_none_is_no_record(self) -> None:
        self.record("b" * 40, "apps", "a" * 40)
        [path] = (self.directory / "repository-builds").glob("*.json")
        document = read_json(path)
        for field, value in (("commit", "d" * 40), ("seeddesk", "not a commit"), ("schema", 2)):
            with self.subTest(field=field):
                write_json(path, {**document, field: value}, indent=None)
                self.assertIsNone(self.first_build("apps", "a" * 40))

    def test_only_full_commits_are_recorded(self) -> None:
        for seeddesk, commit in (("b" * 12, "a" * 40), ("b" * 40, "a" * 12)):
            with self.subTest(seeddesk=seeddesk, commit=commit), self.assertRaises(sds.SchedulerError):
                self.record(seeddesk, "apps", commit)
