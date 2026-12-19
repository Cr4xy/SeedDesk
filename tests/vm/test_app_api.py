"""Tests `scripts/app_api.py` (relocatable app builds via `scripts/cargo.sh` and plain Cargo against
a moved checkout, matching asset-repo release workflows); individual app Makefiles are verified by
`scripts/app_checks.py` (`check-app-<id>`).
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import pwd
import re
import shutil
import subprocess
import sys
import textwrap
import unittest

_TESTS_VM = os.fspath(Path(__file__).resolve().parent)
if _TESTS_VM not in sys.path:
    sys.path.insert(0, _TESTS_VM)
from gate_script_fixture import copy_gate_scripts  # noqa: E402
from repo_test_support import clean_environ, read_json, temp_dir, write_file, write_json  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_api  # noqa: E402
import rust_toolchain  # noqa: E402
import test_job_apps  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402

INTERFACE = '{ version = "*", registry = "seeddesk-app-api" }'
# The header every app's Makefile begins with (`scripts/app.mk` shows it).
STANDARD_MAKEFILE = """\
ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
include $(SEEDDESK_ROOT)/scripts/app.mk
"""


def write(path: Path, text: str) -> None:
    write_file(path, textwrap.dedent(text))


def snapshot(directory: Path) -> dict[str, bytes]:
    return {path.relative_to(directory).as_posix(): path.read_bytes()
            for path in sorted(directory.rglob("*")) if path.is_file()}


def offered_checkout(root: Path) -> None:
    """The part of a SeedDesk-shaped checkout the interface reads: the offered
    list and two offered crates, the second reaching the first by path."""
    write_json(root / "TestJobDefinitions.json", {"app_api_crates": ["seeddesk-banner", "seeddesk-greeting"]})
    write(root / "crates/seeddesk-greeting/Cargo.toml", """\
        [package]
        name = "seeddesk-greeting"
        version = "0.1.0"
        edition = "2021"
        publish = false

        [workspace]
        """)
    write(root / "crates/seeddesk-greeting/src/lib.rs", """\
        pub fn greeting() -> &'static str {
            "hello"
        }
        """)
    write(root / "crates/apps/seeddesk-banner/Cargo.toml", """\
        [package]
        name = "seeddesk-banner"
        version = "0.1.0"
        edition = "2021"
        publish = false

        [workspace]

        [dependencies]
        seeddesk-greeting = { path = "../../seeddesk-greeting" }
        """)
    write(root / "crates/apps/seeddesk-banner/src/lib.rs", """\
        pub fn banner() -> String {
            let greeting = seeddesk_greeting::greeting();
            format!("[{greeting}]")
        }

        pub fn notices() -> &'static str {
            include_str!(env!("SEEDDESK_APP_NOTICE_INVENTORY"))
        }
        """)


def demo_app(directory: Path, *, extra_source: str = "") -> None:
    """An app naming both offered crates from the interface. Its notices are
    read from its lockfile once it has one."""
    write(directory / "seeddesk-app.toml", "")
    write(directory / "Cargo.toml", f"""\
        [package]
        name = "demo"
        version = "0.1.0"
        edition = "2021"
        publish = false

        [workspace]

        [dependencies]
        seeddesk-banner = {INTERFACE}
        seeddesk-greeting = {INTERFACE}

        [lints.clippy]
        all = {{ level = "deny", priority = -1 }}
        """)
    write(directory / "src/main.rs", """\
        fn main() {
            println!("{}", seeddesk_banner::banner());
        }

        #[cfg(test)]
        mod tests {
            #[test]
            fn the_banner_greets_through_the_crate_it_shares() {
                let greeting = seeddesk_greeting::greeting();
                assert_eq!(seeddesk_banner::banner(), format!("[{greeting}]"));
            }

            #[test]
            fn the_shared_crate_carries_the_app_s_own_notices() {
                assert!(seeddesk_banner::notices().contains(r#""scope": "demo""#));
            }
        }
        """ + extra_source)


class InterfaceConfigurationTests(unittest.TestCase):

    def setUp(self) -> None:
        directory = temp_dir(self, prefix="app-api-")
        self.root = directory / "checkout"
        offered_checkout(self.root)
        self.home = directory / "cargo-home"
        self.home.mkdir()

    def prepare_config(self, manifest: Path, home: Path | None = None) -> str:
        target = self.home if home is None else home
        app_api.prepare_cargo_home(self.root, manifest, target)
        return (target / "config.toml").read_text(encoding="utf-8")

    def run_cli(self, *args: str, cwd: Path | None = None, isolated: bool = False) -> subprocess.CompletedProcess:
        flags = ["-I", "-B"] if isolated else ["-B"]
        result = subprocess.run(
            [sys.executable, *flags, os.fspath(ROOT / "scripts/app_api.py"), *args],
            cwd=cwd, check=False, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def test_dev_dependencies_select_the_shared_packages_own_locked_test_workspace(self) -> None:
        shared = self.root / "crates/apps/seeddesk-banner/Cargo.toml"
        app = self.root / "apps/demo/Cargo.toml"
        self.assertIsNone(app_api.standalone_test_manifest(self.root, "seeddesk-banner"))
        for table in ("dev-dependencies", "target.'cfg(unix)'.dev-dependencies"):
            with self.subTest(table=table):
                write(shared, '[package]\nname="seeddesk-banner"\nversion="0.1.0"\n[workspace]\n'
                      f'[{table}]\nhelper="1"\n')
                self.assertEqual(app_api.standalone_test_manifest(self.root, "seeddesk-banner"), shared)
                with self.assertRaisesRegex(app_api.InterfaceError, "needs its own test lockfile"):
                    app_api.test_manifest(self.root, app, ["-p", "seeddesk-banner"])
                write(shared.with_name("Cargo.lock"), "version = 4\n")
                for selection in (["-p", "seeddesk-banner"], ["--package=seeddesk-banner"], ["-pseeddesk-banner"],
                                  ["-p", "seeddesk-banner", "--", "--show-output"],
                                  ["-p", "seeddesk-banner", "--", "--nocapture"]):
                    self.assertEqual(app_api.test_manifest(self.root, app, selection), shared)
                for selection in (["-p", "seeddesk-banner", "-p", "demo"],
                                  ["--workspace", "-p", "seeddesk-banner"]):
                    with self.assertRaisesRegex(app_api.InterfaceError, "separately from other packages"):
                        app_api.test_manifest(self.root, app, selection)
                for flag in ("--all-features", "--no-default-features", "--features=color", "-Fcolor"):
                    with self.assertRaisesRegex(app_api.InterfaceError, "select features.*own test workspace"):
                        app_api.test_manifest(self.root, app, ["-p", "seeddesk-banner", flag])
                    self.assertEqual(app_api.test_manifest(self.root, shared, ["-p", "seeddesk-banner", flag]), shared)
                self.assertEqual(app_api.test_manifest(self.root, app, ["--all-targets"]), app)
                self.assertEqual(app_api.test_manifest(self.root, app, ["-p", "demo"]), app)
                self.assertEqual(app_api.test_manifest(self.root, app, ["--", "-p", "seeddesk-banner"]), app)
                shared.with_name("Cargo.lock").unlink()

    def test_every_offered_crate_is_found_by_its_package_name(self) -> None:
        self.assertEqual(app_api.offered(self.root), {
            "seeddesk-banner": self.root / "crates/apps/seeddesk-banner",
            "seeddesk-greeting": self.root / "crates/seeddesk-greeting",
        })
        write_json(self.root / "TestJobDefinitions.json", {"app_api_crates": ["seeddesk-gone"]})
        with self.assertRaisesRegex(app_api.InterfaceError, "offers apps seeddesk-gone in 'app_api_crates', "
                                                           "but no package below crates or crates/apps"):
            app_api.offered(self.root)

    def test_every_seeddesk_package_an_app_graph_can_hold_is_listed_offered_or_not(self) -> None:
        # The checked test policy names each of them in an app's graph, where
        # they are patched path packages rather than workspace members.
        write(self.root / "crates/seeddesk-reached/Cargo.toml", """\
            [package]
            name = "seeddesk-reached"
            version = "0.1.0"
            edition = "2021"
            """)
        self.assertEqual(app_api.packages(self.root), {
            "seeddesk-greeting": self.root / "crates/seeddesk-greeting",
            "seeddesk-reached": self.root / "crates/seeddesk-reached",
            "seeddesk-banner": self.root / "crates/apps/seeddesk-banner",
        })
        listed = self.run_cli("packages", "--root", os.fspath(self.root), isolated=True)
        self.assertEqual(listed.stdout.split(), ["seeddesk-greeting", "seeddesk-reached", "seeddesk-banner"])

    def test_only_the_crates_the_app_names_are_patched(self) -> None:
        # Cargo writes a `[[patch.unused]]` entry into the lockfile for every
        # patch the graph leaves unused, so patching everything offered would
        # tie each app's lockfile to the whole list.
        app = self.root / "apps/demo"
        write(app / "Cargo.toml", f"""\
            [package]
            name = "demo"
            version = "0.1.0"

            [dependencies]
            seeddesk-greeting = {INTERFACE}
            serde = "1"
            """)
        configuration = self.prepare_config(app / "Cargo.toml")
        self.assertIn(f'"seeddesk-greeting" = {{ path = "{self.root / "crates/seeddesk-greeting"}" }}',
                      configuration)
        self.assertNotIn("seeddesk-banner", configuration)
        # The registry itself is a placeholder nobody answers, replaced by an
        # empty local registry, so Cargo never asks the placeholder anything.
        self.assertIn('index = "sparse+https://seeddesk.invalid/app-api/"', configuration)
        self.assertIn(f'local-registry = "{self.home / "seeddesk-app-api-registry"}"', configuration)
        self.assertTrue((self.home / "seeddesk-app-api-registry/index").is_dir())
        self.assertEqual(list((self.home / "seeddesk-app-api-registry/index").iterdir()), [])

    def test_a_carried_copy_is_patched_into_every_graph_holding_its_crate_and_no_other(self) -> None:
        # The shared window shell builds on SeedDesk's copy of the toolkit, so
        # every graph a SeedDesk package brings the toolkit into takes that
        # one copy, and a graph without it carries no unused patch.
        copy = self.root / "third-party/smithay-client-toolkit"
        write(self.root / "Cargo.toml", """\
            [package]
            name = "seeddesk"
            version = "0.1.0"

            [patch.crates-io]
            smithay = { path = "third-party/smithay" }
            smithay-client-toolkit = { path = "third-party/smithay-client-toolkit" }
            """)
        write_json(self.root / "TestJobDefinitions.json",
                   {"app_api_crates": ["seeddesk-banner", "seeddesk-greeting", "seeddesk-plain"]})
        greeting = self.root / "crates/seeddesk-greeting/Cargo.toml"
        write(greeting, greeting.read_text(encoding="utf-8")
              + '\n[target.\'cfg(unix)\'.dependencies]\n'
                'toolkit = { version = "=0.21.1", package = "smithay-client-toolkit", optional = true }\n')
        write(self.root / "crates/seeddesk-plain/Cargo.toml", """\
            [package]
            name = "seeddesk-plain"
            version = "0.1.0"

            [dev-dependencies]
            smithay-client-toolkit = "=0.21.1"
            """)
        patch = f'[patch.crates-io]\n"smithay-client-toolkit" = {{ path = "{copy}" }}\n'
        for names, carried in ((["seeddesk-banner"], True), (["seeddesk-greeting"], True),
                               (["seeddesk-plain"], False), (["seeddesk-plain", "seeddesk-banner"], True)):
            with self.subTest(names=names):
                app = self.root / "apps/demo"
                write(app / "Cargo.toml", '[package]\nname = "demo"\nversion = "0.1.0"\n\n[dependencies]\n'
                      + "".join(f"{name} = {INTERFACE}\n" for name in names))
                configuration = self.prepare_config(app / "Cargo.toml")
                # Banner reaches the toolkit only through greeting, by path;
                # plain's dev dependency is never built in an app's graph.
                self.assertEqual(patch in configuration, carried, configuration)
                self.assertEqual("[patch.crates-io]" in configuration, carried, configuration)
                # Only the carried crates: the root's other patches stay its own.
                self.assertNotIn("third-party/smithay\"", configuration)
        self.assertEqual(set(app_api.reached(self.root, ["seeddesk-banner"])),
                         {"seeddesk-banner", "seeddesk-greeting"})

        write(self.root / "Cargo.toml", '[patch.crates-io]\n'
              'smithay-client-toolkit = { path = "../elsewhere/smithay-client-toolkit" }\n')
        with self.assertRaisesRegex(app_api.InterfaceError, "no directory below third-party/"):
            app_api.carried(self.root, ["seeddesk-banner"])
        (self.root / "Cargo.toml").unlink()
        self.assertEqual(app_api.carried(self.root, ["seeddesk-banner"]), {})

    def test_the_app_s_directory_below_the_checkout_is_named_for_its_locations(self) -> None:
        # seeddesk-app-commons names an app's own files by the app's directory
        # below the checkout; a build compiling through Cargo alone takes it
        # from here, as a repository app is reached: through its link.
        manifest = f"""\
            [package]
            name = "demo"
            version = "0.1.0"

            [dependencies]
            seeddesk-greeting = {INTERFACE}
            """
        write(self.root / "apps/demo/Cargo.toml", manifest)
        repository = self.root.parent / "garden"
        write(repository / "demo/Cargo.toml", manifest)
        (self.root / "app-repositories").mkdir()
        (self.root / "app-repositories/garden").symlink_to(repository, target_is_directory=True)
        outside = self.root.parent / "elsewhere/demo"
        write(outside / "Cargo.toml", manifest)
        for app, directory in ((self.root / "apps/demo", "apps/demo"),
                               (self.root / "app-repositories/garden/demo", "app-repositories/garden/demo"),
                               (outside, None)):
            with self.subTest(directory):
                configuration = self.prepare_config(app / "Cargo.toml")
                if directory is None:
                    self.assertNotIn("SEEDDESK_PACKAGE_DIRECTORY", configuration)
                    self.assertNotIn("SEEDDESK_SOURCE_DIRECTORY", configuration)
                else:
                    self.assertIn(
                        f'[env]\nSEEDDESK_PACKAGE_DIRECTORY = "{directory}"\n'
                        f'SEEDDESK_SOURCE_DIRECTORY = "{directory}"\n',
                        configuration,
                    )

    def test_the_app_s_notice_inventory_is_exported_and_named_wherever_the_cargo_home_lies(self) -> None:
        # `seeddesk-app-toolkit`'s About window embeds the notice inventory via Cargo-home env, so
        # plain Cargo builds work; the exported path must be identical across the fresh Cargo homes
        # `scripts/cargo.sh` creates so the About window isn't recompiled.
        app = self.root / "apps/demo"
        demo_app(app)
        # Path packages alone: their notices need no crate archive.
        write(app / "Cargo.lock", """\
            version = 4

            [[package]]
            name = "demo"
            version = "0.1.0"
            dependencies = [
             "seeddesk-banner",
             "seeddesk-greeting",
            ]
            """)
        exported = self.root / "target/seeddesk-app-notices/demo/inventory.json"
        for home in (self.home, self.home.parent / "another-home"):
            with self.subTest(home=home):
                configuration = self.prepare_config(app / "Cargo.toml", home)
                self.assertIn(f'\nSEEDDESK_APP_NOTICE_INVENTORY = "{exported}"\n', configuration)
                inventory = read_json(exported)
                self.assertEqual((inventory["schema"], inventory["scope"], inventory["crates"]), (2, "demo", []))
        self.run_cli("cargo-home", "--root", ".", "--manifest", "apps/demo/Cargo.toml",
                     "--cargo-home", os.fspath(self.home.absolute()), cwd=self.root)
        self.assertIn(f'SEEDDESK_APP_NOTICE_INVENTORY = "{self.root.resolve() / exported.relative_to(self.root)}"',
                      (self.home / "config.toml").read_text(encoding="utf-8"))
        plain = self.root / "apps/plain"
        write(plain / "Cargo.toml", f"""\
            [package]
            name = "plain"
            version = "0.1.0"

            [dependencies]
            seeddesk-greeting = {INTERFACE}
            """)
        self.assertNotIn("SEEDDESK_APP_NOTICE_INVENTORY", self.prepare_config(plain / "Cargo.toml"))
        self.assertFalse((self.root / "target/seeddesk-app-notices/plain").exists())
        write(app / "Cargo.lock", """\
            version = 4

            [[package]]
            name = "unreadable"
            version = "1.0.0"
            source = "registry+https://github.com/rust-lang/crates.io-index"
            checksum = "not-a-checksum"
            """)
        with self.assertRaisesRegex(app_api.InterfaceError, "cannot export the third-party notices of"):
            app_api.prepare_cargo_home(self.root, app / "Cargo.toml", self.home)

    def test_a_relative_root_still_patches_each_crate_by_its_absolute_directory(self) -> None:
        # Cargo reads a relative path in a Cargo home's configuration against
        # the home's parent directory, so `cargo-home --root .` once wrote
        # patches that named nothing unless the home sat in the checkout.
        write(self.root / "apps/demo/Cargo.toml", f"""\
            [package]
            name = "demo"
            version = "0.1.0"

            [dependencies]
            seeddesk-greeting = {INTERFACE}
            """)
        self.run_cli("cargo-home", "--root", ".", "--manifest", "apps/demo/Cargo.toml",
                     "--cargo-home", os.fspath(self.home.absolute()), cwd=self.root)
        configuration = (self.home / "config.toml").read_text(encoding="utf-8")
        self.assertIn(
            f'"seeddesk-greeting" = {{ path = "{self.root.resolve() / "crates/seeddesk-greeting"}" }}',
            configuration)

    def test_the_app_s_own_packages_are_followed_and_nothing_outside_it(self) -> None:
        app = self.root / "apps/demo"
        write(app / "Cargo.toml", f"""\
            [package]
            name = "demo"
            version = "0.1.0"

            [workspace]
            members = ["member"]

            [dependencies]
            probe = {{ path = "probe" }}
            outside = {{ path = "../../crates/seeddesk-greeting" }}

            [target.'cfg(unix)'.dev-dependencies]
            renamed = {{ version = "*", registry = "seeddesk-app-api", package = "seeddesk-greeting" }}
            """)
        write(app / "probe/Cargo.toml", f"""\
            [package]
            name = "demo-probe"
            version = "0.1.0"

            [build-dependencies]
            seeddesk-banner = {INTERFACE}
            """)
        write(app / "member/Cargo.toml", f"""\
            [package]
            name = "demo-member"
            version = "0.1.0"

            [dependencies]
            seeddesk-gone = {INTERFACE}
            """)
        self.assertEqual(app_api.named(app / "Cargo.toml"),
                         ("seeddesk-greeting", "seeddesk-gone", "seeddesk-banner"))
        with self.assertRaisesRegex(app_api.InterfaceError, "names seeddesk-gone from SeedDesk's app interface, "
                                                           "which offers only what TestJobDefinitions.json "
                                                           "lists in 'app_api_crates'"):
            app_api.prepare_cargo_home(self.root, app / "Cargo.toml", self.home)
        self.assertFalse((self.home / "config.toml").exists())

    def test_an_app_that_names_nothing_needs_no_offered_list(self) -> None:
        app = self.root / "apps/plain"
        write(app / "Cargo.toml", '[package]\nname = "plain"\nversion = "0.1.0"\n')
        (self.root / "TestJobDefinitions.json").unlink()
        self.assertNotIn("path =", self.prepare_config(app / "Cargo.toml"))

    def test_workspace_dependencies_are_refused_before_configuration(self) -> None:
        app = self.root / "apps/demo"
        for extra in ('[workspace.dependencies]\n',
                      '[workspace.dependencies]\nseeddesk-greeting = ' + INTERFACE,
                      '[dependencies]\nseeddesk-greeting = { workspace = true }',
                      '[dev-dependencies]\nordinary = { workspace = true }',
                      '[target.\'cfg(unix)\'.build-dependencies]\nordinary = { workspace = true }'):
            for member in (False, True):
                with self.subTest(extra=extra, member=member):
                    root = '[package]\nname = "demo"\nversion = "0.1.0"\n'
                    if member:
                        write(app / "Cargo.toml", root + '[workspace]\nmembers = ["member"]\n')
                        write(app / "member/Cargo.toml", root.replace('"demo"', '"member"') + extra)
                    else:
                        write(app / "Cargo.toml", root + extra)
                    with self.assertRaisesRegex(app_api.InterfaceError, "declares every dependency directly") as caught:
                        app_api.configuration(self.root, app / "Cargo.toml", self.home / "registry")
                    self.assertIn('name = { version = "*", registry = "seeddesk-app-api" }', str(caught.exception))


class SuppliedEnvironmentTests(unittest.TestCase):

    COMPILE_TIME = re.compile(r'\b(?:option_)?env!\s*\(\s*"([A-Za-z_][A-Za-z0-9_]*)"')
    BUILD_SCRIPT = re.compile(r"cargo::?rustc-env=([A-Za-z_][A-Za-z0-9_]*)=")

    def test_each_variable_comes_from_the_package_s_build_script_or_the_cargo_home(self) -> None:
        # An app built outside scripts/cargo.sh, such as an asset repository's
        # release workflow, runs `app_api.py cargo-home` and then plain Cargo:
        # a variable only the wrapper set stopped those builds once already.
        unsupplied = []
        for directory in app_api.packages(ROOT).values():
            build = directory / "build.rs"
            set_by_build = set(self.BUILD_SCRIPT.findall(build.read_text(encoding="utf-8"))) \
                if build.is_file() else set()
            for source in sorted(directory.rglob("*.rs")):
                for name in self.COMPILE_TIME.findall(source.read_text(encoding="utf-8")):
                    if (name == "CARGO" or name.startswith("CARGO_") or name == "OUT_DIR"
                            or name in set_by_build or name in app_api.SUPPLIED_ENVIRONMENT):
                        continue
                    unsupplied.append(f"{source.relative_to(ROOT)}: {name}")
        self.assertEqual(unsupplied, [], "set each of these in the package's build script, or in "
                                         "scripts/app_api.py's Cargo home configuration and SUPPLIED_ENVIRONMENT")
        # The scan sees what it guards: the notice inventory About reads.
        self.assertIn("SEEDDESK_APP_NOTICE_INVENTORY", self.COMPILE_TIME.findall(
            (ROOT / "crates/apps/seeddesk-app-window/src/about.rs").read_text(encoding="utf-8")))


class MovableAppTests(unittest.TestCase):

    def environment(self, home: Path, target: Path, clippy: Path) -> dict[str, str]:
        account = pwd.getpwuid(os.getuid())
        return {
            "HOME": account.pw_dir,
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "CARGO_HOME": os.fspath(home),
            "CARGO_TARGET_DIR": os.fspath(target),
            "CLIPPY_CONF_DIR": os.fspath(clippy),
            # A Merge Manager validation builds with its protected install,
            # which the account's own store need not hold.
            "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home()),
            "RUSTUP_TOOLCHAIN": rust_toolchain.checkout_toolchain(ROOT),
            # Nothing may reach the network, the placeholder least of all.
            "CARGO_NET_OFFLINE": "true",
            "CARGO_HTTP_PROXY": "http://127.0.0.1:9",
        }

    def cargo(self, environment: dict[str, str], *arguments: str) -> subprocess.CompletedProcess:
        from test_dependency_security import fixture_run, real_cargo_bound

        return fixture_run([*rust_toolchain.rustup_command(), "run", environment["RUSTUP_TOOLCHAIN"], "cargo", *arguments],
                           cwd="/", env=environment, capture_output=True, text=True,
                           timeout=real_cargo_bound())

    def assertSucceeded(self, result: subprocess.CompletedProcess) -> None:  # noqa: N802
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_an_app_copied_out_of_the_checkout_builds_tests_and_lints_against_it_unchanged(self) -> None:
        from test_dependency_security import fixture_run, real_cargo_bound, write_attempt_project

        base = temp_dir(self, prefix="app-api-move-")
        root = base / "checkout"
        root.mkdir()
        write_attempt_project(root)
        (root / "apps").mkdir()
        shutil.copyfile(ROOT / "apps/clippy.toml", root / "apps/clippy.toml")
        offered_checkout(root)
        write(root / ".gitignore", "/target/\n")
        app = root / "apps/demo"
        demo_app(app)
        home = base / "lock-home"
        home.mkdir()
        manifest = os.fspath(app / "Cargo.toml")
        app_api.prepare_cargo_home(root, app / "Cargo.toml", home)
        self.assertSucceeded(self.cargo(self.environment(home, base / "lock-target", root / "apps"),
                                        "generate-lockfile", "--offline", "--manifest-path", manifest))
        committed = (app / "Cargo.lock").read_text(encoding="utf-8")
        # A patched crate is recorded as a path dependency was: name,
        # version, dependencies, and neither a source nor a path.
        self.assertIn('[[package]]\nname = "seeddesk-banner"\nversion = "0.1.0"\n'
                      'dependencies = [\n "seeddesk-greeting",\n]\n', committed)
        self.assertNotIn("source", committed)
        self.assertNotIn(os.fspath(base), committed)
        fixture_run(["git", "add", "."], cwd=root, check=True, capture_output=True)
        fixture_run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "commit", "-qm", "fixture"], cwd=root, check=True, capture_output=True)
        wrapper = dict(os.environ,
                       SEEDDESK_VALIDATION_GATE_LOCK=os.fspath(root / "pool"),
                       # As inside a job the Test Worker Pool admitted: the
                       # wrapper asks no pool.
                       SEEDDESK_TEST_WORKER_CPUS="2",
                       SEEDDESK_RESOURCE_CLASS="background",
                       SEEDDESK_GATE_PROGRESS_DIRECTORY="",
                       SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="")
        for command in (("build", "--release", "--locked", "--offline", "-v"),
                        ("test", "--release", "--locked", "--offline", "-v"),
                        ("clippy", "--release", "--all-targets", "--locked", "--offline", "--",
                         "-D", "warnings")):
            result = fixture_run([os.fspath(root / "scripts/cargo.sh"), "--manifest-path", manifest,
                                  "--target-dir", os.fspath(base / "in-place-target"), *command],
                                 cwd=root, env=wrapper, capture_output=True, text=True,
                                 timeout=real_cargo_bound())
            self.assertSucceeded(result)
            if command[0] != "clippy":
                expected = {"opt-level=1"} if command[0] == "test" else {"opt-level=3"}
                for crate in ("demo", "seeddesk_banner", "seeddesk_greeting"):
                    lines = [line for line in (result.stdout + result.stderr).splitlines()
                             if "Running `" in line and f"--crate-name {crate} " in line]
                    self.assertTrue(lines, (command, crate, result.stderr))
                    self.assertEqual({flag for line in lines for flag in re.findall(r" -C (opt-level=\w+)", line)},
                                     expected, (command, crate))
        self.assertEqual((app / "Cargo.lock").read_text(encoding="utf-8"), committed)

        moved = base / "elsewhere/seeddesk"
        shutil.copytree(root, moved, ignore=lambda directory, names: (
            {".git", "apps"} & set(names) if Path(directory) == root else set()))
        (moved / "apps").mkdir()
        shutil.copyfile(root / "apps/clippy.toml", moved / "apps/clippy.toml")
        copy = base / "an/app/repository/demo"
        shutil.copytree(app, copy)
        before = snapshot(copy)
        home = base / "moved-home"
        home.mkdir()
        app_api.prepare_cargo_home(moved, copy / "Cargo.toml", home)
        environment = self.environment(home, base / "moved-target", moved / "apps")
        copied = os.fspath(copy / "Cargo.toml")
        self.assertSucceeded(self.cargo(environment, "build", "--release", "--locked", "--offline",
                                        "--manifest-path", copied))
        tested = self.cargo(environment, "test", "--release", "--locked", "--offline", "--manifest-path", copied)
        self.assertSucceeded(tested)
        self.assertIn("the_banner_greets_through_the_crate_it_shares ... ok", tested.stdout)
        self.assertIn("the_shared_crate_carries_the_app_s_own_notices ... ok", tested.stdout)
        self.assertSucceeded(self.cargo(environment, "clippy", "--release", "--all-targets", "--locked",
                                        "--offline", "--manifest-path", copied, "--", "-D", "warnings"))
        self.assertEqual(snapshot(copy), before, "building the copy changed one of its files")

        rewritten = base / "another/place/demo"
        shutil.copytree(app, rewritten)
        (rewritten / "Cargo.lock").unlink()
        app_api.prepare_cargo_home(moved, rewritten / "Cargo.toml", home)
        self.assertSucceeded(self.cargo(environment, "generate-lockfile", "--offline", "--manifest-path",
                                        os.fspath(rewritten / "Cargo.toml")))
        self.assertEqual((rewritten / "Cargo.lock").read_text(encoding="utf-8"), committed)

        # SeedDesk's Clippy rules for apps reach the copy too, though no
        # configuration lies above it.
        sleeping = base / "a/third/place/demo"
        shutil.copytree(app, sleeping)
        demo_app(sleeping, extra_source=textwrap.dedent("""\

            pub fn rest() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            """))
        app_api.prepare_cargo_home(moved, sleeping / "Cargo.toml", home)
        refused = self.cargo(environment, "clippy", "--release", "--all-targets", "--locked", "--offline",
                             "--manifest-path", os.fspath(sleeping / "Cargo.toml"), "--", "-D", "warnings")
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("a pause waits for nothing", refused.stderr)

    def test_without_the_interface_cargo_stops_at_the_manifest_and_asks_nobody(self) -> None:
        base = temp_dir(self, prefix="app-api-bare-")
        app = base / "demo"
        demo_app(app)
        home = base / "empty-home"
        home.mkdir()
        result = self.cargo(self.environment(home, base / "target", base), "metadata", "--format-version", "1",
                            "--manifest-path", os.fspath(app / "Cargo.toml"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("registry index was not found in any configuration: `seeddesk-app-api`", result.stderr)


class AppMakefileTests(unittest.TestCase):
    """Every app's Makefile learns where SeedDesk is without naming it."""

    def make(self, directory: Path, *goals: str, ceiling: Path,
             root: Path | None = None) -> subprocess.CompletedProcess:
        # Git looks for a repository no further up than the test's own
        # directory, wherever the runner put it.
        extra = {"GIT_CEILING_DIRECTORIES": os.fspath(ceiling)}
        if root is not None:
            extra["SEEDDESK_ROOT"] = os.fspath(root)
        environment = clean_environ(
            drop_names=("SEEDDESK_ROOT", "MAKEFLAGS", "MAKELEVEL", "MFLAGS"),
            extra=extra,
        )
        return fixture_run(["/usr/bin/make", "--no-print-directory", "-n", "-C", os.fspath(directory), *goals],
                              env=environment, capture_output=True, text=True, timeout=60, check=False)

    @staticmethod
    def commit(repository: Path) -> None:
        for command in (["init", "-q"], ["add", "."], ["-c", "user.name=Fixture", "-c",
                                                       "user.email=fixture@example.invalid", "commit", "-qm",
                                                       "fixture"]):
            subprocess.run(["git", "-C", os.fspath(repository), *command], check=True, capture_output=True)

    def test_outside_a_seeddesk_checkout_the_standard_header_asks_for_seeddesk_root(self) -> None:
        base = temp_dir(self, prefix="app-makefile-")
        directory = base / "demo"
        write_file(directory / "Makefile", STANDARD_MAKEFILE)
        result = self.make(directory, "build", ceiling=base)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with "
                      "SEEDDESK_ROOT set to the SeedDesk checkout that builds it", result.stderr)

    def test_inside_seeddesk_s_checkout_the_app_finds_it_and_elsewhere_it_is_told(self) -> None:
        base = temp_dir(self, prefix="app-makefile-")
        root = base / "checkout"
        (root / "scripts").mkdir(parents=True)
        copy_gate_scripts(root, "app.mk")
        app = root / "apps/demo"
        write_file(app / "Makefile", STANDARD_MAKEFILE)
        self.commit(root)
        found = self.make(app, "notices", ceiling=base)
        self.assertEqual(found.returncode, 0, found.stderr)
        self.assertIn(f'--root "{os.path.realpath(root)}" --app-directory "{os.path.realpath(app)}"',
                      found.stdout)

        # The same app in a repository of its own builds against the
        # checkout it is told about, and names nothing else.
        elsewhere = base / "asset-repository/demo"
        shutil.copytree(app, elsewhere)
        self.commit(elsewhere.parent)
        refused = self.make(elsewhere, "notices", ceiling=base)
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertIn("SEEDDESK_ROOT names no SeedDesk checkout", refused.stderr)
        told = self.make(elsewhere, "notices", ceiling=base, root=root)
        self.assertEqual(told.returncode, 0, told.stderr)
        self.assertIn(f'--root "{root}" --app-directory "{os.path.realpath(elsewhere)}"', told.stdout)


class StandaloneSharedUnitTests(unittest.TestCase):
    """Redirected standalone shared tests enable all features and keep empty-selection refusal."""

    def test_standalone_shared_redirect_enables_all_features_and_keeps_empty_selection_refusal(self) -> None:
        from test_dependency_security import fixture_run, real_cargo_bound, write_project

        base = temp_dir(self, prefix="app-api-standalone-")
        root = base / "checkout"
        root.mkdir()
        fixture_run(["git", "init", "-q", "-b", "main", root], check=True)
        copy_gate_scripts(root, "app.mk", "cargo.sh")
        write_project(root, [])
        (root / "apps").mkdir()
        shutil.copyfile(ROOT / "apps/clippy.toml", root / "apps/clippy.toml")
        write_json(root / "TestJobDefinitions.json", {"app_api_crates": ["seeddesk-banner"]})
        write(root / ".gitignore", "/target/\n")

        write(root / "crates/seeddesk-dev-helper/Cargo.toml", """\
            [package]
            name = "seeddesk-dev-helper"
            version = "0.1.0"
            edition = "2021"
            publish = false

            [workspace]
            """)
        write(root / "crates/seeddesk-dev-helper/src/lib.rs", """\
            pub fn marker() -> &'static str {
                "helper"
            }
            """)

        shared = root / "crates/apps/seeddesk-banner"
        write(shared / "Cargo.toml", """\
            [package]
            name = "seeddesk-banner"
            version = "0.1.0"
            edition = "2021"
            publish = false

            [workspace]

            [features]
            extra = []

            [dev-dependencies]
            seeddesk-dev-helper = { path = "../../seeddesk-dev-helper" }
            """)
        write(shared / "src/lib.rs", """\
            #[cfg(feature = "extra")]
            pub fn enabled() -> &'static str {
                "extra"
            }

            #[cfg(all(feature = "extra", test))]
            mod tests {
                #[test]
                fn feature_gated_shared_test_runs() {
                    assert_eq!(super::enabled(), "extra");
                    assert_eq!(seeddesk_dev_helper::marker(), "helper");
                }
            }
            """)

        app = root / "apps/demo"
        write(app / "Makefile", STANDARD_MAKEFILE)
        write(app / "seeddesk-app.toml", "")
        write_json(app / "TestJobDefinitions.json", {
            "standard_jobs": {
                "unit": ["--all-targets", "-p seeddesk-banner", "-p demo-extra"],
            },
        })
        write(app / "Cargo.toml", """\
            [package]
            name = "demo"
            version = "0.1.0"
            edition = "2021"
            publish = false

            [workspace]
            members = ["crates/demo-extra"]

            [dependencies]
            demo-extra = { path = "crates/demo-extra" }
            seeddesk-banner = { version = "*", registry = "seeddesk-app-api", features = ["extra"] }
            """)
        write(app / "src/main.rs", """\
            fn main() {
                println!("{} {}", seeddesk_banner::enabled(), demo_extra::value());
            }

            #[cfg(test)]
            mod tests {
                #[test]
                fn demo_app_test_runs() {
                    assert_eq!(seeddesk_banner::enabled(), "extra");
                }
            }
            """)
        write(app / "crates/demo-extra/Cargo.toml", """\
            [package]
            name = "demo-extra"
            version = "0.1.0"
            edition = "2021"
            publish = false
            """)
        write(app / "crates/demo-extra/src/lib.rs", """\
            pub fn value() -> &'static str {
                "member"
            }

            #[cfg(test)]
            mod tests {
                #[test]
                fn trailing_member_test_runs() {
                    assert_eq!(super::value(), "member");
                }
            }
            """)

        # Generate offline lockfiles for both the standalone shared package and the app.
        helper = MovableAppTests()
        shared_home = base / "shared-lock-home"
        shared_home.mkdir()
        helper.assertSucceeded(helper.cargo(
            helper.environment(shared_home, base / "shared-lock-target", root / "apps"),
            "generate-lockfile", "--offline", "--manifest-path", os.fspath(shared / "Cargo.toml"),
        ))
        app_home = base / "app-lock-home"
        app_home.mkdir()
        app_api.prepare_cargo_home(root, app / "Cargo.toml", app_home)
        helper.assertSucceeded(helper.cargo(
            helper.environment(app_home, base / "app-lock-target", root / "apps"),
            "generate-lockfile", "--offline", "--manifest-path", os.fspath(app / "Cargo.toml"),
        ))

        fixture_run(["git", "add", "."], cwd=root, check=True, capture_output=True)
        fixture_run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "commit", "-qm", "fixture"], cwd=root, check=True, capture_output=True)

        wrapper_env = clean_environ(
            drop_names=(
                "CARGO", "CARGO_TARGET_DIR", "SEEDDESK_APP_TARGET_DIR", "SEEDDESK_ROOT",
                "MAKEFLAGS", "MAKELEVEL", "MFLAGS", "GIT_DIR", "GIT_WORK_TREE",
                "SEEDDESK_MUTATOR_WORKTREE", "SEEDDESK_MUTATOR_BUILD_CLIENT",
                "SEEDDESK_MUTATOR_BUILD_SOCKET", "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
            ),
            extra={
                "GIT_CEILING_DIRECTORIES": os.fspath(base),
                "SEEDDESK_VALIDATION_GATE_LOCK": os.fspath(root / "pool"),
                "SEEDDESK_TEST_WORKER_CPUS": "2",
                "SEEDDESK_RESOURCE_CLASS": "background",
                "SEEDDESK_GATE_PROGRESS_DIRECTORY": "",
                "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": "",
            },
        )
        cargo_sh = os.fspath(root / "scripts/cargo.sh")
        target_dir = os.fspath(root / "target/seeddesk-app-diagnostics/demo")

        # 1. `make -C apps/demo unit` runs the app, the redirected feature-gated shared
        #    package, and the workspace member listed after it.
        unit = fixture_run(["/usr/bin/make", "--no-print-directory", "-C", os.fspath(app), "unit"],
                           cwd=root, env=wrapper_env, capture_output=True, text=True,
                           timeout=real_cargo_bound())
        self.assertEqual(unit.returncode, 0, unit.stdout + unit.stderr)
        self.assertIn("demo_app_test_runs ... ok", unit.stdout)
        self.assertIn(f"Testing the shared package in its own locked workspace: {shared / 'Cargo.toml'}",
                      unit.stdout)
        self.assertIn("feature_gated_shared_test_runs ... ok", unit.stdout)
        self.assertIn("trailing_member_test_runs ... ok", unit.stdout)

        # 2. Trailing libtest arguments after `--` remain after `--` when `--all-features` is added.
        filtered = fixture_run(
            [cargo_sh, "--manifest-path", os.fspath(app / "Cargo.toml"), "--target-dir", target_dir,
             "test", "--release", "--locked", "-p", "seeddesk-banner",
             "--", "--exact", "tests::feature_gated_shared_test_runs", "--show-output"],
            cwd=root, env=wrapper_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(filtered.returncode, 0, filtered.stdout + filtered.stderr)
        self.assertIn("feature_gated_shared_test_runs ... ok", filtered.stdout)

        # 3. Empty test selections are still rejected on redirected invocations.
        empty_filter = fixture_run(
            [cargo_sh, "--manifest-path", os.fspath(app / "Cargo.toml"), "--target-dir", target_dir,
             "test", "--release", "--locked", "-p", "seeddesk-banner", "--", "no_such_test"],
            cwd=root, env=wrapper_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertNotEqual(empty_filter.returncode, 0, empty_filter.stdout + empty_filter.stderr)
        self.assertIn(
            "The Rust job executed no test; every selected test was skipped or the selection was empty.",
            empty_filter.stderr,
        )

        # 4. Direct invocation of the standalone manifest keeps explicit feature selection and
        #    rejects zero executed tests when no feature enables any test.
        direct_empty = fixture_run(
            [cargo_sh, "--manifest-path", os.fspath(shared / "Cargo.toml"), "--target-dir", target_dir,
             "test", "--release", "--locked", "-p", "seeddesk-banner"],
            cwd=root, env=wrapper_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertNotEqual(direct_empty.returncode, 0, direct_empty.stdout + direct_empty.stderr)
        self.assertNotIn("own locked workspace", direct_empty.stdout)
        self.assertIn(
            "The Rust job executed no test; every selected test was skipped or the selection was empty.",
            direct_empty.stderr,
        )

        # 5. Redirect from the root manifest also enables all features so feature-gated tests run.
        from_root = fixture_run(
            [cargo_sh, "--target-dir", target_dir,
             "test", "--release", "--locked", "-p", "seeddesk-banner"],
            cwd=root, env=wrapper_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(from_root.returncode, 0, from_root.stdout + from_root.stderr)
        self.assertIn("own locked workspace", from_root.stdout)
        self.assertIn("feature_gated_shared_test_runs ... ok", from_root.stdout)

        # 6. Explicit feature flags from an app manifest are still refused by app_api.py.
        refused_features = fixture_run(
            [cargo_sh, "--manifest-path", os.fspath(app / "Cargo.toml"), "--target-dir", target_dir,
             "test", "--release", "--locked", "-p", "seeddesk-banner", "--all-features"],
            cwd=root, env=wrapper_env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertNotEqual(refused_features.returncode, 0, refused_features.stdout + refused_features.stderr)
        self.assertIn("select features in the shared package's own test workspace", refused_features.stderr)

    def test_settings_unit_loop_forwards_all_features_to_standalone_shared_workspaces(self) -> None:
        from test_dependency_security import fixture_run, real_cargo_bound

        # Verify every standalone shared workspace in the real tree builds with `--shared-all-features`,
        # matching what `scripts/cargo.sh` enables on redirect without scraping TestJobDefinitions.json.
        definitions = read_json(ROOT / "TestJobDefinitions.json")
        jobs = {job["id"]: job for job in definitions["jobs"]}
        standalone_crates = sorted(
            name for name in app_api.packages(ROOT)
            if app_api.standalone_test_manifest(ROOT, name) is not None
        )
        self.assertIn("seeddesk-app-network", standalone_crates)
        for name in standalone_crates:
            job = jobs.get(f"build-rust-shared-{name}")
            self.assertIsNotNone(job, f"missing shared test build job for standalone crate {name}")
            self.assertIn("--shared-all-features", job["command"], name)

        settings_invocations = test_job_apps.unit_invocations(ROOT / "apps/settings")
        self.assertIn("-p seeddesk-app-network", settings_invocations)
        network_index = settings_invocations.index("-p seeddesk-app-network")
        self.assertIn("-p seeddesk-settings-ui", settings_invocations[network_index + 1:])

        # Run the real `apps/settings` `make unit` loop through real `scripts/app.mk`,
        # `scripts/cargo.sh`, and `scripts/app_api.py`, stopping at the compiler-cache
        # boundary to observe every Cargo invocation without compiling Settings.
        base = temp_dir(self, prefix="settings-unit-loop-")
        root = base / "checkout"
        root.mkdir()
        copy_gate_scripts(
            root, "app.mk", "cargo.sh",
            stand_ins=(
                "cargo_cache_view.py", "compiler_cache.py",
                "dependency_security_attempt.py", "third_party_notices.py",
            ),
        )
        write(root / "scripts/dependency_security_attempt.py", """\
            def __getattr__(_name):
                return None

            if __name__ == "__main__":
                raise SystemExit(0)
            """)
        write(root / "scripts/cargo_cache_view.py", """\
            if __name__ == "__main__":
                raise SystemExit(0)
            """)
        write(root / "scripts/third_party_notices.py", """\
            import argparse, json, pathlib

            def check_app_directory(*_args, **_kwargs):
                return None

            if __name__ == "__main__":
                parser = argparse.ArgumentParser()
                parser.add_argument("command")
                parser.add_argument("--root")
                parser.add_argument("--app-directory")
                parser.add_argument("--output")
                args = parser.parse_args()
                if args.output:
                    out = pathlib.Path(args.output)
                    out.parent.mkdir(parents=True, exist_ok=True)
                    staged = out.with_name(out.name + ".new")
                    staged.write_text(json.dumps({"schema": 2, "scope": "settings", "crates": []}), encoding="utf-8")
                    staged.replace(out)
            """)
        write(root / "scripts/compiler_cache.py", """\
            import json, sys

            VARYING_ENVIRONMENT = ()

            if __name__ == "__main__":
                argv = sys.argv[1:]
                cargo_index = argv.index("cargo")
                print("SETTINGS_UNIT_CARGO " + json.dumps(argv[cargo_index:]))
            """)
        for relative in (
            "Cargo.toml",
            "TestJobDefinitions.json",
            "apps/settings/Makefile",
            "apps/settings/TestJobDefinitions.json",
            "apps/settings/Cargo.toml",
            "apps/settings/Cargo.lock",
        ):
            destination = root / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, destination)
        for manifest in (
            *sorted((ROOT / "apps/settings/crates").glob("*/Cargo.toml")),
            *sorted((ROOT / "crates").glob("*/Cargo.toml")),
            *sorted((ROOT / "crates/apps").glob("*/Cargo.toml")),
            *sorted((ROOT / "crates/apps").glob("*/Cargo.lock")),
        ):
            destination = root / manifest.relative_to(ROOT)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(manifest, destination)
        AppMakefileTests.commit(root)

        env = clean_environ(
            drop_names=(
                "CARGO", "CARGO_TARGET_DIR", "SEEDDESK_APP_TARGET_DIR", "SEEDDESK_ROOT",
                "MAKEFLAGS", "MAKELEVEL", "MFLAGS", "GIT_DIR", "GIT_WORK_TREE",
                "SEEDDESK_MUTATOR_WORKTREE", "SEEDDESK_MUTATOR_BUILD_CLIENT",
                "SEEDDESK_MUTATOR_BUILD_SOCKET", "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
            ),
            extra={
                "GIT_CEILING_DIRECTORIES": os.fspath(base),
                "SEEDDESK_VALIDATION_GATE_LOCK": os.fspath(root / "pool"),
                "SEEDDESK_TEST_WORKER_CPUS": "2",
                "SEEDDESK_RESOURCE_CLASS": "background",
                "SEEDDESK_GATE_PROGRESS_DIRECTORY": "",
                "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED": "",
            },
        )
        result = fixture_run(
            ["/usr/bin/make", "--no-print-directory", "-C", os.fspath(root / "apps/settings"), "unit"],
            cwd=root, env=env, capture_output=True, text=True, timeout=real_cargo_bound(),
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        invocations = [
            json.loads(line.removeprefix("SETTINGS_UNIT_CARGO "))
            for line in result.stdout.splitlines()
            if line.startswith("SETTINGS_UNIT_CARGO ")
        ]
        self.assertEqual(len(invocations), len(settings_invocations), result.stdout)

        standalone_set = set(standalone_crates)
        settings_manifest = os.fspath(root / "apps/settings/Cargo.toml")
        for spec, cargo_argv in zip(settings_invocations, invocations, strict=True):
            manifest_value = cargo_argv[cargo_argv.index("--manifest-path") + 1]
            tokens = spec.split()
            if len(tokens) == 2 and tokens[0] == "-p" and tokens[1] in standalone_set:
                expected_manifest = os.fspath(root / "crates/apps" / tokens[1] / "Cargo.toml")
                self.assertEqual(manifest_value, expected_manifest, (spec, cargo_argv))
                self.assertIn("--all-features", cargo_argv, (spec, cargo_argv))
            else:
                self.assertEqual(manifest_value, settings_manifest, (spec, cargo_argv))
                self.assertNotIn("--all-features", cargo_argv, (spec, cargo_argv))
