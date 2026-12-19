"""Run the app recipe in a chat workspace, including an external app.

The recording Cargo child observes the actual make command and environment;
the live focused app diagnostic also exercises security retention and Cargo.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest

from gate_script_fixture import copy_gate_scripts
from repo_test_support import write_host_repositories
import test_app_api as app_fixture

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_api
import app_catalog
import app_location
import atomic_file
import build_cache
import rust_toolchain
from pool_host_stand_in import fixture_run  # noqa: E402


class AppTargetDirectoryTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="app-target-")
        self.addCleanup(temporary.cleanup)
        self.workspace = Path(temporary.name).resolve()
        self.root = self.workspace / "SeedDesk"
        copy_gate_scripts(self.root, "app.mk", stand_ins=("cargo.sh",))
        # Keep the recipe's own CARGO default: observe the --target-dir it
        # supplies as well as the directory exported to a plain Cargo child.
        cargo = self.root / "scripts/cargo.sh"
        atomic_file.write_text(cargo, "#!/usr/bin/python3\n"
            "import json, os, sys\n"
            "print('APP_TARGET_EVENT ' + json.dumps(dict(arguments=sys.argv[1:], "
            "target=os.environ['CARGO_TARGET_DIR'], "
            "app_target=os.environ['SEEDDESK_APP_TARGET_DIR'], "
            "test_output_env=os.environ.get('TEST_OUTPUT'))))\n")
        cargo.chmod(0o755)
        self.builtin = self.app(self.root / "apps/notes")
        app_fixture.AppMakefileTests.commit(self.root)
        self.external = self.app(self.workspace / "garden/notes")
        app_fixture.AppMakefileTests.commit(self.external.parent)

    def app(self, directory: Path) -> Path:
        directory.mkdir(parents=True)
        atomic_file.write_text(directory / "Makefile", app_fixture.STANDARD_MAKEFILE)
        atomic_file.write_text(directory / "TestJobDefinitions.json", json.dumps({
            "standard_jobs": {"unit": ["--all-targets", "-p seeddesk-app-commons"]},
        }))
        return directory

    def run_make(self, app: Path, goals: tuple[str, ...] = ("unit",), *,
                 inherited: Path | str | None = None,
                 assignments: tuple[str, ...] = (), options: tuple[str, ...] = (),
                 extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
        environment = {key: value for key, value in os.environ.items() if key not in (
            "CARGO", "CARGO_TARGET_DIR", "SEEDDESK_APP_TARGET_DIR", "SEEDDESK_ROOT",
            "TEST_OUTPUT", "MAKEFLAGS", "MAKELEVEL", "MFLAGS", "GIT_DIR", "GIT_WORK_TREE",
        )}
        environment["GIT_CEILING_DIRECTORIES"] = os.fspath(self.workspace)
        if inherited is not None:
            environment["CARGO_TARGET_DIR"] = os.fspath(inherited)
        if app == self.external:
            environment["SEEDDESK_ROOT"] = os.fspath(self.root)
        if extra_env:
            environment.update(extra_env)
        return fixture_run(["/usr/bin/make", "--no-print-directory", *options,
                            "-C", os.fspath(app), *goals, *assignments],
                           env=environment, capture_output=True, text=True, timeout=60)

    def events(self, result: subprocess.CompletedProcess) -> list[dict]:
        return [json.loads(line.removeprefix("APP_TARGET_EVENT "))
                for line in result.stdout.splitlines() if line.startswith("APP_TARGET_EVENT ")]

    def make(self, app: Path, goal: str = "unit", *, inherited: Path | str | None = None,
             assignments: tuple[str, ...] = (), options: tuple[str, ...] = ()) -> list[dict]:
        result = self.run_make(app, (goal,), inherited=inherited, assignments=assignments, options=options)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        events = self.events(result)
        self.assertEqual(len(events), 2 if goal == "unit" else 1, result.stdout)
        if goal == "unit":
            self.assertEqual([event["arguments"][7:] for event in events],
                             [["--all-targets"], ["-p", "seeddesk-app-commons"]])
        return events

    def assertTargets(self, events: list[dict], target: Path) -> None:  # noqa: N802
        for event in events:
            self.assertEqual(event["target"], os.fspath(target))
            self.assertEqual(event["app_target"], os.fspath(target))
            self.assertEqual(event["arguments"][2:4], ["--target-dir", os.fspath(target)])

    def test_default_and_inherited_workspace_targets_stay_in_the_building_checkout(self) -> None:
        expected = self.root / "target/seeddesk-app-diagnostics/notes"
        for app in (self.builtin, self.external):
            for inherited in (None, "", self.workspace / "target",
                              self.root / "target/../../target", self.workspace / "SeedDesk-other/target"):
                with self.subTest(app=app, inherited=inherited):
                    self.assertTargets(self.make(app, inherited=inherited), expected)
        self.assertEqual(build_cache.target_kind(self.root, expected), expected.relative_to(self.root).as_posix())
        self.assertTrue(build_cache.seeddesk_target(self.root, expected))

    def test_inherited_symlinks_out_of_the_checkout_and_make_e_use_the_default(self) -> None:
        outside = self.workspace / "target"
        outside.mkdir()
        (self.root / "target").mkdir()
        link = self.root / "target/elsewhere"
        link.symlink_to(outside, target_is_directory=True)
        for inherited in (link, outside):
            with self.subTest(inherited=inherited):
                self.assertTargets(self.make(self.builtin, inherited=inherited, options=("-e",)),
                                   self.root / "target/seeddesk-app-diagnostics/notes")

    def test_gate_targets_and_explicit_make_assignments_keep_their_directory(self) -> None:
        gate_target = self.root / "target/seeddesk-app-targets/notes"
        self.assertTargets(self.make(self.external, inherited=gate_target,
                                    assignments=(f"SEEDDESK_APP_TARGET_DIR={gate_target}",)), gate_target)
        self.assertTargets(self.make(self.builtin, inherited="../../target/seeddesk-app-targets/notes"),
                           gate_target)
        # An explicit hand-run override is intentional, unlike an ambient
        # workspace target, and can also point at an app's own writable tree.
        for target in (gate_target, self.external / "target"):
            with self.subTest(target=target):
                self.assertTargets(self.make(self.external, inherited=self.workspace / "target",
                                            assignments=(f"CARGO_TARGET_DIR={target}",)), target)

    def test_performance_builds_have_a_separate_declared_checkout_target(self) -> None:
        expected = self.root / "target/seeddesk-app-performance/notes"
        for app in (self.builtin, self.external):
            with self.subTest(app=app):
                self.assertTargets(self.make(app, "perf-build", inherited=self.workspace / "target"), expected)
        self.assertEqual(build_cache.target_kind(self.root, expected), expected.relative_to(self.root).as_posix())
        self.assertTrue(build_cache.seeddesk_target(self.root, expected))

    def test_opt_in_test_output_passes_libtest_flags_only_when_requested(self) -> None:
        for app in (self.builtin, self.external):
            for mode, flag in (("show", "--show-output"), ("nocapture", "--nocapture")):
                for via_env in (False, True):
                    with self.subTest(app=app.name, mode=mode, via_env=via_env):
                        result = self.run_make(
                            app, ("unit",),
                            assignments=() if via_env else (f"TEST_OUTPUT={mode}",),
                            extra_env={"TEST_OUTPUT": mode} if via_env else None,
                        )
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        recorded = self.events(result)
                        self.assertEqual([event["arguments"][4:] for event in recorded], [
                            ["test", "--release", "--locked", "--all-targets", "--", flag],
                            ["test", "--release", "--locked", "-p", "seeddesk-app-commons", "--", flag],
                        ])
                        self.assertEqual([event["test_output_env"] for event in recorded], [None, None])

        # Clippy beside unit keeps clippy untouched while passing the flag to unit.
        combined = self.run_make(self.builtin, ("clippy", "unit"), assignments=("TEST_OUTPUT=show",))
        self.assertEqual(combined.returncode, 0, combined.stdout + combined.stderr)
        self.assertEqual([event["arguments"][4:] for event in self.events(combined)], [
            ["clippy", "--release", "--all-targets", "--locked", "--", "-D", "warnings"],
            ["test", "--release", "--locked", "--all-targets", "--", "--show-output"],
            ["test", "--release", "--locked", "-p", "seeddesk-app-commons", "--", "--show-output"],
        ])

        # Explicit debug-test also honors TEST_OUTPUT and stays clean by default.
        for assignments, tail in (((), []), (("TEST_OUTPUT=show",), ["--", "--show-output"]),
                                  (("TEST_OUTPUT=nocapture",), ["--", "--nocapture"])):
            with self.subTest(goal="debug-test", assignments=assignments):
                result = self.run_make(self.builtin, ("debug-test",), assignments=assignments)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual([event["arguments"][4:] for event in self.events(result)], [
                    ["test", "--profile=test", "--all-targets", "--locked", *tail],
                ])

        # An invocation that already has a libtest separator does not receive a duplicate `--`.
        atomic_file.write_text(self.builtin / "TestJobDefinitions.json", json.dumps({
            "standard_jobs": {"unit": ["--all-targets -- smoke"]},
        }))
        result = self.run_make(self.builtin, ("unit",), assignments=("TEST_OUTPUT=show",))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual([event["arguments"][4:] for event in self.events(result)], [
            ["test", "--release", "--locked", "--all-targets", "--", "smoke", "--show-output"],
        ])

    def test_invalid_or_gate_test_output_values_are_refused(self) -> None:
        for invalid in ("1", "--show-output", "--nocapture", "bogus", "show nocapture",
                        "$(shell echo pwned)", "show; echo pwned"):
            for via_env in (False, True):
                with self.subTest(invalid=invalid, via_env=via_env):
                    result = self.run_make(
                        self.builtin, ("unit",),
                        assignments=() if via_env else (f"TEST_OUTPUT={invalid}",),
                        extra_env={"TEST_OUTPUT": invalid} if via_env else None,
                    )
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("TEST_OUTPUT must be empty, show, or nocapture", result.stderr)
                    self.assertEqual(self.events(result), [])

        for goals in (("test-all",), ("all",), ()):
            with self.subTest(gate_goals=goals):
                refused = self.run_make(self.builtin, goals, assignments=("TEST_OUTPUT=show",))
                self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                self.assertIn("diagnostic-only", refused.stderr)
                self.assertEqual(self.events(refused), [])

        # Non-test command-line usage is refused; ambient environment on build is ignored.
        non_test = self.run_make(self.builtin, ("build",), assignments=("TEST_OUTPUT=show",))
        self.assertNotEqual(non_test.returncode, 0, non_test.stdout + non_test.stderr)
        self.assertIn("applies only to unit, test, and debug-test", non_test.stderr)
        self.assertEqual(self.events(non_test), [])

        ambient_clippy = self.run_make(self.builtin, ("clippy",), extra_env={"TEST_OUTPUT": "show"})
        self.assertEqual(ambient_clippy.returncode, 0, ambient_clippy.stdout + ambient_clippy.stderr)
        self.assertEqual([event["test_output_env"] for event in self.events(ambient_clippy)], [None])

        # Internal flag variable cannot be spoofed from the command line.
        spoofed = self.run_make(self.builtin, ("unit",), assignments=("APP_UNIT_OUTPUT_FLAG=--nocapture",))
        self.assertEqual(spoofed.returncode, 0, spoofed.stdout + spoofed.stderr)
        self.assertEqual([event["arguments"][4:] for event in self.events(spoofed)], [
            ["test", "--release", "--locked", "--all-targets"],
            ["test", "--release", "--locked", "-p", "seeddesk-app-commons"],
        ])

        # An app Makefile may not bake TEST_OUTPUT in.
        atomic_file.write_text(self.builtin / "Makefile", "TEST_OUTPUT := show\n" + app_fixture.STANDARD_MAKEFILE)
        baked = self.run_make(self.builtin, ("unit",))
        self.assertNotEqual(baked.returncode, 0, baked.stdout + baked.stderr)
        self.assertIn("not in a Makefile", baked.stderr)
        self.assertEqual(self.events(baked), [])


class AppUnitOutputEndToEndTests(unittest.TestCase):
    """Real app.mk -> cargo.sh -> app_api.py -> rust_test_runtime.py execution."""

    def test_passing_unit_test_markers_surface_only_with_opt_in_test_output(self) -> None:
        from dependency_security_attempt import descriptor_clear_of_the_locator
        from dependency_test_support import make_sealed_memfd, write_attempt_project
        from test_dependency_security import real_cargo_bound

        temporary = tempfile.TemporaryDirectory(prefix="app-unit-output-")
        self.addCleanup(temporary.cleanup)
        workspace = Path(temporary.name).resolve()
        root = workspace / "SeedDesk"
        root.mkdir()
        write_attempt_project(root)
        # Replace write_attempt_project's exit-0 app_catalog stand-in so
        # test_job_apps.py unit can import app_catalog and print every unit invocation.
        (root / "scripts/app_catalog.py").unlink()
        copy_gate_scripts(root, "app.mk", stand_ins=("cargo.sh",))
        (root / "apps").mkdir(exist_ok=True)
        shutil.copyfile(ROOT / "apps/clippy.toml", root / "apps/clippy.toml")
        app_fixture.offered_checkout(root)
        atomic_file.write_text(root / ".gitignore", "/target/\n/app-repositories/\n")

        # Give seeddesk-banner a local path dev-dependency so `-p seeddesk-banner`
        # exercises standalone shared-crate redirection through app_api.py test-manifest.
        banner = root / "crates/apps/seeddesk-banner"
        (banner / "dev-helper/src").mkdir(parents=True)
        atomic_file.write_text(banner / "dev-helper/Cargo.toml", textwrap.dedent("""\
            [package]
            name = "seeddesk-banner-dev-helper"
            version = "0.1.0"
            edition = "2021"
            publish = false
            """))
        atomic_file.write_text(banner / "dev-helper/src/lib.rs", "pub fn tag() -> &'static str { \"dev\" }\n")
        atomic_file.write_text(banner / "Cargo.toml", textwrap.dedent("""\
            [package]
            name = "seeddesk-banner"
            version = "0.1.0"
            edition = "2021"
            publish = false

            [workspace]

            [dependencies]
            seeddesk-greeting = { path = "../../seeddesk-greeting" }

            [dev-dependencies]
            seeddesk-banner-dev-helper = { path = "dev-helper" }
            """))
        atomic_file.write_text(banner / "src/lib.rs", textwrap.dedent("""\
            pub fn banner() -> String {
                let greeting = seeddesk_greeting::greeting();
                format!("[{greeting}]")
            }

            #[cfg(test)]
            mod tests {
                #[test]
                fn passing_shared_diagnostic_prints_both_streams() {
                    println!("SYNTHETIC_SHARED_STDOUT_MARKER_{}", seeddesk_banner_dev_helper::tag());
                    eprintln!("SYNTHETIC_SHARED_STDERR_MARKER_{}", seeddesk_banner_dev_helper::tag());
                    assert_eq!(super::banner(), "[hello]");
                }
            }
            """))

        # External repository app outside SeedDesk's checkout.
        repo = workspace / "garden"
        app = repo / "notes"
        (app / "src").mkdir(parents=True)
        atomic_file.write_text(app / "seeddesk-app.toml", textwrap.dedent("""\
            schema = 1
            id = "notes"
            title = "Notes"
            description = "Fixture app"
            keywords = ["notes"]
            binary = "notes"
            width = 640
            height = 480
            """))
        atomic_file.write_text(app / "Makefile", app_fixture.STANDARD_MAKEFILE)
        atomic_file.write_text(app / "TestJobDefinitions.json", json.dumps({
            "standard_jobs": {"unit": ["--all-targets", "-p seeddesk-banner"]},
        }))
        atomic_file.write_text(app / "Cargo.toml", textwrap.dedent(f"""\
            [package]
            name = "notes"
            version = "0.1.0"
            edition = "2021"
            publish = false

            [workspace]

            [dependencies]
            seeddesk-banner = {app_fixture.INTERFACE}
            """))
        atomic_file.write_text(app / "src/main.rs", textwrap.dedent("""\
            fn main() {
                println!("{}", seeddesk_banner::banner());
            }

            #[cfg(test)]
            mod tests {
                #[test]
                fn passing_app_diagnostic_prints_both_streams() {
                    println!("SYNTHETIC_APP_STDOUT_MARKER");
                    eprintln!("SYNTHETIC_APP_STDERR_MARKER");
                    assert_eq!(seeddesk_banner::banner(), "[hello]");
                }
            }
            """))

        # Generate offline lockfiles for the standalone shared crate and external app.
        toolchain = rust_toolchain.checkout_toolchain(ROOT)
        lock_env = {
            "HOME": os.environ.get("HOME", "/tmp"),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home()),
            "RUSTUP_TOOLCHAIN": toolchain,
            "CARGO_NET_OFFLINE": "true",
            "CARGO_HTTP_PROXY": "http://127.0.0.1:9",
        }
        shared_home = workspace / "shared-lock-home"
        shared_home.mkdir()
        lock_shared = fixture_run(
            [*rust_toolchain.rustup_command(), "run", toolchain, "cargo", "generate-lockfile",
             "--offline", "--manifest-path", os.fspath(banner / "Cargo.toml")],
            cwd="/", env={**lock_env, "CARGO_HOME": os.fspath(shared_home)},
            capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(lock_shared.returncode, 0, lock_shared.stdout + lock_shared.stderr)

        app_home = workspace / "app-lock-home"
        app_home.mkdir()
        app_api.prepare_cargo_home(root, app / "Cargo.toml", app_home, source_only=True)
        lock_app = fixture_run(
            [*rust_toolchain.rustup_command(), "run", toolchain, "cargo", "generate-lockfile",
             "--offline", "--manifest-path", os.fspath(app / "Cargo.toml")],
            cwd="/", env={**lock_env, "CARGO_HOME": os.fspath(app_home)},
            capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(lock_app.returncode, 0, lock_app.stdout + lock_app.stderr)

        app_fixture.AppMakefileTests.commit(root)
        app_fixture.AppMakefileTests.commit(repo)
        host_repositories = write_host_repositories(workspace / "repositories.json", [("garden", repo, None)])

        base_env = {key: value for key, value in os.environ.items() if key not in (
            "CARGO", "CARGO_TARGET_DIR", "SEEDDESK_APP_TARGET_DIR", "TEST_OUTPUT",
            "MAKEFLAGS", "MAKELEVEL", "MFLAGS", "GIT_DIR", "GIT_WORK_TREE",
        )}
        base_env.update({
            "GIT_CEILING_DIRECTORIES": os.fspath(workspace),
            "SEEDDESK_ROOT": os.fspath(root),
            app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_repositories),
            "SEEDDESK_RESOURCE_CLASS": "background",
            "SEEDDESK_GATE_PROGRESS_DIRECTORY": "",
            "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": "",
            "RUST_TEST_NOCAPTURE": "1",
        })

        markers = (
            "SYNTHETIC_APP_STDOUT_MARKER",
            "SYNTHETIC_APP_STDERR_MARKER",
            "SYNTHETIC_SHARED_STDOUT_MARKER_dev",
            "SYNTHETIC_SHARED_STDERR_MARKER_dev",
        )

        # 1. Default unit run keeps passing output hidden even with ambient RUST_TEST_NOCAPTURE=1.
        default_run = fixture_run(
            ["/usr/bin/make", "--no-print-directory", "-C", os.fspath(app), "unit"],
            env=base_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(default_run.returncode, 0, default_run.stdout + default_run.stderr)
        self.assertIn("passing_app_diagnostic_prints_both_streams ... ok", default_run.stdout)
        self.assertIn("passing_shared_diagnostic_prints_both_streams ... ok", default_run.stdout)
        for marker in markers:
            self.assertNotIn(marker, default_run.stdout + default_run.stderr)

        # 2. TEST_OUTPUT=show prints captured stdout and stderr from passing app and redirected shared tests.
        show_run = fixture_run(
            ["/usr/bin/make", "--no-print-directory", "-C", os.fspath(app), "unit", "TEST_OUTPUT=show"],
            env=base_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(show_run.returncode, 0, show_run.stdout + show_run.stderr)
        for marker in markers:
            self.assertIn(marker, show_run.stdout)

        # 3. TEST_OUTPUT=nocapture streams passing stdout and stderr live.
        nocapture_run = fixture_run(
            ["/usr/bin/make", "--no-print-directory", "-C", os.fspath(app), "unit", "TEST_OUTPUT=nocapture"],
            env=base_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(nocapture_run.returncode, 0, nocapture_run.stdout + nocapture_run.stderr)
        self.assertIn("SYNTHETIC_APP_STDOUT_MARKER", nocapture_run.stdout)
        self.assertIn("SYNTHETIC_APP_STDERR_MARKER", nocapture_run.stderr)
        self.assertIn("SYNTHETIC_SHARED_STDOUT_MARKER_dev", nocapture_run.stdout)
        self.assertIn("SYNTHETIC_SHARED_STDERR_MARKER_dev", nocapture_run.stderr)

        # 4. Coordinated shared-test receipt skips default `-p seeddesk-banner`,
        #    while extra diagnostic libtest flags are neither skipped nor misread.
        admitted_manifest = root / "app-repositories/garden/notes/Cargo.toml"
        receipt_payload = "\n".join((
            app_catalog.APP_SHARED_TEST_RECEIPT_VERSION,
            os.fspath(admitted_manifest),
            "seeddesk-banner",
            "",
        )).encode("utf-8")
        receipt_fd = descriptor_clear_of_the_locator(
            make_sealed_memfd("shared-test-receipt", receipt_payload, app_catalog.MEMFD_REQUIRED_SEALS)
        )
        self.addCleanup(os.close, receipt_fd)
        receipt_path = f"/proc/{os.getpid()}/fd/{receipt_fd}"
        target = root / "target/seeddesk-app-diagnostics/notes"

        skipped = fixture_run(
            [os.fspath(root / "scripts/cargo.sh"),
             "--app-shared-test-receipt-path", receipt_path,
             "--manifest-path", os.fspath(app / "Cargo.toml"),
             "--target-dir", os.fspath(target),
             "test", "--release", "--locked", "-p", "seeddesk-banner"],
            cwd=root, env=base_env, pass_fds=(receipt_fd,),
            capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(skipped.returncode, 0, skipped.stdout + skipped.stderr)
        self.assertIn("Shared package seeddesk-banner already passed", skipped.stdout)

        diagnostic = fixture_run(
            [os.fspath(root / "scripts/cargo.sh"),
             "--app-shared-test-receipt-path", receipt_path,
             "--manifest-path", os.fspath(app / "Cargo.toml"),
             "--target-dir", os.fspath(target),
             "test", "--release", "--locked", "-p", "seeddesk-banner", "--", "--show-output"],
            cwd=root, env=base_env, pass_fds=(receipt_fd,),
            capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(diagnostic.returncode, 0, diagnostic.stdout + diagnostic.stderr)
        self.assertNotIn("already passed", diagnostic.stdout)
        self.assertIn("SYNTHETIC_SHARED_STDOUT_MARKER_dev", diagnostic.stdout)
        self.assertIn("SYNTHETIC_SHARED_STDERR_MARKER_dev", diagnostic.stdout)


if __name__ == "__main__":
    unittest.main()
