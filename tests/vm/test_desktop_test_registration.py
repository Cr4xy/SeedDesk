"""Desktop registration is enforced by the actual build check and tree-check."""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file
import desktop_test_registration as registration
import test_job_rust


LISTING_EXECUTABLE = '''#!/usr/bin/python3
import json, sys
from pathlib import Path
if sys.argv[1:] != ["--list"]:
    raise SystemExit("registration attempted to execute a test")
for name in json.loads(Path(__file__).with_suffix(".json").read_text()):
    print(name + ": test")
'''


class DesktopRegistrationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.directory = self.root / registration.DIRECTORY
        self.directory.mkdir(parents=True)
        shutil.copyfile(ROOT / "rust-toolchain.toml", self.root / "rust-toolchain.toml")
        self.write_policy([("bin", "seeddesk-desktop", ["existing"])])

    def write_policy(self, normal=(), features=(), exceptions=()):
        for config, targets in (("no-default-features", normal), ("all-features", features)):
            atomic_file.write_text(self.root / registration.LISTS[config], "\n".join(
                '[[target]]\nkind = ' + json.dumps(kind) + '\nname = ' + json.dumps(name)
                + '\ntests = ' + json.dumps(tests) for kind, name, tests in targets))
        atomic_file.write_text(self.root / registration.EXEMPTIONS, "\n".join(
            '[[exception]]\n' + '\n'.join(key + ' = ' + json.dumps(value) for key, value in entry.items())
            for entry in exceptions))

    def exception(self, name, *, target="seeddesk-desktop", reason="Parent test supplies its fixture",
                  configurations=None):
        return dict(kind="bin", name=target, test=name, reason=reason,
                    configurations=list(registration.LISTS) if configurations is None else configurations)

    def record(self, targets, config="no-default-features", package="seeddesk-desktop"):
        directory = self.root / "target"
        directory.mkdir(exist_ok=True)
        entries = []
        for kind, name, tests in targets:
            executable = directory / name
            atomic_file.write_text(executable, LISTING_EXECUTABLE)
            executable.chmod(0o755)
            atomic_file.write_text(executable.with_suffix(".json"), json.dumps(tests))
            entries.append(dict(invocation=0, package=package, kind=kind, name=name,
                                manifest_path=os.fspath(self.directory.parent / "Cargo.toml"),
                                executable=os.fspath(executable)))
        document = dict(schema=test_job_rust.RECORD_SCHEMA, app=None, target_directory=os.fspath(directory),
                        invocations=[f"-p {package} --all-targets --{config}"],
                        library_paths=[], executables=entries)
        test_job_rust.write_record(self.root, "fixture", document)
        return document

    def check(self):
        # This is the exact command appended to both Desktop build jobs; the
        # prebuilt fixture record also represents restoration without Cargo.
        return subprocess.run([sys.executable, "-B", os.fspath(ROOT / "scripts/desktop_test_registration.py"),
                               "--root", os.fspath(self.root), "--record", "fixture"],
                              capture_output=True, text=True, check=False, timeout=30)

    def test_unregistered_executable_test_fails_naming_it_and_registration_passes(self):
        self.record([("bin", "seeddesk-desktop", ["existing", "new_test"])])
        refused = self.check()
        self.assertEqual(refused.returncode, 2, refused.stdout + refused.stderr)
        self.assertIn("bin:seeddesk-desktop under --no-default-features has unregistered tests", refused.stderr)
        self.assertIn("  new_test\n", refused.stderr)
        self.assertIn(registration.LISTS["no-default-features"], refused.stderr)
        self.write_policy([("bin", "seeddesk-desktop", ["existing", "new_test"])])
        accepted = self.check()
        self.assertEqual(accepted.returncode, 0, accepted.stdout + accepted.stderr)
        self.assertIn("registration checked for 2 tests in 1 targets", accepted.stdout)

    def test_feature_only_tests_and_intentional_dual_registration_are_checked(self):
        self.write_policy([("bin", "seeddesk-desktop", ["existing"])],
                          [("bin", "seeddesk-desktop", ["existing", "feature_only"])])
        self.record([("bin", "seeddesk-desktop", ["existing"])])
        self.assertEqual(self.check().returncode, 0)
        self.record([("bin", "seeddesk-desktop", ["existing", "feature_only"])], "all-features")
        self.assertEqual(self.check().returncode, 0)
        self.record([("bin", "seeddesk-desktop", ["existing", "feature_only", "new_feature"])], "all-features")
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("new_feature", refused.stderr)

    def test_library_records_check_their_own_assertions_and_refuse_new_ones(self):
        self.write_policy([("bin", "seeddesk-desktop", ["existing"]),
                           ("lib", "seeddesk_shell_paint", ["raster::existing"])])
        self.record([("lib", "seeddesk_shell_paint", ["raster::existing"])],
                    package="seeddesk-shell-paint")
        accepted = self.check()
        self.assertEqual(accepted.returncode, 0, accepted.stdout + accepted.stderr)
        self.record([("lib", "seeddesk_shell_paint", ["raster::existing", "raster::new"])],
                    package="seeddesk-shell-paint")
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("raster::new", refused.stderr)

    def test_a_selected_library_cannot_omit_its_registered_target(self):
        self.write_policy([("lib", "seeddesk_shell_paint", ["raster::existing"])])
        self.record([("lib", "other", ["unrelated"])], package="seeddesk-shell-paint")
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("no compiled target lib:seeddesk_shell_paint", refused.stderr)

    def test_exact_exemptions_do_not_hide_another_target_or_neighboring_test(self):
        self.write_policy([("bin", "seeddesk-desktop", ["existing"])],
                          exceptions=[self.exception("decoder_child")])
        self.record([("bin", "seeddesk-desktop", ["existing", "decoder_child"])])
        self.assertEqual(self.check().returncode, 0)
        for target, name in (("other", "decoder_child"), ("seeddesk-desktop", "decoder_child_extra")):
            with self.subTest(target=target, name=name):
                targets = [("bin", "seeddesk-desktop", ["existing", "decoder_child"])]
                if target == "other":
                    targets.append(("bin", target, [name]))
                else:
                    targets[0][2].append(name)
                self.record(targets)
                refused = self.check()
                self.assertEqual(refused.returncode, 2)
                self.assertIn(f"  {name}\n", refused.stderr)

    def test_an_exemption_applies_only_to_its_declared_configuration(self):
        self.write_policy([("bin", "seeddesk-desktop", ["existing"])],
                          exceptions=[self.exception("helper", configurations=["no-default-features"])])
        self.record([("bin", "seeddesk-desktop", ["existing", "helper"])])
        self.assertEqual(self.check().returncode, 0)
        self.record([("bin", "seeddesk-desktop", ["existing", "helper"])], "all-features")
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("under --all-features has unregistered tests", refused.stderr)
        self.assertIn("  helper\n", refused.stderr)

    def test_stale_registration_exception_and_target_fail(self):
        self.record([("bin", "seeddesk-desktop", ["existing"])])
        for normal, exceptions, detail in (
            ([("bin", "seeddesk-desktop", ["gone"])], [], "registers absent tests"),
            ([("bin", "gone", ["existing"])], [], "no compiled target bin:gone"),
            ([("bin", "seeddesk-desktop", ["existing"])], [self.exception("gone")], "stale exceptions"),
        ):
            with self.subTest(detail=detail):
                self.write_policy(normal, exceptions=exceptions)
                refused = self.check()
                self.assertEqual(refused.returncode, 2)
                self.assertIn(detail, refused.stderr)

    def test_exemptions_require_reviewable_reasons_exact_names_and_valid_configurations(self):
        cases = [(self.exception("helper", reason="  "), "nonempty reason"),
                 (self.exception("helper*"), "exact Rust test names"),
                 (self.exception("helper", configurations=["unknown"]), "supported configurations"),
                 (self.exception("helper", configurations=[{}]), "supported configurations"),
                 (self.exception("existing"), "both registered and exempt")]
        for exception, detail in cases:
            with self.subTest(detail=detail):
                self.write_policy([("bin", "seeddesk-desktop", ["existing"])], exceptions=[exception])
                with self.assertRaisesRegex(ValueError, detail):
                    registration.policy(lambda path: (self.root / path).read_bytes())
        self.write_policy(exceptions=[self.exception("helper"), self.exception("helper")])
        with self.assertRaisesRegex(ValueError, "duplicate exception"):
            registration.policy(lambda path: (self.root / path).read_bytes())

    def test_discovery_failure_and_empty_record_are_refusals(self):
        self.record([("bin", "seeddesk-desktop", ["existing"])])
        atomic_file.write_text(self.root / "target/seeddesk-desktop", '#!/bin/sh\nexit 9\n')
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("could not list its tests", refused.stderr)
        self.record([])
        refused = self.check()
        self.assertEqual(refused.returncode, 2)
        self.assertIn("no Desktop test executable", refused.stderr)

    def test_restored_record_is_checked_against_current_lists_without_compilation(self):
        document = self.record([("bin", "seeddesk-desktop", ["existing", "new_test"])])
        with mock.patch.object(test_job_rust, "compile_tests", side_effect=AssertionError("must not compile")):
            with self.assertRaisesRegex(test_job_rust.RustJobError, "new_test"):
                registration.check_record(self.root, document)
            self.write_policy([("bin", "seeddesk-desktop", ["existing", "new_test"])])
            registration.check_record(self.root, document)


class DesktopRegistrationJobTests(unittest.TestCase):
    def test_tree_check_refuses_a_list_without_its_execution_job_and_a_build_without_the_check(self):
        sys.path.insert(0, os.fspath(ROOT / "tests/vm"))
        import test_test_job_coverage as fixtures

        base = 'python3 -B scripts/test_job_rust.py'
        builds = [fixtures.job(
            f"build-desktop-{config}", "build",
            f"{base} build --record desktop-{config} --invocation='-p seeddesk-desktop --all-targets --{config}'"
            f" && python3 -B scripts/desktop_test_registration.py --record desktop-{config}", skip_hashing=True)
            for config in registration.LISTS]
        normal = fixtures.job("tests-desktop", "tests",
                              f"{base} run --record desktop-no-default-features --package seeddesk-desktop "
                              f"--target bin:seeddesk-desktop --test-list {registration.LISTS['no-default-features']}",
                              depends_on=["build-desktop-no-default-features"])
        files = {
            "crates/seeddesk-desktop/Cargo.toml": '[package]\nname = "seeddesk-desktop"\nversion = "0.1.0"\n',
            "crates/seeddesk-desktop/src/main.rs": '#[test]\nfn existing() {}\n',
            registration.LISTS["no-default-features"]:
                '[[target]]\nkind = "bin"\nname = "seeddesk-desktop"\ntests = ["existing"]\n',
            registration.LISTS["all-features"]: "",
            registration.EXEMPTIONS: "",
        }
        formatter = fixtures.job("fmt-desktop", "format", './scripts/cargo.sh fmt -p seeddesk-desktop -- --check')
        harness = fixtures.InventoryRuleTests()
        with_check = [formatter, *builds, normal]
        self.assertEqual(harness.problems(add=with_check, files=files), [])
        feature_file = '[[target]]\nkind = "bin"\nname = "seeddesk-desktop"\ntests = ["feature_only"]\n'
        problems = harness.problems(add=with_check, files={**files, registration.LISTS['all-features']: feature_file})
        self.assertTrue(any("registers 1 tests but has 0 execution jobs" in detail for _, detail in problems), problems)
        feature_job = {**normal, "id": "tests-desktop-features",
                       "command": normal["command"].replace("desktop-no-default-features", "desktop-all-features")
                       .replace("normal.toml", "features.toml"), "depends_on": ["build-desktop-all-features"]}
        self.assertEqual(harness.problems(add=[*with_check, feature_job],
                                         files={**files, registration.LISTS['all-features']: feature_file}), [])
        unchecked = {**builds[0], "command": builds[0]["command"].split(" && ")[0]}
        problems = harness.problems(add=[formatter, unchecked, builds[1], normal], files=files)
        self.assertTrue(any("does not check their registration" in detail for _, detail in problems), problems)
        narrowed = {**builds[0], "command": builds[0]["command"].replace("--all-targets", "--bin seeddesk-desktop")}
        problems = harness.problems(add=[formatter, narrowed, builds[1], normal], files=files)
        self.assertTrue(any("must compile Desktop --all-targets" in detail for _, detail in problems), problems)
        problems = harness.problems(add=[formatter, builds[0], normal], files=files)
        self.assertTrue(any("need a --all-features build job" in detail for _, detail in problems), problems)


class DesktopSourceRegistrationTests(unittest.TestCase):
    """The tree check reads the registration from the sources, before anything compiles."""

    GIT_ENVIRONMENT = {
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_AUTHOR_NAME": "Test",
        "GIT_AUTHOR_EMAIL": "test@example.invalid",
        "GIT_COMMITTER_NAME": "Test",
        "GIT_COMMITTER_EMAIL": "test@example.invalid",
    }
    # Mirrors the real desktop family layout: `include!`d `src/tests/*.rs` binary tests, a `test =
    # false` helper binary, and an exempted ignored subprocess child test.
    FILES = {
        "Cargo.toml": '[workspace]\nmembers = ["crates/seeddesk-desktop", "crates/seeddesk-desktop-applications"]\n',
        "README.md": "A checkout.\n",
        "crates/seeddesk-desktop/family.json": json.dumps({"schema": 1, "packages": {
            "seeddesk-desktop": "runtime", "seeddesk-desktop-applications": "domain"}}),
        "crates/seeddesk-desktop/Cargo.toml": (
            '[package]\nname = "seeddesk-desktop"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[[bin]]\nname = "seeddesk-desktop"\npath = "src/main.rs"\n\n'
            '[[bin]]\nname = "seeddesk-session-bus-holder"\npath = "src/holder.rs"\ntest = false\n'),
        "crates/seeddesk-desktop/src/main.rs": "mod desktop;\n\nfn main() {}\n",
        "crates/seeddesk-desktop/src/desktop/mod.rs": (
            '#[cfg(test)]\nmod tests {\n    include!("../tests/shell.rs");\n}\n'),
        "crates/seeddesk-desktop/src/tests/shell.rs": "#[test]\nfn a_shell_test() {}\n",
        "crates/seeddesk-desktop/src/holder.rs": "#[test]\nfn never_compiled_as_a_test() {}\n\nfn main() {}\n",
        "crates/seeddesk-desktop-applications/Cargo.toml": (
            '[package]\nname = "seeddesk-desktop-applications"\nversion = "0.1.0"\nedition = "2021"\n'),
        "crates/seeddesk-desktop-applications/src/lib.rs": "pub mod resource_open;\n",
        "crates/seeddesk-desktop-applications/src/resource_open.rs": (
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn types_are_recognised() {}\n\n"
            "    #[test]\n    #[ignore]\n    fn a_child_helper() {}\n}\n"),
    }

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="desktop-sources-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for path, content in self.FILES.items():
            self.write(path, content)
        self.write_lists(normal=[("bin", "seeddesk-desktop", ["desktop::tests::a_shell_test"]),
                                 ("lib", "seeddesk_desktop_applications", ["resource_open::tests::types_are_recognised"])],
                         exceptions=[dict(kind="lib", name="seeddesk_desktop_applications",
                                          test="resource_open::tests::a_child_helper",
                                          reason="The parent test starts it as its child.",
                                          configurations=list(registration.LISTS))])
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "base")
        self.base = self.git("rev-parse", "HEAD")

    def write(self, path, content):
        (self.root / path).parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(self.root / path, content)

    def write_lists(self, normal=(), features=(), exceptions=()):
        for config, targets in (("no-default-features", normal), ("all-features", features)):
            self.write(registration.LISTS[config], "\n".join(
                '[[target]]\nkind = ' + json.dumps(kind) + '\nname = ' + json.dumps(name)
                + '\ntests = ' + json.dumps(tests) + "\n" for kind, name, tests in targets))
        self.write(registration.EXEMPTIONS, "\n".join(
            '[[exception]]\n' + '\n'.join(key + ' = ' + json.dumps(value) for key, value in entry.items()) + "\n"
            for entry in exceptions))

    def git(self, *arguments):
        completed = subprocess.run(["git", "-C", os.fspath(self.root), *arguments], capture_output=True, text=True,
                                   env={**os.environ, **self.GIT_ENVIRONMENT}, check=False)
        if completed.returncode != 0:
            raise AssertionError(f"git {arguments}: {completed.stderr}")
        return completed.stdout.strip()

    def problems(self, base=True):

        from types import SimpleNamespace
        import test_jobs
        from test_job_model import WorkingTree

        snapshot = SimpleNamespace(tree=WorkingTree(self.root), definitions=SimpleNamespace(jobs=()))
        kept = {key: value for key, value in os.environ.items()
                if not key.startswith(("SEEDDESK_MUTATOR_", "SEEDDESK_GATE_", "SEEDDESK_APP_REPOSITORIES"))}
        environment = {**kept, **({"SEEDDESK_GATE_BASE_OID": self.base} if base else {})}
        with mock.patch.dict(os.environ, environment, clear=True):
            return [str(problem) for problem in test_jobs.early_desktop_registration_problems(self.root, snapshot)]

    def test_matching_sources_and_lists_have_nothing_to_report(self):
        self.write("crates/seeddesk-desktop/src/tests/shell.rs", "#[test]\nfn a_shell_test() { assert!(true); }\n")
        self.assertEqual(self.problems(), [])

    def test_a_new_test_no_list_registers_is_refused_naming_it_its_file_and_the_remedy(self):
        self.write("crates/seeddesk-desktop/src/tests/shell.rs",
                   "#[test]\nfn a_shell_test() {}\n\n#[test]\npub fn a_new_shell_test() {}\n")
        self.write("crates/seeddesk-desktop-applications/src/resource_open.rs",
                   self.FILES["crates/seeddesk-desktop-applications/src/resource_open.rs"]
                   + "\n#[cfg(test)]\nmod more {\n    #[tokio::test]\n    async fn a_new_library_test() {}\n}\n")
        problems = self.problems()
        self.assertEqual(len(problems), 2, problems)
        binary, library = sorted(problems)
        self.assertIn("Desktop bin:seeddesk-desktop declares tests that no list registers", binary)
        self.assertIn("desktop::tests::a_new_shell_test  (crates/seeddesk-desktop/src/tests/shell.rs)", binary)
        self.assertNotIn("a_shell_test  (", binary)
        self.assertIn(registration.LISTS["no-default-features"], binary)
        self.assertIn(registration.EXEMPTIONS, binary)
        self.assertIn("Desktop lib:seeddesk_desktop_applications declares tests", library)
        self.assertIn("resource_open::more::a_new_library_test  (crates/seeddesk-desktop-applications/src/resource_open.rs)", library)
        # Either list registers a test, as either compiled configuration accepts it.
        self.write_lists(normal=[("bin", "seeddesk-desktop", ["desktop::tests::a_shell_test"]),
                                 ("lib", "seeddesk_desktop_applications", ["resource_open::tests::types_are_recognised",
                                                                           "resource_open::more::a_new_library_test"])],
                         features=[("bin", "seeddesk-desktop", ["desktop::tests::a_new_shell_test"])],
                         exceptions=[dict(kind="lib", name="seeddesk_desktop_applications",
                                          test="resource_open::tests::a_child_helper", reason="Its parent starts it.",
                                          configurations=["no-default-features"])])
        self.assertEqual(self.problems(), [])

    def test_registrations_and_exceptions_the_sources_no_longer_declare_are_refused_where_they_stand(self):
        self.write("crates/seeddesk-desktop/src/desktop/mod.rs", "pub fn shell() {}\n")
        (self.root / "crates/seeddesk-desktop/src/tests/shell.rs").unlink()
        self.write("crates/seeddesk-desktop-applications/src/resource_open.rs",
                   "#[cfg(test)]\nmod tests {\n    #[test]\n    fn types_are_still_recognised() {}\n}\n")
        self.write_lists(normal=[("bin", "seeddesk-desktop", ["desktop::tests::a_shell_test"]),
                                 ("lib", "seeddesk_desktop_applications", ["resource_open::tests::types_are_recognised",
                                                                           "resource_open::tests::types_are_still_recognised"])],
                         features=[("bin", "seeddesk-desktop", ["desktop::tests::a_shell_test"]),
                                   ("bin", "seeddesk-session-bus-holder", ["never_compiled_as_a_test"])],
                         exceptions=[dict(kind="lib", name="seeddesk_desktop_applications",
                                          test="resource_open::tests::a_child_helper", reason="Its parent starts it.",
                                          configurations=list(registration.LISTS))])
        problems = self.problems()
        normal, features = registration.LISTS["no-default-features"], registration.LISTS["all-features"]
        stale = [problem for problem in problems if "registers tests its sources do not declare" in problem]
        self.assertEqual(sorted(problem.split(":", 1)[0] for problem in stale), [features, normal, normal], problems)
        self.assertTrue(any("desktop::tests::a_shell_test" in problem and problem.startswith(features)
                            for problem in stale), problems)
        self.assertTrue(any("resource_open::tests::types_are_recognised" in problem for problem in stale), problems)
        self.assertFalse(any("types_are_still_recognised" in problem for problem in problems), problems)
        self.assertTrue(any("bin:seeddesk-session-bus-holder, which no Desktop package declares as a test target"
                            in problem for problem in problems), problems)
        self.assertTrue(any(problem.startswith(registration.EXEMPTIONS) and "resource_open::tests::a_child_helper"
                            in problem for problem in problems), problems)
        self.assertEqual(len(problems), 5, problems)

    def test_it_runs_only_against_a_base_and_only_for_a_change_that_reaches_desktop(self):
        # A base whose lists lack a test: the compiled check owns what a change leaves alone.
        self.write("crates/seeddesk-desktop/src/tests/shell.rs", "#[test]\nfn a_shell_test() {}\n\n#[test]\nfn b() {}\n")
        self.git("commit", "-q", "-am", "unregistered")
        self.base = self.git("rev-parse", "HEAD")
        self.write("README.md", "Changed.\n")
        self.assertEqual(self.problems(), [])
        for path, content in (("crates/seeddesk-desktop-applications/src/lib.rs", "pub mod resource_open;\n\n"),
                              (registration.LISTS["all-features"], "# Empty.\n"),
                              ("crates/seeddesk-desktop/family.json", self.FILES["crates/seeddesk-desktop/family.json"]
                               + "\n")):
            with self.subTest(path=path):
                self.git("checkout", "-q", "--", ".")
                self.write(path, content)
                self.assertEqual(len(self.problems()), 1)
                self.assertEqual(self.problems(base=False), [])
        self.git("checkout", "-q", "--", ".")
        (self.root / "crates/seeddesk-desktop/src/holder.rs").unlink()
        self.assertEqual(len(self.problems()), 1)

    def test_make_job_refuses_a_desktop_build_before_queueing_and_leaves_other_jobs_alone(self):
        from types import SimpleNamespace
        import sdscheduler_client
        import test_jobs
        from test_job_model import WorkingTree

        self.write("crates/seeddesk-desktop/src/tests/shell.rs", "#[test]\nfn a_shell_test() {}\n\n#[test]\nfn b() {}\n")
        jobs = {
            "build-desktop": SimpleNamespace(kind="build", depends_on=(), command=(
                "python3 -B scripts/test_job_rust.py build --record desktop-no-default-features "
                "&& python3 -B scripts/desktop_test_registration.py --record desktop-no-default-features")),
            "tests-desktop": SimpleNamespace(kind="tests", depends_on=("build-desktop",), command="run"),
            "py-other": SimpleNamespace(kind="tests", depends_on=(), command="python3 -B other.py"),
        }

        def closure(job):
            return tuple(dependency for dependency in jobs[job].depends_on)

        snapshot = SimpleNamespace(tree=WorkingTree(self.root), problems=[],
                                   definitions=SimpleNamespace(by_id=jobs, dependency_closure=closure))

        class Queued(Exception):
            pass

        with mock.patch.object(test_jobs, "read_snapshot", return_value=snapshot), \
                mock.patch.object(sdscheduler_client, "inside_scheduler_job", side_effect=Queued), \
                mock.patch("sys.stderr", new_callable=lambda: __import__("io").StringIO()) as stderr:
            self.assertEqual(test_jobs.job(self.root, "tests-desktop"), 2)
            self.assertIn("tests-desktop builds Desktop tests whose registration does not match", stderr.getvalue())
            self.assertIn("desktop::tests::b  (crates/seeddesk-desktop/src/tests/shell.rs)", stderr.getvalue())
            with self.assertRaises(Queued):
                test_jobs.job(self.root, "py-other")

    def test_the_repositorys_own_lists_match_its_sources(self):
        import desktop_test_sources
        from test_job_coverage import rust_packages
        from test_job_model import WorkingTree

        tree = WorkingTree(ROOT)
        files = tree.files()
        packages, _problems = rust_packages(tree)
        manifests = {package.name: package.manifest for package in packages if package.family == "root"}

        def read(path):
            return tree.read_many([path]).get(path) if path in files else None

        targets = desktop_test_sources.test_targets(manifests, files, read)
        self.assertIn(("bin", "seeddesk-desktop"), targets)
        self.assertNotIn(("bin", "seeddesk-session-bus-holder"), targets)
        self.assertEqual(desktop_test_sources.tree_problems(manifests, files, read), [])
