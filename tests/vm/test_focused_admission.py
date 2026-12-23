"""Tests scripts/focused_admission.py pre-queue refusals (run by scripts/focused.sh and
scripts/cargo.sh's broker hand-off) using a temporary checkout decoupled from SeedDesk's own
packages.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import REQUESTER_REACHED, fixture_run, requester_tripwire

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import app_location  # noqa: E402
import atomic_file  # noqa: E402
import focused_admission  # noqa: E402
import headless_test  # noqa: E402

SEPARATELY = "test a shared package with dev dependencies separately from other packages"
MIXED = "./scripts/cargo.sh test -p plain-one -p shared-dev -p shared-other --lib -- filter"


def write_packages(root: Path) -> None:

    def write(path: Path, text: str) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, text)

    write(root / "Cargo.toml", "[workspace]\nmembers = []\n")
    write(root / "crates/plain-one/Cargo.toml", '[package]\nname = "plain-one"\n')
    for name, locked in (("shared-dev", True), ("shared-other", True), ("shared-unlocked", False)):
        directory = root / "crates/apps" / name
        write(directory / "Cargo.toml",
              f'[package]\nname = "{name}"\n\n[dev-dependencies]\nhelper = "1"\n\n[workspace]\n')
        if locked:
            write(directory / "Cargo.lock", "version = 4\n")
    write(root / "crates/apps/shared-plain/Cargo.toml", '[package]\nname = "shared-plain"\n')
    write(root / "root/tests/test_setup.py", "")


class RulesTest(unittest.TestCase):

    @classmethod
    def setUpClass(cls) -> None:
        cls.directory = tempfile.TemporaryDirectory()
        cls.root = Path(cls.directory.name).resolve()
        write_packages(cls.root)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.directory.cleanup()

    def judge(self, line: str) -> list[focused_admission.Refusal]:
        return focused_admission.refusals(self.root, line)

    def refused(self, line: str) -> focused_admission.Refusal:
        found = self.judge(line)
        self.assertEqual(len(found), 1, found)
        return found[0]

    def assertAdmitted(self, line: str) -> None:
        self.assertEqual(self.judge(line), [], line)

    def test_a_shared_package_beside_others_is_refused_with_one_command_per_shared_package(self) -> None:
        refusal = self.refused(MIXED)
        self.assertEqual(refusal.command, MIXED)
        self.assertEqual(refusal.reason, f"SeedDesk's app interface: {SEPARATELY}")
        self.assertEqual(refusal.instead,
                         "./scripts/cargo.sh test -p plain-one --lib -- filter"
                         " && ./scripts/cargo.sh test -p shared-dev --lib -- filter"
                         " && ./scripts/cargo.sh test -p shared-other --lib -- filter")
        self.assertAdmitted(refusal.instead)

    def test_selections_the_wrapper_accepts_are_admitted(self) -> None:
        for line in ("scripts/cargo.sh test -p shared-dev --lib",
                     "scripts/cargo.sh test --package=shared-dev",
                     "scripts/cargo.sh test -p plain-one -p shared-plain",
                     "scripts/cargo.sh test -- -p shared-dev -p plain-one",
                     "scripts/cargo.sh check -p plain-one -p shared-dev",
                     "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml test --features x",
                     "scripts/cargo.sh clippy -p shared-dev -- --manifest-path x",
                     "make job ID=tests-core",
                     "echo scripts/cargo.sh test -p plain-one -p shared-dev"):
            with self.subTest(line=line):
                self.assertAdmitted(line)

    def test_features_move_a_shared_package_into_its_own_workspace(self) -> None:
        line = "scripts/cargo.sh test -p shared-dev -p plain-one --features x"
        refusal = self.refused(line)
        self.assertEqual(refusal.reason, f"SeedDesk's app interface: {SEPARATELY}")
        self.assertEqual(refusal.instead,
                         "scripts/cargo.sh test -p plain-one --features x && scripts/cargo.sh "
                         "--manifest-path crates/apps/shared-dev/Cargo.toml test -p shared-dev --features x")
        self.assertAdmitted(refusal.instead)
        single = self.refused("scripts/cargo.sh test -p shared-dev --features x")
        self.assertIn("select features in the shared package's own test workspace: "
                      "--manifest-path crates/apps/shared-dev/Cargo.toml", single.reason)

    def test_a_shared_package_without_its_test_lockfile_is_refused(self) -> None:
        refusal = self.refused("scripts/cargo.sh test -p shared-unlocked")
        self.assertIn("crates/apps/shared-unlocked/Cargo.toml needs its own test lockfile", refusal.reason)
        self.assertIsNone(refusal.instead)

    def test_a_whole_workspace_with_a_shared_package_offers_no_split(self) -> None:
        refusal = self.refused("scripts/cargo.sh test --workspace -p shared-dev")
        self.assertIn(SEPARATELY, refusal.reason)
        self.assertIsNone(refusal.instead)

    def test_a_manifest_after_the_cargo_command_is_moved_before_it(self) -> None:
        for written in ("--manifest-path crates/apps/shared-dev/Cargo.toml",
                        "--manifest-path=crates/apps/shared-dev/Cargo.toml"):
            with self.subTest(written=written):
                refusal = self.refused(f"scripts/cargo.sh clippy {written} --all-targets -- -D warnings")
                self.assertIn("cannot be used multiple times", refusal.reason)
                self.assertEqual(refusal.instead,
                                 "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml "
                                 "clippy --all-targets -- -D warnings")
                self.assertAdmitted(refusal.instead)
        twice = self.refused("scripts/cargo.sh --manifest-path Cargo.toml check --manifest-path Cargo.toml")
        self.assertIsNone(twice.instead)

    def test_an_unsupported_cargo_command_is_refused(self) -> None:
        refusal = self.refused("scripts/cargo.sh --manifest-path=Cargo.toml test -p plain-one")
        self.assertTrue(refusal.reason.startswith("Unsupported trusted Cargo command: --manifest-path=Cargo.toml"))
        self.assertEqual(refusal.instead, "scripts/cargo.sh --manifest-path Cargo.toml test -p plain-one")
        self.assertAdmitted(refusal.instead)
        self.assertIsNone(self.refused("scripts/cargo.sh nextest run").instead)
        self.assertAdmitted("scripts/cargo.sh --app-directory apps/notes --target-dir /t unit")

    def test_the_outer_root_test_runner_needs_one_case(self) -> None:
        line = "python3 -I -B root/tests/run.py --pattern test_setup.py --pattern test_other.py"
        refusal = self.refused(line)
        self.assertIn("the outer test runner must select exactly one case", refusal.reason)
        self.assertEqual(refusal.instead,
                         "python3 -B scripts/checkpoint_unittest.py --start-directory root/tests "
                         "--process-runner root/tests/run.py --pattern test_setup.py --pattern test_other.py")
        self.assertAdmitted(refusal.instead)
        for line in ("python3 -B root/tests/run.py --list",
                     "python3 -B root/tests/run.py --pattern test_setup.py --li",
                     "python3 -B root/tests/run.py --case test_setup.Setup.test_one",
                     "python3 -B root/tests/run.py --ca=test_setup",
                     "python3 -B root/tests/run.py --help",
                     "python3 -B root/tests/run.py --unknown"):
            with self.subTest(line=line):
                self.assertAdmitted(line)
        outside = self.refused("python3 root/tests/run.py --case test_absent.Case")
        self.assertIn("the case must belong to this component's test directory", outside.reason)

    def test_performance_require_quiet_host_is_refused_in_the_pool(self) -> None:
        for line, instead in (
            ("python3 scripts/performance.py run --select shell.themed-scenes --scales 1 2 --require-quiet-host",
             "python3 scripts/performance.py run --select shell.themed-scenes --scales 1 2 --exploratory"),
            ("SEEDDESK_SHELL_THEMES=original,demo python3 -B scripts/performance.py run "
             "--select shell.themed-scenes --require-quiet-host --output .artifacts/report.json",
             "SEEDDESK_SHELL_THEMES=original,demo python3 -B scripts/performance.py run "
             "--select shell.themed-scenes --exploratory --output .artifacts/report.json"),
            ("python3 scripts/performance.py command --name probe --component desktop "
             "--require-quiet-host -- tool --require-quiet-host",
             "python3 scripts/performance.py command --name probe --component desktop "
             "--exploratory -- tool --require-quiet-host"),
            ("python3 scripts/performance.py run --exploratory --require-quiet-host --select text",
             "python3 scripts/performance.py run --exploratory --select text"),
        ):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn("Test Worker Pool job sandboxes do not mount", refusal.reason)
                self.assertEqual(refusal.instead, instead)
                self.assertAdmitted(refusal.instead)
        for line in (
            "python3 scripts/performance.py run --select text --exploratory",
            "python3 scripts/performance.py run --select text --require-quiet-host --performance-directory /tmp/perf",
            "python3 scripts/performance.py run --select text --require-quiet-host --performance-directory=/tmp/perf",
            "SEEDDESK_PERFORMANCE=/tmp/perf python3 scripts/performance.py run --select text --require-quiet-host",
            "python3 scripts/performance.py command --name probe --component desktop -- tool --require-quiet-host",
            "python3 scripts/performance.py run --help --require-quiet-host",
            "python3 scripts/performance.py list --require-quiet-host",
        ):
            with self.subTest(admitted=line):
                self.assertAdmitted(line)

    def test_the_shell_structure_of_the_line_is_followed(self) -> None:
        for line, shown in (
                ("cd -- './crates' && '../scripts/cargo.sh' test -p shared-dev -p plain-one",
                 "../scripts/cargo.sh test -p shared-dev -p plain-one"),
                ("RUST_LOG='a b' scripts/cargo.sh test -p shared-dev -p plain-one 2>&1 | tail -n 40",
                 "RUST_LOG='a b' scripts/cargo.sh test -p shared-dev -p plain-one"),
                ("true; sh scripts/cargo.sh test -p shared-dev -p plain-one </dev/null",
                 "sh scripts/cargo.sh test -p shared-dev -p plain-one"),
                ("env A=1 scripts/cargo.sh test -p shared\\-dev -p plain-one",
                 "env A=1 scripts/cargo.sh test -p shared-dev -p plain-one")):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertEqual(refusal.command, shown)
                self.assertAdmitted(refusal.instead)
        both = self.judge(f"{MIXED} && python3 root/tests/run.py")
        self.assertEqual([refusal.command for refusal in both], [MIXED, "python3 root/tests/run.py"])

    def test_a_line_whose_meaning_depends_on_the_shell_is_left_to_run(self) -> None:
        for line in ("scripts/cargo.sh test -p $PACKAGE -p shared-dev -p plain-one",
                     "scripts/cargo.sh test -p \"$(echo shared-dev)\" -p plain-one",
                     "scripts/cargo.sh test -p `echo shared-dev` -p plain-one",
                     "scripts/cargo.sh test -p 'shared-dev -p plain-one",
                     "(scripts/cargo.sh test -p shared-dev -p plain-one)",
                     "scripts/cargo.sh test -p shared-* -p plain-one",
                     "cd \"$DIRECTORY\" && ../scripts/cargo.sh --manifest-path Cargo.toml test -p shared-dev "
                     "-p plain-one",
                     "for p in a b; do scripts/cargo.sh test -p shared-dev -p $p; done",
                     "python3 -c 'import x' root/tests/run.py",
                     "/elsewhere/scripts/cargo.sh test -p shared-dev -p plain-one"):
            with self.subTest(line=line):
                self.assertAdmitted(line)


class HeadlessRulesTest(unittest.TestCase):
    """HeadlessSession scenarios selected without the generation they run are
    refused, and scripts/headless_test.py is offered for them."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.directory = tempfile.TemporaryDirectory()
        cls.root = Path(cls.directory.name).resolve()
        atomic_file.write_text(cls.root / "Cargo.toml", '[package]\nname = "seeddesk"\n\n[workspace]\nmembers = []\n')
        atomic_file.write_text(cls.root / "TestJobDefinitions.json", json.dumps({"jobs": [
            {"id": "build-rust-desktop-all-features", "command": "true"},
            {"id": "build-rust-root-all-features", "command": "true"},
            {"id": "tests-root-headless-session", "command": "true",
             "depends_on": ["build-rust-root-all-features", "build-rust-desktop-all-features"]},
            {"id": "tests-core", "command": "true"},
        ]}))

    @classmethod
    def tearDownClass(cls) -> None:
        cls.directory.cleanup()

    def refused(self, line: str) -> focused_admission.Refusal:
        found = focused_admission.refusals(self.root, line)
        self.assertEqual(len(found), 1, found)
        self.assertIn("fault-injection build of the desktop generation", found[0].reason)
        self.assertEqual(focused_admission.refusals(self.root, found[0].instead), [], found[0].instead)
        return found[0]

    def test_headless_filters_are_given_to_the_helper(self) -> None:
        for line, instead in (
                ("./scripts/cargo.sh test -p seeddesk --all-features --lib -- compositor::headless::time::one",
                 "python3 -B scripts/headless_test.py compositor::headless::time::one"),
                ("scripts/cargo.sh test --lib -- --exact headless::x_server:: --test-threads 1 --nocapture",
                 "python3 -B scripts/headless_test.py headless::x_server:: -- --test-threads 1 --nocapture"),
                ("./scripts/cargo.sh test --all-features --lib -- daemon_frames:: headless::dmabuf::",
                 "./scripts/cargo.sh test --all-features --lib -- daemon_frames:: && "
                 "python3 -B scripts/headless_test.py headless::dmabuf::"),
                ("cd scripts && ./cargo.sh test -p seeddesk -- headless",
                 "python3 -B headless_test.py headless")):
            with self.subTest(line=line):
                self.assertEqual(self.refused(line).instead, instead)

    def test_a_line_that_builds_the_generation_first_or_selects_no_scenario_is_admitted(self) -> None:
        test = "./scripts/cargo.sh test -p seeddesk --lib --all-features -- headless::time::one"
        for line in (f"make job ID=build-rust-desktop-all-features && {test}",
                     f"make job ID=tests-root-headless-session && {test}",
                     "python3 -B scripts/test_job_rust.py build --record desktop-all-features && "
                     f"python3 -B scripts/runtime_components.py fault build-rust-desktop-all-features && {test}",
                     "./scripts/cargo.sh test -p seeddesk --lib -- the_fun_pages",
                     "./scripts/cargo.sh test -p seeddesk --lib -- headless_relay",
                     "./scripts/cargo.sh test -p seeddesk-core --lib -- headless::time",
                     "./scripts/cargo.sh test -p seeddesk --lib headless::time"):
            with self.subTest(line=line):
                self.assertEqual(focused_admission.refusals(self.root, line), [])
        self.assertEqual(len(focused_admission.refusals(self.root, f"make job ID=tests-core && {test}")), 1)


class StyleGalleryRulesTest(unittest.TestCase):
    """Standalone `style-gallery CHECK_ONLY=1` / `--check-only` is refused before
    queueing because focused workers start without `.artifacts/style-gallery/probe/`."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.directory = tempfile.TemporaryDirectory()
        cls.root = Path(cls.directory.name).resolve()
        write_packages(cls.root)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.directory.cleanup()

    def refused(self, line: str) -> focused_admission.Refusal:
        found = focused_admission.refusals(self.root, line)
        self.assertEqual(len(found), 1, found)
        self.assertIsNone(found[0].instead)
        self.assertIn(".artifacts/style-gallery/probe/", found[0].reason)
        self.assertIn("without make focused", found[0].reason)
        self.assertIn("scripts/style_gallery_content.json", found[0].reason)
        return found[0]

    def test_standalone_check_only_is_refused_with_the_direct_checkout_command(self) -> None:
        for line, expected_direct in (
                ("make style-gallery CHECK_ONLY=1", "make style-gallery CHECK_ONLY=1"),
                ("make style-gallery CHECK_ONLY=1 AREA='shell mutator'",
                 "make style-gallery CHECK_ONLY=1 'AREA=shell mutator'"),
                ("make style-gallery THEME=probe CHECK_ONLY=1 APP=calculator",
                 "make style-gallery THEME=probe CHECK_ONLY=1 APP=calculator"),
                ("make style-gallery CHECK_ONLY=0", "make style-gallery CHECK_ONLY=0"),
                ("CHECK_ONLY=1 make style-gallery", "CHECK_ONLY=1 make style-gallery"),
                ("env CHECK_ONLY=1 make style-gallery", "env CHECK_ONLY=1 make style-gallery"),
                ("make --no-print-directory style-gallery CHECK_ONLY=1",
                 "make --no-print-directory style-gallery CHECK_ONLY=1"),
                ("make -f scripts/account.mk style-gallery CHECK_ONLY=1",
                 "make -f scripts/account.mk style-gallery CHECK_ONLY=1"),
                ("cd scripts && make -C .. style-gallery CHECK_ONLY=1",
                 "make style-gallery CHECK_ONLY=1"),
                ("make tree-check && make style-gallery CHECK_ONLY=1",
                 "make style-gallery CHECK_ONLY=1"),
                ("make style-gallery THEME=original && make style-gallery CHECK_ONLY=1",
                 "make style-gallery CHECK_ONLY=1"),
                ("make -n style-gallery THEME=probe && make style-gallery CHECK_ONLY=1",
                 "make style-gallery CHECK_ONLY=1"),
                ("SEEDDESK_APP_FRAME_DIR=.artifacts/readability ./scripts/cargo.sh test -p plain-one "
                 "&& make style-gallery CHECK_ONLY=1",
                 "make style-gallery CHECK_ONLY=1"),
                ("python3 -B scripts/style_gallery.py --check-only",
                 "python3 -B scripts/style_gallery.py --check-only"),
                ("./scripts/style_gallery.py --theme probe --area shell --check-only",
                 "./scripts/style_gallery.py --theme probe --area shell --check-only"),
                ("python3 -B scripts/style_gallery.py --check",
                 "python3 -B scripts/style_gallery.py --check"),
                ("cd scripts && python3 -B style_gallery.py --check-only",
                 "python3 -B scripts/style_gallery.py --check-only"),
                ("python3 -B scripts/style_gallery.py --theme original && "
                 "python3 -B scripts/style_gallery.py --check-only",
                 "python3 -B scripts/style_gallery.py --check-only")):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn(f"`{expected_direct}`", refusal.reason)

    def test_lines_that_render_or_stage_the_probe_gallery_or_do_not_recheck_are_admitted(self) -> None:
        for line in (
                "make style-gallery THEME=probe && make style-gallery CHECK_ONLY=1",
                "make style-gallery THEME=probe; make style-gallery CHECK_ONLY=1",
                "make style-gallery THEME=probe AREA=shell; make style-gallery CHECK_ONLY=1 AREA=shell",
                "python3 -B scripts/style_gallery.py --theme probe; "
                "python3 -B scripts/style_gallery.py --check-only",
                "python3 -B scripts/style_gallery.py --theme=PROBE --area widgets && "
                "python3 -B scripts/style_gallery.py --check-only --area widgets",
                'tar -xf "$SEEDDESK_DIAGNOSTIC_INPUTS/probe.tar" -C .artifacts/style-gallery/probe && '
                "make style-gallery CHECK_ONLY=1",
                "cp -r external/probe .artifacts/style-gallery/probe && make style-gallery CHECK_ONLY=1",
                "tar -xf external/probe.tar -C .artifacts && make style-gallery CHECK_ONLY=1",
                'make style-gallery THEME="$THEME" && make style-gallery CHECK_ONLY=1',
                "for a in shell widgets; do make style-gallery THEME=probe AREA=$a; done; "
                "make style-gallery CHECK_ONLY=1",
                "make style-gallery THEME=probe",
                "make style-gallery THEME=original",
                "make style-gallery CHECK_ONLY=",
                "make -n style-gallery CHECK_ONLY=1",
                "make -C /elsewhere style-gallery CHECK_ONLY=1",
                "make -f other.mk style-gallery CHECK_ONLY=1",
                "python3 -B scripts/style_gallery.py --check-only --help",
                "CHECK_ONLY=$FLAG make style-gallery"):
            with self.subTest(line=line):
                self.assertEqual(focused_admission.refusals(self.root, line), [], line)


class AssetRepositorySiblingPathRulesTest(unittest.TestCase):
    """Workspace sibling paths (`../<repo>/<app>`) to configured asset
    repository apps are refused before queueing, showing the runner-relative
    `app-repositories/<repo>/<app>` spelling and Makefile example."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.directory = tempfile.TemporaryDirectory()
        base = Path(cls.directory.name).resolve()
        cls.root = base / "SeedDesk"
        cls.root.mkdir()
        write_packages(cls.root)
        cls.our_apps = base / "clones/our-apps"
        (cls.our_apps / "clock").mkdir(parents=True)
        atomic_file.write_text(cls.our_apps / "clock/seeddesk-app.toml", "")
        atomic_file.write_text(cls.our_apps / "clock/Cargo.toml", '[package]\nname = "clock"\n')
        (cls.our_apps / "docs").mkdir(parents=True)
        atomic_file.write_text(cls.our_apps / "docs/notes.txt", "")
        cls.tools = base / "clones/tools"
        (cls.tools / "dial").mkdir(parents=True)
        atomic_file.write_text(cls.tools / "dial/seeddesk-app.toml", "")
        atomic_file.write_text(cls.tools / "dial/Cargo.toml", '[package]\nname = "dial"\n')
        cls.host_input = base / "host-repositories.json"
        atomic_file.write_text(cls.host_input, json.dumps({
            "schema": 1,
            "repositories": [
                {"name": "our-apps", "checkout": os.fspath(cls.our_apps)},
                {"name": "tools.v2", "checkout": os.fspath(cls.tools)},
            ],
        }))
        cls.env = {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(cls.host_input)}

    @classmethod
    def tearDownClass(cls) -> None:
        cls.directory.cleanup()

    def judge(self, line: str, env: dict[str, str] | None = None) -> list[focused_admission.Refusal]:
        return focused_admission.refusals(self.root, line, environment=self.env if env is None else env)

    def refused(self, line: str) -> focused_admission.Refusal:
        found = self.judge(line)
        self.assertEqual(len(found), 1, found)
        return found[0]

    def test_sibling_manifest_and_app_directory_paths_are_refused_with_runner_path(self) -> None:
        example = 'make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test'
        for line, instead in (
                ("./scripts/cargo.sh --manifest-path ../our-apps/clock/Cargo.toml test",
                 "./scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test"),
                ('./scripts/cargo.sh --manifest-path ../our-apps/clock/Cargo.toml '
                 '--target-dir "$PWD/target/clock" test --lib',
                 './scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml '
                 '--target-dir "$PWD/target/clock" test --lib'),
                ('./scripts/cargo.sh --manifest-path "$PWD/../our-apps/clock/Cargo.toml" test',
                 "./scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test"),
                ('scripts/cargo.sh --app-directory ../our-apps/clock --target-dir "$PWD/target/clock" unit',
                 'scripts/cargo.sh --app-directory app-repositories/our-apps/clock '
                 '--target-dir "$PWD/target/clock" unit'),
                ("scripts/cargo.sh test --manifest-path ../our-apps/clock/Cargo.toml",
                 "scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test"),
                ("scripts/cargo.sh --manifest-path=../our-apps/clock/Cargo.toml test",
                 "scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test"),
                (f"scripts/cargo.sh --manifest-path {self.our_apps / 'clock/Cargo.toml'} test",
                 "scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test"),
                ("cd scripts && ./cargo.sh --manifest-path ../../our-apps/clock/Cargo.toml test",
                 "./cargo.sh --manifest-path ../app-repositories/our-apps/clock/Cargo.toml test")):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn("app-repositories/our-apps/clock", refusal.reason)
                self.assertIn(example, refusal.reason)
                self.assertEqual(refusal.instead, instead)
                rechecked = f"cd scripts && {refusal.instead}" if line.startswith("cd scripts && ") else refusal.instead
                self.assertEqual(self.judge(rechecked), [], rechecked)

        # Checkout basename differing from the configured repository name still maps to the configured link.
        tools_refusal = self.refused(f"scripts/cargo.sh --manifest-path {self.tools / 'dial/Cargo.toml'} test")
        self.assertIn("app-repositories/tools.v2/dial", tools_refusal.reason)
        self.assertEqual(tools_refusal.instead,
                         "scripts/cargo.sh --manifest-path app-repositories/tools.v2/dial/Cargo.toml test")
        self.assertEqual(self.judge(tools_refusal.instead), [])

    def test_make_c_sibling_repository_app_is_refused_with_runner_path_and_example(self) -> None:
        example = 'make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test'
        for line, instead in (
                ('make -C ../our-apps/clock SEEDDESK_ROOT="$PWD" debug-test',
                 example),
                ("make -C ../our-apps/clock debug-test",
                 example),
                ('make --directory=../our-apps/clock SEEDDESK_ROOT="$PWD" unit',
                 'make --directory=app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" unit'),
                ('make -C .. -C our-apps/clock SEEDDESK_ROOT="$PWD" unit',
                 'make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" unit'),
                ('SEEDDESK_APP_FRAME_DIR=.artifacts/frames/clock make -C ../our-apps/clock '
                 'SEEDDESK_ROOT="$PWD" unit',
                 'SEEDDESK_APP_FRAME_DIR=.artifacts/frames/clock make -C app-repositories/our-apps/clock '
                 'SEEDDESK_ROOT="$PWD" unit')):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn("app-repositories/our-apps/clock", refusal.reason)
                self.assertIn(example, refusal.reason)
                self.assertEqual(refusal.instead, instead)
                self.assertEqual(self.judge(refusal.instead), [], refusal.instead)

        cd_refusal = self.refused('cd ../our-apps/clock && make SEEDDESK_ROOT="$PWD" debug-test')
        self.assertIn("app-repositories/our-apps/clock", cd_refusal.reason)
        self.assertIn(example, cd_refusal.reason)
        self.assertIsNone(cd_refusal.instead)

    def test_unknown_repository_non_app_and_runner_relative_paths_are_not_falsely_refused(self) -> None:
        # Even when app-repositories/our-apps is linked on disk, the runner-relative path stays admitted.
        app_location.link_repositories(self.root, (app_location.HostRepository("our-apps", self.our_apps),))
        for line in (
                'make -C ../unknown-repo/clock SEEDDESK_ROOT="$PWD" debug-test',
                'make -C ../our-apps/docs SEEDDESK_ROOT="$PWD" debug-test',
                "./scripts/cargo.sh --manifest-path app-repositories/our-apps/clock/Cargo.toml test",
                'make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test',
                'make -C "$REPO_DIR/clock" SEEDDESK_ROOT="$PWD" debug-test'):
            with self.subTest(line=line):
                self.assertEqual(self.judge(line), [], line)
        # External Cargo manifests outside any configured repository app are not misclassified as sibling
        # rewrites, but scripts/cargo.sh still refuses them under its trusted-manifest rule.
        for line in (
                "./scripts/cargo.sh --manifest-path ../unknown-repo/clock/Cargo.toml test",
                "./scripts/cargo.sh --manifest-path ../our-apps/docs/Cargo.toml test"):
            with self.subTest(untrusted_manifest=line):
                refusal = self.refused(line)
                self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", refusal.reason)
                self.assertNotIn("app-repositories/", refusal.reason)
                self.assertIsNone(refusal.instead)
        # Without SEEDDESK_APP_REPOSITORIES (or with an unreadable file), sibling make -C lines are left to
        # run while scripts/cargo.sh manifests outside the checkout fail the trusted-manifest rule.
        for env in ({}, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(self.root / "missing.json")}):
            with self.subTest(env=env, line="make -C"):
                self.assertEqual(
                    self.judge('make -C ../our-apps/clock SEEDDESK_ROOT="$PWD" debug-test', env=env), [],
                )
            with self.subTest(env=env, line="cargo --manifest-path"):
                found = self.judge("./scripts/cargo.sh --manifest-path ../our-apps/clock/Cargo.toml test", env=env)
                self.assertEqual(len(found), 1, found)
                self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", found[0].reason)
                self.assertNotIn("app-repositories/", found[0].reason)
                self.assertIsNone(found[0].instead)


class ManifestPathRulesTest(unittest.TestCase):
    """`scripts/cargo.sh --manifest-path` targets are validated against `scripts/cargo.sh`'s
    manifest trust rules across early, `=`, and late placements before queueing."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.directory = tempfile.TemporaryDirectory()
        base = Path(cls.directory.name).resolve()
        cls.root = base / "SeedDesk"
        cls.root.mkdir()
        write_packages(cls.root)

        def write(path: Path, text: str) -> None:
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(path, text)

        write(
            cls.root / "Cargo.toml",
            '[package]\nname = "seeddesk"\n\n'
            '[workspace]\nmembers = ["crates/plain-one", "crates/seeddesk-desktop"]\n\n'
            '[[bin]]\nname = "seeddeskctl"\npath = "src/bin/seeddeskctl.rs"\n',
        )
        write(cls.root / "src/bin/seeddeskctl.rs", "fn main() {}\n")
        write(cls.root / "crates/seeddesk-desktop/Cargo.toml", '[package]\nname = "seeddesk-desktop"\n')
        write(cls.root / "crates/not-a-member/Cargo.toml", '[package]\nname = "not-a-member"\n')

        # Declared native programs (root/Cargo.toml and host/helper/Cargo.toml) plus one undeclared.
        write(
            cls.root / "config/programs.json",
            json.dumps({
                "version": 1,
                "programs": [
                    {
                        "id": "maintenance",
                        "manifest": "root/Cargo.toml",
                        "source": "root/controller/main.rs",
                        "binary": "seeddeskctl-root",
                        "root": True,
                        "compiler_recipe": "root/scripts/maintenance_program.py",
                    },
                    {
                        "id": "helper",
                        "manifest": "host/helper/Cargo.toml",
                        "source": "host/helper/main.rs",
                        "binary": "seeddesk-helper",
                        "root": False,
                    },
                ],
            }),
        )
        write(
            cls.root / "root/Cargo.toml",
            '[package]\nname = "seeddesk-root-controller"\n\n'
            '[[bin]]\nname = "seeddeskctl-root"\npath = "controller/main.rs"\n',
        )
        write(cls.root / "root/controller/main.rs", "fn main() {}\n")
        write(cls.root / "root/scripts/maintenance_program.py", "# recipe\n")
        write(
            cls.root / "host/helper/Cargo.toml",
            '[package]\nname = "seeddesk-helper"\n\n'
            '[[bin]]\nname = "seeddesk-helper"\npath = "main.rs"\n',
        )
        write(cls.root / "host/helper/main.rs", "fn main() {}\n")
        write(cls.root / "host/undeclared/Cargo.toml", '[package]\nname = "undeclared"\n')

        # Direct SeedDesk apps, nested crate, missing manifest, and symlinked directory.
        write(cls.root / "apps/notes/Cargo.toml", '[package]\nname = "notes"\n')
        write(cls.root / "apps/notes/sub/Cargo.toml", '[package]\nname = "notes-sub"\n')
        (cls.root / "apps/empty-app").mkdir(parents=True)
        os.symlink(cls.root / "apps/notes", cls.root / "apps/linked-notes")

        # Shared app crate with symlinked Cargo.lock.
        write(cls.root / "crates/apps/shared-symlink-lock/Cargo.toml", '[package]\nname = "shared-symlink-lock"\n')
        os.symlink(
            cls.root / "crates/apps/shared-dev/Cargo.lock",
            cls.root / "crates/apps/shared-symlink-lock/Cargo.lock",
        )

        # Configured asset repository with one valid app and one app missing Cargo.toml.
        cls.repo = base / "clones/ext-apps"
        write(cls.repo / "timer/seeddesk-app.toml", "")
        write(cls.repo / "timer/Cargo.toml", '[package]\nname = "timer"\n')
        write(cls.repo / "broken/seeddesk-app.toml", "")
        cls.host_input = base / "host-repositories.json"
        write(
            cls.host_input,
            json.dumps({
                "schema": 1,
                "repositories": [{"name": "ext-apps", "checkout": os.fspath(cls.repo)}],
            }),
        )
        cls.env = {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(cls.host_input)}

        write(
            cls.root / "TestJobDefinitions.json",
            json.dumps({"jobs": [
                {"id": "build-rust-desktop-all-features", "command": "true"},
            ]}),
        )

    @classmethod
    def tearDownClass(cls) -> None:
        cls.directory.cleanup()

    def judge(self, line: str, env: dict[str, str] | None = None) -> list[focused_admission.Refusal]:
        return focused_admission.refusals(self.root, line, environment=self.env if env is None else env)

    def refused(self, line: str, env: dict[str, str] | None = None) -> focused_admission.Refusal:
        found = self.judge(line, env=env)
        self.assertEqual(len(found), 1, found)
        return found[0]

    def assertAdmitted(self, line: str, env: dict[str, str] | None = None) -> None:
        self.assertEqual(self.judge(line, env=env), [], line)

    def test_workspace_member_manifest_is_refused_across_early_equals_and_late_forms(self) -> None:
        for line, instead in (
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test --lib -- focus::one",
             "scripts/cargo.sh test -p seeddesk-desktop --lib -- focus::one"),
            ("scripts/cargo.sh --manifest-path ./crates/seeddesk-desktop/Cargo.toml check --all-targets",
             "scripts/cargo.sh check -p seeddesk-desktop --all-targets"),
            ("scripts/cargo.sh --manifest-path=crates/seeddesk-desktop/Cargo.toml test --lib",
             "scripts/cargo.sh test -p seeddesk-desktop --lib"),
            ("scripts/cargo.sh --manifest-path=crates/seeddesk-desktop/Cargo.toml --target-dir /tmp/t clippy",
             "scripts/cargo.sh --target-dir /tmp/t clippy -p seeddesk-desktop"),
            ("scripts/cargo.sh test --manifest-path crates/seeddesk-desktop/Cargo.toml --lib -- focus::one",
             "scripts/cargo.sh test -p seeddesk-desktop --lib -- focus::one"),
            ("scripts/cargo.sh test --manifest-path=crates/seeddesk-desktop/Cargo.toml --lib",
             "scripts/cargo.sh test -p seeddesk-desktop --lib"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml --target-dir /tmp/t test",
             "scripts/cargo.sh --target-dir /tmp/t test -p seeddesk-desktop"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test -- -p libtest-arg",
             "scripts/cargo.sh test -p seeddesk-desktop -- -p libtest-arg"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml metadata --no-deps",
             "scripts/cargo.sh metadata --no-deps"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml lock --check",
             "scripts/cargo.sh lock --check"),
            ("cd crates && ../scripts/cargo.sh --manifest-path seeddesk-desktop/Cargo.toml test --lib",
             "../scripts/cargo.sh test -p seeddesk-desktop --lib"),
            ("cd crates/seeddesk-desktop && ../../scripts/cargo.sh --manifest-path Cargo.toml test --lib",
             "../../scripts/cargo.sh test -p seeddesk-desktop --lib"),
        ):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", refusal.reason)
                self.assertIn("seeddesk-desktop", refusal.reason)
                self.assertEqual(refusal.instead, instead)
                self.assertNotIn("--manifest-path", refusal.instead)
                rechecked = (
                    f"{line.split(' && ', 1)[0]} && {refusal.instead}"
                    if line.startswith("cd ") else refusal.instead
                )
                self.assertAdmitted(rechecked)

    def test_workspace_member_manifest_with_existing_package_selector_does_not_duplicate_p(self) -> None:
        for line, instead in (
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test -p seeddesk-desktop --lib",
             "scripts/cargo.sh test -p seeddesk-desktop --lib"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test --package seeddesk-desktop",
             "scripts/cargo.sh test --package seeddesk-desktop"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test --package=seeddesk-desktop",
             "scripts/cargo.sh test --package=seeddesk-desktop"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml check -pseeddesk-desktop",
             "scripts/cargo.sh check -pseeddesk-desktop"),
            ("scripts/cargo.sh --manifest-path=crates/seeddesk-desktop/Cargo.toml test -p seeddesk-desktop",
             "scripts/cargo.sh test -p seeddesk-desktop"),
            ("scripts/cargo.sh test -p seeddesk-desktop --manifest-path crates/seeddesk-desktop/Cargo.toml --lib",
             "scripts/cargo.sh test -p seeddesk-desktop --lib"),
            ("scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml fmt --all -- --check",
             "scripts/cargo.sh fmt --all -- --check"),
        ):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertEqual(refusal.instead, instead)
                self.assertAdmitted(refusal.instead)

    def test_workspace_member_test_rewrites_compose_with_other_test_admission_rules(self) -> None:
        mixed = self.refused(
            "scripts/cargo.sh --manifest-path crates/plain-one/Cargo.toml test -p shared-dev -p plain-one"
        )
        self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", mixed.reason)
        self.assertIn(SEPARATELY, mixed.reason)
        self.assertEqual(
            mixed.instead,
            "scripts/cargo.sh test -p plain-one && scripts/cargo.sh test -p shared-dev",
        )
        self.assertAdmitted(mixed.instead)

        late_mixed = self.refused(
            "scripts/cargo.sh test --manifest-path crates/plain-one/Cargo.toml -p shared-dev -p plain-one"
        )
        self.assertEqual(late_mixed.instead, mixed.instead)
        self.assertAdmitted(late_mixed.instead)

        unlocked = self.refused(
            "scripts/cargo.sh --manifest-path crates/plain-one/Cargo.toml test -p shared-unlocked"
        )
        self.assertIn("needs its own test lockfile", unlocked.reason)
        self.assertIsNone(unlocked.instead)

        headless = self.refused(
            "scripts/cargo.sh --manifest-path crates/plain-one/Cargo.toml test -p seeddesk --lib -- headless::time"
        )
        self.assertEqual(headless.instead, "python3 -B scripts/headless_test.py headless::time")
        self.assertAdmitted(headless.instead)

        double_manifest = self.refused(
            "scripts/cargo.sh --manifest-path=crates/plain-one/Cargo.toml test --manifest-path Cargo.toml"
        )
        self.assertIsNone(double_manifest.instead)

    def test_non_canonical_root_manifest_suggests_omitting_manifest_path(self) -> None:
        for line, instead in (
            ("scripts/cargo.sh --manifest-path ././Cargo.toml test -p plain-one",
             "scripts/cargo.sh test -p plain-one"),
            ("cd crates && ../scripts/cargo.sh --manifest-path ../Cargo.toml test -p plain-one",
             "../scripts/cargo.sh test -p plain-one"),
        ):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", refusal.reason)
                self.assertEqual(refusal.instead, instead)
                rechecked = (
                    f"{line.split(' && ', 1)[0]} && {refusal.instead}"
                    if line.startswith("cd ") else refusal.instead
                )
                self.assertAdmitted(rechecked)

    def test_all_valid_manifest_classes_are_admitted(self) -> None:
        for line in (
            # Root workspace manifest.
            "scripts/cargo.sh --manifest-path Cargo.toml test -p plain-one",
            "scripts/cargo.sh --manifest-path ./Cargo.toml check",
            f"scripts/cargo.sh --manifest-path {self.root / 'Cargo.toml'} clippy",
            # Declared native programs.
            "scripts/cargo.sh --manifest-path root/Cargo.toml check --release",
            "scripts/cargo.sh --manifest-path ./root/Cargo.toml test --lib",
            "scripts/cargo.sh --manifest-path host/helper/Cargo.toml clippy",
            "cd root && ../scripts/cargo.sh --manifest-path Cargo.toml check",
            # Direct SeedDesk apps.
            "scripts/cargo.sh --manifest-path apps/notes/Cargo.toml test",
            "scripts/cargo.sh --manifest-path apps/notes/Cargo.toml build --release",
            "cd apps/notes && ../../scripts/cargo.sh --manifest-path Cargo.toml check",
            # Shared application crates (all 6 allowed commands when locked; non-locked commands without Cargo.lock).
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml fmt -- --check",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml metadata --no-deps",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml tree",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml lock --check",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml test",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml clippy --all-targets",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml fmt -- --check",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml metadata --no-deps",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml tree",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml lock",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml lock && "
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml clippy",
            "cd crates/apps/shared-dev && ../../../scripts/cargo.sh --manifest-path Cargo.toml test",
            # Footage changes (build only, even before target/ is populated).
            "scripts/cargo.sh --manifest-path target/footage-changes/1-notes/Cargo.toml build --release",
            # Configured asset-repository apps.
            "scripts/cargo.sh --manifest-path app-repositories/ext-apps/timer/Cargo.toml test",
            "scripts/cargo.sh --manifest-path app-repositories/ext-apps/timer/Cargo.toml build --release",
            "cd scripts && ./cargo.sh --manifest-path ../app-repositories/ext-apps/timer/Cargo.toml test",
            # Last --manifest-path wins, matching scripts/cargo.sh.
            "scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml --manifest-path Cargo.toml check",
            # Conservative pass-through for unknown directory and dynamic arguments.
            'cd "$UNKNOWN_DIR" && scripts/cargo.sh --manifest-path crates/seeddesk-desktop/Cargo.toml test',
            f'cd "$UNKNOWN_DIR" && scripts/cargo.sh --manifest-path {self.root / "crates/seeddesk-desktop/Cargo.toml"} test',
            'scripts/cargo.sh --manifest-path "$MANIFEST" test',
            "scripts/cargo.sh --manifest-path crates/*/Cargo.toml test",
        ):
            with self.subTest(line=line):
                self.assertAdmitted(line)

    def test_shared_app_crate_disallowed_commands_and_missing_lockfiles_are_refused(self) -> None:
        for line in (
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml build",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml check",
            "scripts/cargo.sh --manifest-path crates/apps/shared-dev/Cargo.toml clean",
            "scripts/cargo.sh --manifest-path=crates/apps/shared-dev/Cargo.toml check",
            "scripts/cargo.sh check --manifest-path crates/apps/shared-dev/Cargo.toml",
            "scripts/cargo.sh build --manifest-path=crates/apps/shared-dev/Cargo.toml",
        ):
            with self.subTest(disallowed=line):
                refusal = self.refused(line)
                self.assertIn(
                    "A shared application crate manifest may only be used for formatting, checked "
                    "dependency metadata, its own lockfile, its locked tests, or Clippy",
                    refusal.reason,
                )
                self.assertIsNone(refusal.instead)

        for line in (
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml test",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml clippy",
            "scripts/cargo.sh --manifest-path=crates/apps/shared-unlocked/Cargo.toml test",
            "scripts/cargo.sh test --manifest-path crates/apps/shared-unlocked/Cargo.toml",
            "scripts/cargo.sh clippy --manifest-path=crates/apps/shared-unlocked/Cargo.toml",
            "scripts/cargo.sh --manifest-path crates/apps/shared-plain/Cargo.toml test",
            "scripts/cargo.sh --manifest-path crates/apps/shared-symlink-lock/Cargo.toml test",
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml lock --check && "
            "scripts/cargo.sh --manifest-path crates/apps/shared-unlocked/Cargo.toml test",
        ):
            with self.subTest(missing_lock=line):
                refusal = self.refused(line)
                self.assertIn("A shared package's own tests or Clippy need its own regular lockfile", refusal.reason)
                self.assertIsNone(refusal.instead)

        absent = self.refused("scripts/cargo.sh --manifest-path crates/apps/absent/Cargo.toml test")
        self.assertIn("A shared application crate manifest is unavailable", absent.reason)
        self.assertIsNone(absent.instead)

        symlink_dir = self.root / "crates/apps/shared-symlink-manifest"
        symlink_dir.mkdir(parents=True, exist_ok=True)
        symlink_manifest = symlink_dir / "Cargo.toml"
        os.symlink(self.root / "crates/apps/shared-dev/Cargo.toml", symlink_manifest)
        try:
            refusal = self.refused("scripts/cargo.sh --manifest-path crates/apps/shared-symlink-manifest/Cargo.toml fmt")
            self.assertIn("A shared application crate manifest must be a real canonical file", refusal.reason)
            self.assertIsNone(refusal.instead)
        finally:
            symlink_manifest.unlink()
            symlink_dir.rmdir()

    def test_invalid_native_app_footage_and_untrusted_manifests_are_refused(self) -> None:
        for line, expected in (
            ("scripts/cargo.sh --manifest-path host/undeclared/Cargo.toml check",
             "Native program refused: this manifest is not a declared native program"),
            ("scripts/cargo.sh --manifest-path apps/notes/sub/Cargo.toml test",
             "A trusted app Cargo manifest must stand directly below apps/"),
            ("scripts/cargo.sh --manifest-path apps/linked-notes/Cargo.toml test",
             "A trusted app package directory must be a real directory"),
            ("scripts/cargo.sh --manifest-path apps/absent/Cargo.toml test",
             "A trusted app package directory must be a real directory"),
            ("scripts/cargo.sh --manifest-path apps/empty-app/Cargo.toml test",
             "The trusted Cargo manifest must be a real regular file"),
            ("scripts/cargo.sh --manifest-path target/footage-changes/1-notes/Cargo.toml test",
             "A footage change of an app is only built"),
            ("scripts/cargo.sh --manifest-path target/footage-changes/1-notes/sub/Cargo.toml build",
             "A footage change of an app must stand directly below target/footage-changes/"),
            ("scripts/cargo.sh --manifest-path app-repositories/ext-apps/broken/Cargo.toml test",
             "The trusted Cargo manifest must be a real regular file"),
            ("scripts/cargo.sh --manifest-path crates/not-a-member/Cargo.toml test",
             "The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app"),
            ("scripts/cargo.sh --manifest-path=crates/not-a-member/Cargo.toml test",
             "The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app"),
            ("scripts/cargo.sh test --manifest-path crates/not-a-member/Cargo.toml",
             "The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app"),
        ):
            with self.subTest(line=line):
                refusal = self.refused(line)
                self.assertIn(expected, refusal.reason)
                self.assertIsNone(refusal.instead)

        # Valid late manifest on apps/ and declared native program still rewrites cleanly before the command.
        for line, instead in (
            ("scripts/cargo.sh test --manifest-path apps/notes/Cargo.toml --lib",
             "scripts/cargo.sh --manifest-path apps/notes/Cargo.toml test --lib"),
            ("scripts/cargo.sh check --manifest-path root/Cargo.toml",
             "scripts/cargo.sh --manifest-path root/Cargo.toml check"),
        ):
            with self.subTest(valid_late=line):
                refusal = self.refused(line)
                self.assertEqual(refusal.instead, instead)
                self.assertAdmitted(refusal.instead)


class HeadlessHelperTest(unittest.TestCase):
    """scripts/headless_test.py builds what the scenarios run, then runs only the named ones."""

    LISTED = ("compositor::headless::time::one", "compositor::headless::time::two",
              "compositor::headless::window_motion::opens", "compositor::other::time::one")

    def test_names_select_scenarios_by_path_prefix_or_trailing_components(self) -> None:
        listed = list(self.LISTED)
        for entries, selected in (
                (["time"], listed[:2]),
                (["compositor::headless::time::two"], listed[1:2]),
                (["headless::window_motion"], listed[2:3]),
                (["opens", "::one"], [listed[0], listed[2]]),
                (["compositor::headless"], listed[:3])):
            with self.subTest(entries=entries):
                self.assertEqual(headless_test.select(listed, entries), selected)
        with self.assertRaisesRegex(headless_test.HeadlessTestError, r"tme::two names no test(.|\n)*"
                                    r"compositor::headless::time::two"):
            headless_test.select(listed, ["time", "tme::two"])
        with self.assertRaisesRegex(headless_test.HeadlessTestError, "names no test"):
            headless_test.select(listed, ["other::time::one"])

    def test_it_builds_with_the_jobs_own_commands(self) -> None:
        generation, x_server = headless_test.build_commands(ROOT)
        definitions = {job["id"]: job["command"]
                       for job in json.loads((ROOT / "TestJobDefinitions.json").read_text())["jobs"]}
        self.assertIn("runtime_components.py fault build-rust-desktop-all-features", generation)
        self.assertNotIn("desktop_test_registration", generation)
        self.assertTrue(definitions["build-rust-desktop-all-features"].startswith(generation.split(" && ")[0]))
        self.assertEqual(x_server, definitions["build-xserver"])

    def test_it_builds_lists_and_runs_the_named_scenarios(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            atomic_file.write_text(root / "TestJobDefinitions.json", json.dumps({"jobs": [
                {"id": "build-rust-desktop-all-features",
                 "command": "touch generation && python3 -B scripts/desktop_test_registration.py"},
                {"id": "build-xserver", "command": "touch x-server"},
            ]}))
            listing = "".join(f"echo '{name}: test'; " for name in self.LISTED)
            cargo = root / "scripts/cargo.sh"
            cargo.parent.mkdir()
            atomic_file.write_text(cargo, "#!/bin/sh\n"
                                   f'case " $* " in *" --list "*) {listing}exit 0 ;; esac\n'
                                   'printf "%s\\n" "$@" > ran.new && mv -- ran.new ran\n')
            cargo.chmod(0o755)
            output = io.StringIO()
            with mock.patch.dict(os.environ, {"SEEDDESK_JOB_ID": "diagnostic"}), \
                    contextlib.redirect_stdout(output):
                status = headless_test.main(["--root", os.fspath(root), "time::two", "--", "--nocapture"])
            self.assertEqual(status, 0, output.getvalue())
            self.assertTrue((root / "generation").is_file())
            self.assertTrue((root / "x-server").is_file())
            self.assertEqual((root / "ran").read_text().split("\n")[:-1],
                             ["test", "-p", "seeddesk", "--lib", "--all-features", "--",
                              "--exact", "compositor::headless::time::two", "--nocapture"])
            self.assertIn("Running 1 HeadlessSession test:", output.getvalue())

            (root / "ran").unlink()
            with mock.patch.dict(os.environ, {"SEEDDESK_JOB_ID": "diagnostic"}), \
                    contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as errors:
                self.assertEqual(headless_test.main(["--root", os.fspath(root), "nothing"]), 2)
            self.assertIn("nothing names no test", errors.getvalue())
            self.assertFalse((root / "ran").exists(), "no test runs when a name matches none")

    def test_a_chats_own_shell_is_given_the_focused_line(self) -> None:
        root = ROOT.resolve()
        chat = {"SEEDDESK_MUTATOR_BUILD_CLIENT": "client", "SEEDDESK_MUTATOR_BUILD_SOCKET": "socket",
                "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "credential", "SEEDDESK_MUTATOR_WORKTREE": os.fspath(root)}
        self.assertTrue(headless_test.would_hand_off(chat, root))
        for placed in ("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE", "SEEDDESK_JOB_ID", "SEEDDESK_TEST_WORKER_CPUS"):
            with self.subTest(placed=placed):
                self.assertFalse(headless_test.would_hand_off({**chat, placed: "1"}, root))
        self.assertFalse(headless_test.would_hand_off({}, root))
        self.assertEqual(headless_test.focused_line(["time::two", "--", "--nocapture"]),
                         "make focused CMD='python3 -B scripts/headless_test.py time::two -- --nocapture'")


class IgnoredInputTest(unittest.TestCase):
    """A file Git ignores never reaches a worker; an untracked or a tracked one does."""

    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        for path, text in ((".gitignore", ".artifacts/\ntarget/\n*.local\n"), ("tools/tracked.sh", "true\n"),
                           ("forced.local", "true\n"), ("tools/untracked.sh", "true\n"),
                           (".artifacts/scratch/a.sh", "true\n"), (".artifacts/scratch/b c.json", "{}\n"),
                           ("target/debug/built", "true\n")):
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(self.root / path, text)
        for arguments in (("init", "-q"), ("add", ".gitignore", "tools/tracked.sh"), ("add", "-f", "forced.local")):
            subprocess.run(["git", "-C", os.fspath(self.root), *arguments], check=True)

    def judge(self, line: str, **options) -> list[focused_admission.Refusal]:
        return focused_admission.refusals(self.root, line, **options)

    def test_an_ignored_file_is_refused_however_the_line_names_it(self) -> None:
        for line in ("sh .artifacts/scratch/a.sh",
                     ".artifacts/scratch/a.sh --flag",
                     f"bash {self.root}/.artifacts/scratch/a.sh",
                     'sh "$PWD/.artifacts/scratch/a.sh"',
                     "cd .artifacts && RUST_LOG=x sh scratch/a.sh",
                     "echo start 2>&1 && python3 -B .artifacts/scratch/a.sh",
                     "python3 tools/tracked.sh --input=.artifacts/scratch/a.sh",
                     "python3 tools/tracked.sh --input .artifacts/scratch/a.sh --output x",
                     "cp .artifacts/scratch/a.sh copy.sh"):
            with self.subTest(line=line):
                found = self.judge(line)
                self.assertEqual(len(found), 1, found)
                self.assertIn(".artifacts/scratch/a.sh is ignored by Git", found[0].reason)
                self.assertIn("git-ignored files are not sent to a gate runner server", found[0].reason)
                self.assertIn("untracked file Git does not ignore", found[0].reason)
        both = self.judge("python3 .artifacts/scratch/a.sh '.artifacts/scratch/b c.json'")
        self.assertEqual(len(both), 2, both)

    def test_untracked_and_tracked_files_are_admitted(self) -> None:
        # A tracked file reaches the worker although a pattern names it too.
        for path in ("tools/untracked.sh", "tools/tracked.sh", "forced.local"):
            with self.subTest(path=path):
                self.assertEqual(self.judge(f"sh {path}"), [])

    def test_outputs_files_the_line_makes_and_worker_owned_files_are_admitted(self) -> None:
        script = ".artifacts/scratch/a.sh"
        for line in (f"python3 tools/tracked.sh --output {script}",
                     f"python3 tools/tracked.sh --report-json={script} -o {script}",
                     f"python3 tools/tracked.sh && sh {script}",
                     f"echo true > {script} && sh {script}",  # atomic-write: exempt a line only judged, never run
                     f"cp tools/tracked.sh {script}",
                     f"rm -f {script}",
                     f"test -f {script}",
                     "cat .artifacts/scratch/absent.sh",
                     "ls .artifacts/scratch",
                     "target/debug/built",
                     'sh "$SEEDDESK_DIAGNOSTIC_INPUTS/a.sh"',
                     "sh /tmp/seeddesk-diagnostic-inputs/a.sh",
                     f"python3 scripts/quick_check.py {script}",
                     f"for f in 1; do sh {script}; done"):
            with self.subTest(line=line):
                self.assertEqual(self.judge(line), [])
        self.assertEqual(self.judge(f"cat {script}", export=".artifacts/scratch"), [])
        self.assertEqual(len(self.judge(f"cat {script}", export=".artifacts/other")), 1)

    def test_git_is_asked_only_about_files_the_line_names_and_its_failure_admits(self) -> None:
        with mock.patch.object(focused_admission.subprocess, "run", side_effect=AssertionError("asked Git")):
            self.assertEqual(self.judge("./scripts/cargo.sh test -p x"), [])
        with mock.patch.object(focused_admission.subprocess, "run", side_effect=OSError):
            self.assertEqual(self.judge("sh .artifacts/scratch/a.sh"), [])


class ExportTest(unittest.TestCase):
    """EXPORT names exactly one folder below .artifacts/, which a chat carries to its broker in the line."""

    def test_one_folder_below_the_artifacts(self) -> None:
        for export in (".artifacts/footage/take-1", ".artifacts/footage/Sci_Fi.1440p", ".artifacts/x"):
            with self.subTest(export=export):
                self.assertIsNone(focused_admission.export_refusal("make focused", export))
        for export in (".artifacts", ".artifacts/", "/home/take", "take", "./.artifacts/take",
                       ".artifacts/footage/../take", ".artifacts/footage/.take", ".artifacts//take",
                       ".artifacts/footage/take/", ".artifacts/a b", ".artifacts/a;b", ".artifacts/'a'"):
            with self.subTest(export=export):
                refusal = focused_admission.export_refusal("make focused", export)
                self.assertIsNotNone(refusal)
                self.assertTrue(refusal.startswith("make focused: this command was not submitted. "
                                                   f"EXPORT={export} must name one folder below .artifacts/"))


class SourcesTest(unittest.TestCase):
    """The rules' copy of the wrapper's own vocabulary stays the wrapper's:
    a stale copy would refuse a good line."""

    def test_the_cargo_wrappers_options_and_commands(self) -> None:
        text = (ROOT / "scripts/cargo.sh").read_text(encoding="utf-8")
        loop = text[text.index('while [ "$#" -gt 0 ]; do'):text.index("[ \"$#\" -gt 0 ] || usage")]
        options = re.findall(r"^        (--[a-z-]+)\)\n(.*?)^            ;;", loop, re.MULTILINE | re.DOTALL)
        self.assertEqual({name for name, body in options if "shift 2" in body},
                         set(focused_admission.CARGO_VALUE_OPTIONS))
        self.assertEqual({name for name, body in options if "shift 2" not in body},
                         set(focused_admission.CARGO_FLAG_OPTIONS))
        accepted = re.search(r'case "\$CARGO_COMMAND" in\n\s*((?:[a-z-]+ \| )+[a-z-]+)\) ;;', text)
        self.assertIsNotNone(accepted)
        self.assertEqual(set(accepted.group(1).split(" | ")), set(focused_admission.CARGO_COMMANDS))
        manifest = re.findall(r'cargo "\$CARGO_COMMAND" \\\n\s*--manifest-path "\$CARGO_MANIFEST" "\$@"', text)
        self.assertTrue(manifest, "the wrapper no longer hands Cargo its manifest after the command")
        shared_start = text.index('"$ROOT/crates/apps/"*/Cargo.toml)')
        shared_end = text.index("*/Cargo.toml)", shared_start + len('"$ROOT/crates/apps/"*/Cargo.toml)'))
        shared_arm = text[shared_start:shared_end]
        self.assertEqual(
            set(re.findall(r'\[ "\$CARGO_COMMAND" != ([a-z-]+) \]', shared_arm)),
            set(focused_admission.CARGO_SHARED_APP_COMMANDS),
        )
        footage_start = text.index('"$ROOT/target/footage-changes/"*/Cargo.toml)')
        footage_arm = text[footage_start:shared_start]
        footage_command = re.search(r'if \[ "\$CARGO_COMMAND" != ([a-z-]+) \]; then', footage_arm)
        self.assertIsNotNone(footage_command)
        self.assertEqual(footage_command.group(1), focused_admission.CARGO_FOOTAGE_COMMAND)

    def test_the_style_gallery_options_stay_in_step(self) -> None:
        gallery_text = (ROOT / "scripts/style_gallery.py").read_text(encoding="utf-8")
        self.assertIn('parser.add_argument("--check-only"', gallery_text)
        value_options = set(re.findall(r'add_argument\("(--[a-z-]+)"(?![^)]*action="store_true")', gallery_text))
        self.assertEqual(value_options, set(focused_admission.STYLE_GALLERY_VALUE_OPTIONS))
        account_mk = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        self.assertIn("$(if $(CHECK_ONLY),--check-only,)", account_mk)


class SubmissionTest(unittest.TestCase):
    """A refused line creates no pool request and asks no build broker."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name).resolve() / "repository"
        self.root.mkdir()
        write_packages(self.root)
        (self.root / "bin").mkdir()
        atomic_file.write_text(self.root / "bin/id", "#!/bin/sh\necho 1000\n")
        (self.root / "bin/id").chmod(0o755)
        self.calls = self.root / "client-calls.jsonl"
        self.client = self.root / "scripts/client"

    def tearDown(self) -> None:
        self.directory.cleanup()

    def write_client(self) -> None:
        atomic_file.write_text(self.client, "#!/usr/bin/python3\nimport json, sys\n"
                               f"with open({str(self.calls)!r}, 'a') as calls:\n"
                               "    calls.write(json.dumps(sys.argv[1:]) + '\\n')\n")
        self.client.chmod(0o755)

    def client_calls(self) -> list[list[str]]:
        if not self.calls.exists():
            return []
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def environment(self, **extra: str) -> dict[str, str]:
        # `id` answers as the desktop account, as scripts/focused.sh requires,
        # whichever account runs the test.
        return {"PATH": f"{self.root / 'bin'}:/usr/bin:/bin", "HOME": str(self.root), "LANG": "C.UTF-8",
                **extra}

    def broker(self) -> dict[str, str]:
        return {"SEEDDESK_MUTATOR_WORKTREE": str(self.root),
                "SEEDDESK_MUTATOR_BUILD_CLIENT": str(self.client),
                "SEEDDESK_MUTATOR_BUILD_SOCKET": "/fixture/socket",
                "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "fixture"}

    def focused(self, line: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return fixture_run(["scripts/focused.sh"], cwd=self.root, capture_output=True, text=True, timeout=60,
                           env=self.environment(SEEDDESK_FOCUSED_COMMAND=line, **extra),
                           unadmitted_through=(self.root / "scripts/sdscheduler_client.py", self.client))

    def test_make_focused_refuses_a_mixed_package_list_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        for chat in (False, True):
            with self.subTest(chat=chat):
                extra = self.broker() if chat else {}
                refused = self.focused(MIXED, **extra)
                self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                self.assertIn("make focused: this command was not submitted", refused.stderr)
                self.assertIn(SEPARATELY, refused.stderr)
                self.assertIn("./scripts/cargo.sh test -p shared-dev --lib -- filter", refused.stderr)
                self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                self.assertEqual(self.client_calls(), [])
                admitted = self.focused("./scripts/cargo.sh test -p shared-dev --lib", **extra)
                if chat:
                    self.assertEqual(admitted.returncode, 0, admitted.stderr)
                    self.assertEqual(self.client_calls(), [["--seeddesk-mutator-focused-command-client",
                                                            "./scripts/cargo.sh test -p shared-dev --lib"]])
                else:
                    self.assertIn(REQUESTER_REACHED, admitted.stderr)

    def test_make_focused_refuses_an_ignored_script_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        subprocess.run(["git", "init", "-q", os.fspath(self.root)], check=True)
        atomic_file.write_text(self.root / ".gitignore", ".artifacts/\n")
        (self.root / ".artifacts").mkdir()
        atomic_file.write_text(self.root / ".artifacts/a.sh", "true\n")
        for extra in ({}, self.broker()):
            with self.subTest(chat=bool(extra)):
                refused = self.focused("sh .artifacts/a.sh", **extra)
                self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                self.assertIn(".artifacts/a.sh is ignored by Git", refused.stderr)
                self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                self.assertEqual(self.client_calls(), [])

    def write_recording_requester(self) -> None:
        atomic_file.write_text(self.root / "scripts/sdscheduler_client.py",
                               "import json, sys\n"
                               f"with open({str(self.calls)!r}, 'a') as calls:\n"
                               "    calls.write(json.dumps(['requester', *sys.argv[1:]]) + '\\n')\n")

    def test_export_names_one_folder_that_comes_back_whole(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        self.write_recording_requester()
        self.write_client()
        take = ".artifacts/footage/take-1"
        recording = f"make footage SCRIPT=demo.footage OUT={take}"
        for chat in (False, True):
            extra = self.broker() if chat else {}
            for export in ("/tmp/take", ".artifacts", "footage/take", ".artifacts/../take", ".artifacts/.take",
                           f"{take} .artifacts/footage/take-2", ".artifacts/footage/$TAKE"):
                with self.subTest(chat=chat, export=export):
                    refused = self.focused(recording, SEEDDESK_FOCUSED_EXPORT=export, **extra)
                    self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                    self.assertIn(f"EXPORT={export} must name one folder below .artifacts/", refused.stderr)
                    self.assertEqual(self.client_calls(), [])

        # A chat hands the folder to its build broker at the head of the line, the one thing the broker passes on.
        handed = self.focused(recording, SEEDDESK_FOCUSED_EXPORT=take, **self.broker())
        self.assertEqual(handed.returncode, 0, handed.stderr)
        self.assertEqual(self.client_calls(), [["--seeddesk-mutator-focused-command-client",
                                                f"SEEDDESK_FOCUSED_EXPORT={take} {recording}"]])
        self.calls.unlink()

        # The broker's sandbox runs this script with that line: the folder comes back whole beside the evidence,
        # and the command sees it; the line itself runs without its head.
        command = f"python3 scripts/render.py {take}"
        for line, export in ((f"SEEDDESK_FOCUSED_EXPORT={take} {command}", take), (command, "")):
            with self.subTest(line=line):
                submitted = self.focused(line)
                self.assertEqual(submitted.returncode, 0, submitted.stderr)
                [call] = self.client_calls()
                self.calls.unlink()
                self.assertEqual(call[:2], ["requester", "run"])
                self.assertIn("--export-evidence", call)
                self.assertEqual(call[call.index("--env") + 1], f"SEEDDESK_FOCUSED_EXPORT={export}")
                self.assertEqual(call[call.index("--shell-command") + 1], command)
                self.assertEqual(call[-3:], ["/bin/sh", "-c", command])
                if export:
                    self.assertEqual(call[call.index("--export-result") + 1], export)
                else:
                    self.assertNotIn("--export-result", call)

        # A recording submits its own requests (scripts/footage.py), its builds each admitted with its own peak
        # and its recording asking for the folder back whole: its line runs unwrapped, seeing the folder.
        atomic_file.write_text(self.root / "Makefile", "footage:\n\t@echo \"recording into $$SEEDDESK_FOCUSED_EXPORT\"\n")
        submitted = self.focused(f"SEEDDESK_FOCUSED_EXPORT={take} {recording}")
        self.assertEqual(submitted.returncode, 0, submitted.stderr)
        self.assertEqual(submitted.stdout.strip().splitlines()[-1], f"recording into {take}")
        self.assertEqual(self.client_calls(), [])

        # A folder carried at the head of the line is judged like one given as EXPORT.
        refused = self.focused(f"SEEDDESK_FOCUSED_EXPORT=/tmp/take {recording}")
        self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
        self.assertIn("EXPORT=/tmp/take must name one folder below .artifacts/", refused.stderr)
        self.assertEqual(self.client_calls(), [])

    def test_the_cargo_wrapper_refuses_before_its_hand_off_to_the_broker(self) -> None:
        copy_gate_scripts(self.root, "cargo.sh", stand_ins=("sdscheduler_client.py",))
        requester_tripwire(self.root)
        self.write_client()
        (self.root / "crates").mkdir(exist_ok=True)

        def cargo(*arguments: str, cwd: Path) -> subprocess.CompletedProcess[str]:
            return fixture_run([os.fspath(self.root / "scripts/cargo.sh"), *arguments], cwd=cwd,
                               capture_output=True, text=True, timeout=60,
                               env=self.environment(**self.broker()),
                               unadmitted_through=(self.root / "scripts/sdscheduler_client.py", self.client))

        refused = cargo("test", "-p", "plain-one", "-p", "shared-dev", cwd=self.root / "crates")
        self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
        self.assertIn("scripts/cargo.sh: this command was not submitted", refused.stderr)
        self.assertIn(SEPARATELY, refused.stderr)
        self.assertIn("../scripts/cargo.sh test -p plain-one && ../scripts/cargo.sh test -p shared-dev",
                      refused.stderr)
        self.assertEqual(self.client_calls(), [])
        late = cargo("clippy", "--manifest-path", "crates/apps/shared-dev/Cargo.toml", cwd=self.root)
        self.assertEqual(late.returncode, 1, late.stdout + late.stderr)
        self.assertIn("cannot be used multiple times", late.stderr)
        self.assertEqual(self.client_calls(), [])
        atomic_file.write_text(self.root / "Cargo.toml", '[workspace]\nmembers = ["crates/plain-one"]\n')
        member = cargo("--manifest-path", "crates/plain-one/Cargo.toml", "test", "--lib", cwd=self.root)
        self.assertEqual(member.returncode, 1, member.stdout + member.stderr)
        self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", member.stderr)
        self.assertIn("./scripts/cargo.sh test -p plain-one --lib", member.stderr)
        self.assertEqual(self.client_calls(), [])
        admitted = cargo("test", "-p", "shared-dev", cwd=self.root / "crates")
        self.assertEqual(admitted.returncode, 0, admitted.stdout + admitted.stderr)
        self.assertEqual(self.client_calls(), [["--seeddesk-mutator-focused-command-client",
                                                "cd -- './crates' && '../scripts/cargo.sh' 'test' '-p' "
                                                "'shared-dev'"]])

    def test_make_focused_refuses_standalone_style_gallery_check_only_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        for chat in (False, True):
            with self.subTest(chat=chat):
                extra = self.broker() if chat else {}
                refused = self.focused("make style-gallery CHECK_ONLY=1", **extra)
                self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                self.assertIn("make focused: this command was not submitted", refused.stderr)
                self.assertIn(".artifacts/style-gallery/probe/", refused.stderr)
                self.assertIn("`make style-gallery CHECK_ONLY=1`", refused.stderr)
                self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                self.assertEqual(self.client_calls(), [])

    def test_make_focused_refuses_require_quiet_host_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        line = "python3 scripts/performance.py run --select text --require-quiet-host"
        for chat in (False, True):
            with self.subTest(chat=chat):
                extra = self.broker() if chat else {}
                refused = self.focused(line, **extra)
                self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                self.assertIn("make focused: this command was not submitted", refused.stderr)
                self.assertIn("Test Worker Pool job sandboxes do not mount", refused.stderr)
                self.assertIn("python3 scripts/performance.py run --select text --exploratory", refused.stderr)
                self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                self.assertEqual(self.client_calls(), [])

    def test_make_focused_refuses_sibling_asset_repository_paths_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        checkout = self.root.parent / "our-apps"
        (checkout / "clock").mkdir(parents=True)
        atomic_file.write_text(checkout / "clock/seeddesk-app.toml", "")
        host_input = self.root.parent / "host-repositories.json"
        atomic_file.write_text(host_input, json.dumps({
            "schema": 1,
            "repositories": [{"name": "our-apps", "checkout": os.fspath(checkout)}],
        }))
        repo_env = {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)}
        example = 'make -C app-repositories/our-apps/clock SEEDDESK_ROOT="$PWD" debug-test'
        for chat in (False, True):
            extra = {**repo_env, **(self.broker() if chat else {})}
            for line in (
                    "./scripts/cargo.sh --manifest-path ../our-apps/clock/Cargo.toml test",
                    'make -C ../our-apps/clock SEEDDESK_ROOT="$PWD" debug-test'):
                with self.subTest(chat=chat, line=line):
                    refused = self.focused(line, **extra)
                    self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                    self.assertIn("make focused: this command was not submitted", refused.stderr)
                    self.assertIn("app-repositories/our-apps/clock", refused.stderr)
                    self.assertIn(example, refused.stderr)
                    self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                    self.assertEqual(self.client_calls(), [])
            with self.subTest(chat=chat, admitted=example):
                admitted = self.focused(example, **extra)
                if chat:
                    self.assertEqual(admitted.returncode, 0, admitted.stderr)
                    self.assertEqual(self.client_calls(), [["--seeddesk-mutator-focused-command-client", example]])
                    self.calls.unlink()
                else:
                    self.assertIn(REQUESTER_REACHED, admitted.stderr)

    def test_make_focused_refuses_workspace_member_manifest_without_a_pool_request(self) -> None:
        copy_gate_scripts(self.root, "focused.sh",
                          stand_ins=("sdscheduler_client.py", "test_job_gate.py", "quick_check.py"))
        requester_tripwire(self.root)
        self.write_client()
        atomic_file.write_text(self.root / "Cargo.toml", '[workspace]\nmembers = ["crates/plain-one"]\n')
        for chat in (False, True):
            extra = self.broker() if chat else {}
            for line in (
                "scripts/cargo.sh --manifest-path crates/plain-one/Cargo.toml test --lib",
                "scripts/cargo.sh test --manifest-path crates/plain-one/Cargo.toml --lib",
                "scripts/cargo.sh --manifest-path=crates/plain-one/Cargo.toml test --lib",
            ):
                with self.subTest(chat=chat, line=line):
                    refused = self.focused(line, **extra)
                    self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)
                    self.assertIn("make focused: this command was not submitted", refused.stderr)
                    self.assertIn("The trusted Cargo manifest must be SeedDesk's root manifest", refused.stderr)
                    self.assertIn("scripts/cargo.sh test -p plain-one --lib", refused.stderr)
                    self.assertNotIn(REQUESTER_REACHED, refused.stdout + refused.stderr)
                    self.assertEqual(self.client_calls(), [])


if __name__ == "__main__":
    unittest.main()
