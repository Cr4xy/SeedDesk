"""Verifies make fmt writes the exact package set checked by the gate and make test-fast, and walks
the checkout for any unreached Cargo package rather than comparing hand-written lists.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

import contextlib
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_catalog  # noqa: E402
import test_job_model  # noqa: E402
import rust_formatting  # noqa: E402
import atomic_file


TARGET = ROOT / "target"

# rustfmt has an opinion about every one of these, so a formatted file is
# never the file the fixture wrote.
UNFORMATTED_SOURCE = "pub fn {name} ( ) ->u8{{{value}}}\n"


def _write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, text, encoding="utf-8")
    return path


def _manifest_package_name(manifest: Path) -> str | None:
    match = re.search(r'(?m)^\s*name\s*=\s*"([^"]+)"', manifest.read_text(encoding="utf-8"))
    return match.group(1) if match is not None else None


def _fleet_checkout(directory: Path) -> tuple[Path, tuple[rust_formatting.FormattingUnit, ...]]:
    """Fixture checkout with one root workspace, two selected shared app crates, and an unselected
    third crate so non-formatting of unselected crates is observable.
    """

    root = directory / "checkout"
    (root / "scripts").mkdir(parents=True)
    copy_gate_scripts(root, "cargo.sh", stand_ins=("app_catalog.py",))
    # The formatting fleet has no SeedDesk application registry.
    _write(root / "scripts/app_catalog.py", "raise SystemExit(0)\n")
    _write(root / "Cargo.toml", '[package]\nname = "fleet-root"\nversion = "0.1.0"\nedition = "2021"\n')
    _write(root / "src/lib.rs", UNFORMATTED_SOURCE.format(name="root", value=1))
    for crate in ("alpha", "beta", "unselected"):
        directory_of = root / "crates/apps" / crate
        _write(
            directory_of / "Cargo.toml",
            f'[package]\nname = "{crate}"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n',
        )
        _write(directory_of / "src/lib.rs", UNFORMATTED_SOURCE.format(name=crate, value=2))
    # A shared application crate's build identity is the checkout's revision.
    for args in (
        ("init", "-q", "."),
        ("add", "-A"),
        ("-c", "user.email=fleet@fixture", "-c", "user.name=fleet", "commit", "-qm", "fixture"),
    ):
        subprocess.run(("git", *args), cwd=root, check=True, timeout=120)
    target = root / "target"
    units = (
        rust_formatting.FormattingUnit(
            label="the fixture root workspace",
            manifest=root / "Cargo.toml",
            packages=("fleet-root",),
            target_directory=target,
        ),
        *(
            rust_formatting.FormattingUnit(
                label=f"shared app crate {crate!r}",
                manifest=root / "crates/apps" / crate / "Cargo.toml",
                packages=(),
                target_directory=target / "shared",
            )
            for crate in ("alpha", "beta")
        ),
    )
    return root, units


def _fleet_environment(pool: Path) -> dict[str, str]:
    """Strips worker admission env vars so the child acts unadmitted even when this suite runs
    inside an admitted pool job, ensuring any capacity request hits the mock pool.
    """

    environment = dict(os.environ, SEEDDESK_VALIDATION_GATE_LOCK=os.fspath(pool))
    for name in ("SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_SDSCHEDULER_PLACED", "SEEDDESK_JOB_ID"):
        environment.pop(name, None)
    return environment


# Vendored upstream sources are not SeedDesk's to format, and the root manifest
# excludes them from the workspace for the same reason.
UNFORMATTED_TREES = ("third-party",)


def _packages_of(units: tuple[rust_formatting.FormattingUnit, ...]) -> set[str]:
    """Returns every package a unit formats; units with empty packages format their manifest's own
    package.
    """

    names: set[str] = set()
    for unit in units:
        if unit.packages:
            names.update(unit.packages)
            continue
        package = _manifest_package_name(unit.manifest)
        assert package is not None, unit.manifest
        names.add(package)
    return names


def _formatting_jobs() -> dict[str, tuple[Path, tuple[str, ...]]]:
    """Returns each formatting job's manifest and checked packages (defaulting to the manifest's own
    package when none are named).
    """

    import shlex

    document = test_job_model.definitions_document(ROOT)
    jobs: dict[str, tuple[Path, tuple[str, ...]]] = {}
    for job in document["jobs"]:
        if job["kind"] != "format":
            continue
        arguments = shlex.split(job["command"].replace("$PWD", os.fspath(ROOT)))
        assert arguments[-2:] == ["--", "--check"], job["id"]
        manifest = ROOT / "Cargo.toml"
        if "--manifest-path" in arguments:
            manifest = Path(arguments[arguments.index("--manifest-path") + 1])
        packages = tuple(arguments[index + 1] for index, argument in enumerate(arguments)
                         if argument == "-p")
        if not packages:
            package = _manifest_package_name(manifest)
            assert package is not None, manifest
            packages = (package,)
        jobs[job["id"]] = (manifest, packages)
    return jobs


def _repository_packages() -> dict[str, Path]:

    # Git names every tracked or new manifest without walking the build
    # outputs and retained VM artifacts it ignores: a full-tree walk of this
    # checkout took over seven minutes while VM guests booted (flake hunt).
    listed = subprocess.run(
        ["git", "-C", str(ROOT), "ls-files", "-z", "--cached", "--others",
         "--exclude-standard", "--", "*Cargo.toml"],
        check=True, capture_output=True,
    ).stdout.decode()
    found: dict[str, Path] = {}
    for name in filter(None, listed.split("\0")):
        manifest = ROOT / name
        relative = manifest.relative_to(ROOT)
        if (
            manifest.name != "Cargo.toml"
            or not manifest.is_file()
            or relative.parts[0] in UNFORMATTED_TREES
            or "target" in relative.parts
            or ".artifacts" in relative.parts
        ):
            continue
        package = _manifest_package_name(manifest)
        if package is not None:
            # A virtual workspace owns no crate of its own.
            found[package] = manifest
    return found


class WrittenSetIsTheCheckedSet(unittest.TestCase):
    def test_every_package_a_formatting_job_checks_is_one_make_fmt_writes(self) -> None:
        written = _packages_of(rust_formatting.units_to_write(ROOT, TARGET))
        checked = {package for _manifest, packages in _formatting_jobs().values() for package in packages}
        self.assertEqual(
            written,
            checked,
            "make fmt and the gate's formatting jobs must format the same packages",
        )

    def test_no_cargo_package_in_this_checkout_is_formatted_by_nothing(self) -> None:
        written = _packages_of(rust_formatting.units_to_write(ROOT, TARGET))
        unreached = {
            name: path
            for name, path in _repository_packages().items()
            if name not in written
        }
        self.assertEqual(
            unreached,
            {},
            "a package no formatting command reaches is one nothing keeps formatted; "
            "add it to rust_formatting's sets or say in that module why it is exempt",
        )

    def test_the_root_workspace_jobs_check_exactly_the_packages_make_fmt_names(self) -> None:
        # The root workspace's formatting is checked one package per job, each
        # naming its package: `cargo fmt` without `-p` picks the current crate
        # rather than the workspace's members.
        root_jobs = {identifier: packages for identifier, (manifest, packages) in _formatting_jobs().items()
                     if manifest == ROOT / "Cargo.toml"}
        for identifier, packages in root_jobs.items():
            with self.subTest(job=identifier):
                self.assertEqual(identifier, f"fmt-{packages[0]}")
                self.assertEqual(len(packages), 1)
        named = sorted(packages[0] for packages in root_jobs.values())
        self.assertEqual(named, sorted((*rust_formatting.ROOT_WORKSPACE_PACKAGES,
                                        *rust_formatting.DESKTOP_PACKAGES,
                                        *rust_formatting.MUTATOR_PACKAGES)))

    def test_each_package_lane_checks_exactly_the_package_this_module_names(self) -> None:
        for script, expected in (
            ("scripts/mutator-lane.sh", rust_formatting.MUTATOR_PACKAGES),
            ("scripts/desktop-lane.sh", rust_formatting.DESKTOP_PACKAGES),
        ):
            with self.subTest(script=script):
                text = (ROOT / script).read_text(encoding="utf-8")
                declared = re.search(r"(?m)^PACKAGES='([^']+)'$", text)
                self.assertIsNotNone(declared)
                self.assertEqual(tuple(declared[1].split()), expected)
                self.assertIn('for package in $PACKAGES; do', text)
                self.assertIn('fmt -p "$package" -- --check', text)
                self.assertIn('set -- "$@" -p "$package"', text)

    def test_test_fast_checks_exactly_the_root_packages_make_fmt_writes(self) -> None:
        text = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        line = next(
            candidate
            for candidate in text.splitlines()
            if "cargo.sh fmt" in candidate and "--check" in candidate
        )
        named = tuple(re.findall(r"-p (\S+)", line))
        self.assertEqual(named, rust_formatting.ROOT_WORKSPACE_PACKAGES)

    def test_the_root_fmt_goal_drives_this_module(self) -> None:
        # One answer for the whole fleet. That no app's Makefile keeps a
        # writing goal of its own — the split this command replaced — is each
        # app's own check (scripts/app_checks.py, check-app-<id>).
        text = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        self.assertRegex(text, r"(?m)^fmt:$")
        self.assertIn("scripts/rust_formatting.py write", text)

    def test_the_app_gate_and_this_module_discover_the_same_app_packages(self) -> None:
        for app in app_catalog.load_catalog(ROOT):
            with self.subTest(app=app.identifier):
                unit = rust_formatting.app_unit(TARGET, app)
                owned = tuple(
                    package.name for package in app_catalog.app_owned_packages(app)
                )
                self.assertEqual(unit.packages, owned)
                self.assertEqual(unit.manifest, app.cargo_manifest)
                self.assertEqual(
                    unit.target_directory,
                    app_catalog.app_target_directory(TARGET, app),
                )
        shared = rust_formatting.shared_app_units(ROOT, TARGET)
        self.assertEqual(
            tuple(unit.manifest for unit in shared),
            tuple(package.manifest for package in app_catalog.shared_app_packages(ROOT)),
        )
        self.assertTrue(shared)


class TheCommandItself(unittest.TestCase):
    def test_writing_and_checking_differ_only_by_the_check_argument(self) -> None:
        unit = rust_formatting.root_workspace_unit(ROOT, TARGET)
        wrapper = ROOT / "scripts" / "cargo.sh"
        write = rust_formatting.cargo_format_command(wrapper, unit, check=False)
        check = rust_formatting.cargo_format_command(wrapper, unit, check=True)
        self.assertEqual(check, [*write, "--", "--check"])
        self.assertEqual(
            write[:6],
            [
                os.fspath(wrapper),
                "--manifest-path",
                os.fspath(ROOT / "Cargo.toml"),
                "--target-dir",
                os.fspath(TARGET),
                "fmt",
            ],
        )
        # The manifest is always named: scripts/cargo.sh assigns the root one
        # before it reads an argument, so an unnamed app formats the root
        # package and exits 0 having touched nothing of the app.
        self.assertIn("--manifest-path", write)

    def test_a_root_workspace_selection_never_relies_on_the_default_members(self) -> None:
        # `cargo fmt` picks the current crate rather than the workspace's
        # default set, so every root-workspace unit names its packages.
        for unit in (
            rust_formatting.root_workspace_unit(ROOT, TARGET),
            rust_formatting.desktop_unit(ROOT, TARGET),
            rust_formatting.mutator_unit(ROOT, TARGET),
        ):
            with self.subTest(label=unit.label):
                self.assertTrue(unit.packages)
                command = rust_formatting.cargo_format_command(
                    ROOT / "scripts" / "cargo.sh", unit, check=True
                )
                self.assertNotIn("--all", command)

    def test_writing_merges_one_workspace_into_one_invocation(self) -> None:
        merged = rust_formatting.merged_for_writing((
            rust_formatting.root_workspace_unit(ROOT, TARGET),
            rust_formatting.desktop_unit(ROOT, TARGET),
            rust_formatting.mutator_unit(ROOT, TARGET),
        ))
        self.assertEqual(len(merged), 1)
        self.assertEqual(
            merged[0].packages,
            tuple(
                sorted(
                    {
                        *rust_formatting.ROOT_WORKSPACE_PACKAGES,
                        *rust_formatting.DESKTOP_PACKAGES,
                        *rust_formatting.MUTATOR_PACKAGES,
                    }
                )
            ),
        )
        # Distinct manifests stay distinct, so a shared crate is never merged
        # into a selection that would reach its siblings.
        shared = rust_formatting.shared_app_units(ROOT, TARGET)
        self.assertEqual(len(rust_formatting.merged_for_writing(shared)), len(shared))

    def test_a_manifest_only_unit_is_never_widened_by_a_merge(self) -> None:
        manifest = ROOT / "crates" / "apps" / "seeddesk-app-ui" / "Cargo.toml"
        units = (
            rust_formatting.FormattingUnit(
                label="the manifest's own package",
                manifest=manifest,
                packages=(),
                target_directory=TARGET,
            ),
            rust_formatting.FormattingUnit(
                label="a named sibling",
                manifest=manifest,
                packages=("seeddesk-app-commons",),
                target_directory=TARGET,
            ),
        )
        with self.assertRaises(rust_formatting.FormattingError):
            rust_formatting.merged_for_writing(units)

    def test_a_failing_selection_names_itself_and_stops_the_phase(self) -> None:
        unit = rust_formatting.FormattingUnit(
            label="the root workspace",
            manifest=ROOT / "Cargo.toml",
            packages=("seeddesk",),
            target_directory=TARGET,
        )
        later = rust_formatting.FormattingUnit(
            label="a selection that must not run",
            manifest=ROOT / "Cargo.toml",
            packages=("seeddesk-ui",),
            target_directory=TARGET,
        )
        with mock.patch.object(
            rust_formatting.subprocess,
            "run",
            side_effect=subprocess.CalledProcessError(1, ("cargo",)),
        ) as run:
            with self.assertRaises(rust_formatting.FormattingError) as raised:
                rust_formatting.run_units((unit, later), ROOT / "scripts" / "cargo.sh", check=True)
        self.assertIn("the root workspace", str(raised.exception))
        self.assertEqual(run.call_count, 1)

    def test_the_dependency_attempt_locator_reaches_the_trusted_wrapper(self) -> None:
        unit = rust_formatting.mutator_unit(ROOT, TARGET)
        environment = {"PATH": "/usr/bin", rust_formatting.ATTEMPT_REQUIRED_ENVIRONMENT: "1"}
        with (
            mock.patch.dict(os.environ, environment, clear=True),
            mock.patch.object(
                rust_formatting, "inherited_attempt_descriptors", return_value=(8,)
            ),
            mock.patch.object(rust_formatting.subprocess, "run") as run,
        ):
            rust_formatting.run_units((unit,), ROOT / "scripts" / "cargo.sh", check=True)
        self.assertEqual(run.call_args.kwargs["pass_fds"], (8,))

    def test_a_malformed_attempt_requirement_refuses_to_format(self) -> None:
        with mock.patch.dict(
            os.environ,
            {"PATH": "/usr/bin", rust_formatting.ATTEMPT_REQUIRED_ENVIRONMENT: "yes"},
            clear=True,
        ):
            with self.assertRaises(rust_formatting.FormattingError):
                rust_formatting.run_units(
                    (rust_formatting.mutator_unit(ROOT, TARGET),),
                    ROOT / "scripts" / "cargo.sh",
                    check=True,
                )

    def test_the_app_gate_checks_through_the_same_construction(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            target = Path(temporary).resolve()
            with mock.patch.object(app_catalog, "run_units") as run:
                app_catalog._run_cargo_format(
                    ROOT / "scripts" / "cargo.sh",
                    target,
                    ROOT / "Cargo.toml",
                    ("seeddesk",),
                    "a label the gate prints",
                )
        unit = run.call_args.args[0][0]
        self.assertIs(run.call_args.kwargs["check"], True)
        self.assertEqual(unit.label, "a label the gate prints")
        self.assertEqual(unit.packages, ("seeddesk",))
        self.assertEqual(unit.target_directory, target)

    def test_a_formatting_refusal_reaches_the_gate_as_a_catalog_error(self) -> None:
        with mock.patch.object(
            app_catalog,
            "run_units",
            side_effect=rust_formatting.FormattingError("a named selection failed"),
        ):
            with self.assertRaises(app_catalog.CatalogError) as raised:
                app_catalog._run_cargo_format(
                    ROOT / "scripts" / "cargo.sh",
                    TARGET,
                    ROOT / "Cargo.toml",
                    ("seeddesk",),
                    "a label",
                )
        self.assertIn("a named selection failed", str(raised.exception))


class FormattingNeverWaitsForCompilerCapacity(unittest.TestCase):
    """`rustfmt` compiles nothing and must never ask the shared Test Worker Pool for capacity (an
    unopenable pool fails any capacity request); deadlines catch hangs, not rustfmt speed.
    """

    # Three rustfmt runs over three tiny crates. Only a selection that waited
    # for something, or hung, can reach this.
    FLEET_DEADLINE_SECONDS = 120

    def setUp(self) -> None:
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        # A regular file where the pool's directory would be: opening the
        # declared pool below it fails, whoever tries.
        blocked = self.directory / "not-a-directory"
        atomic_file.write_bytes(blocked, b"")
        self.pool = blocked / "capacity-pool"

    def formatted(self, path: Path) -> str:
        return path.read_text(encoding="utf-8")

    def run_fleet(
        self, root: Path, units, *, check: bool = False, timeout_message: str | None = None
    ) -> tuple[int, str, str]:
        process = self.write_fleet(root, units, _fleet_environment(self.pool), check=check)
        try:
            stdout, stderr = process.communicate(timeout=self.FLEET_DEADLINE_SECONDS)
        except subprocess.TimeoutExpired:
            self._reap(process)
            if timeout_message is not None:
                self.fail(timeout_message)
            raise
        return process.returncode, stdout, stderr

    def write_fleet(self, root: Path, units, environment, *, check=False) -> subprocess.Popen:

        driver = f"""
import json, sys
from pathlib import Path
sys.path.insert(0, {os.fspath(root / "scripts")!r})
sys.path.insert(0, {os.fspath(ROOT / "scripts")!r})
import rust_formatting
units = tuple(
    rust_formatting.FormattingUnit(
        label=described["label"],
        manifest=Path(described["manifest"]),
        packages=tuple(described["packages"]),
        target_directory=Path(described["target_directory"]),
    )
    for described in json.loads({json.dumps([
        {
            "label": unit.label,
            "manifest": os.fspath(unit.manifest),
            "packages": list(unit.packages),
            "target_directory": os.fspath(unit.target_directory),
        }
        for unit in units
    ])!r})
)
rust_formatting.run_units(
    units,
    Path({os.fspath(root / "scripts/cargo.sh")!r}),
    check={check!r},
    announce=lambda unit: print(unit.label, flush=True),
)
"""
        process = subprocess.Popen(
            (sys.executable, "-B", "-c", driver),
            env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            # Own process group so failure cleanup reaps the wrapper and waiting grandchildren
            # together; killing only the driver leaves grandchild pipes open and causes the hang
            # this test guards against.
            start_new_session=True,
        )
        self.addCleanup(self._reap, process)
        return process

    @staticmethod
    def _reap(process: subprocess.Popen) -> None:
        if process.poll() is None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(os.getpgid(process.pid), signal.SIGKILL)
            process.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            process.communicate(timeout=120)

    def test_the_write_mode_formats_its_whole_fleet_without_asking_the_pool(self) -> None:
        root, units = _fleet_checkout(self.directory)
        returncode, stdout, stderr = self.run_fleet(
            root,
            units,
            timeout_message="the writing formatter never finished, so it waited for something it does not use",
        )
        self.assertEqual(returncode, 0, stderr)

        self.assertEqual(
            stdout.splitlines(), [unit.label for unit in units],
            "each selection is named as it starts, so a fleet says where it is",
        )
        for relative in ("src/lib.rs", "crates/apps/alpha/src/lib.rs",
                         "crates/apps/beta/src/lib.rs"):
            with self.subTest(source=relative):
                self.assertIn("-> u8 {", self.formatted(root / relative))
        self.assertEqual(
            self.formatted(root / "crates/apps/unselected/src/lib.rs"),
            UNFORMATTED_SOURCE.format(name="unselected", value=2),
        )

    def test_literal_includes_share_the_package_write_and_check_coverage(self) -> None:
        root, units = _fleet_checkout(self.directory)
        original = UNFORMATTED_SOURCE.format(name="included", value=3) + 'include!("nested.rs");\n'
        for relative, text in (
            ("rustfmt.toml", "hard_tabs = true\n"),
            ("src/lib.rs", "mod tests;\n"),
            ("src/tests.rs", 'include!(/* path */ r#"included.rs"#,);\n'),
            ("src/included.rs", original),
            ("src/nested.rs", "mod child;\npub async fn nested ( ) ->u8{4}\n"),
            ("src/child.rs", UNFORMATTED_SOURCE.format(name="child", value=5)),
            ("src/unrelated.rs", "not Rust and not reached by a target\n"),
        ):
            _write(root / relative, text)
        leaf = root / "src/included.rs"
        for check, expected in ((True, 1), (False, 0), (True, 0)):
            returncode, stdout, stderr = self.run_fleet(root, units[:1], check=check)
            self.assertEqual(returncode, expected, stdout + stderr)
            if check and expected:
                self.assertEqual(leaf.read_text(), original, "check must not rewrite its input")
        for relative in ("src/included.rs", "src/nested.rs", "src/child.rs"):
            self.assertIn("-> u8 {", (root / relative).read_text())
        self.assertIn("\t3\n", leaf.read_text(), "included sources use their local rustfmt configuration")
        self.assertEqual((root / "src/unrelated.rs").read_text(), "not Rust and not reached by a target\n")
        self.assertEqual((root / "crates/apps/unselected/src/lib.rs").read_text(),
                         UNFORMATTED_SOURCE.format(name="unselected", value=2))

    def test_theme_wasm_sources_share_their_package_write_and_check_coverage(self) -> None:
        root, units = _fleet_checkout(self.directory)
        wasm_lib = root / "themes/vitrail/wasm-src/lib.rs"
        wasm_child = root / "themes/vitrail/wasm-src/ornaments.rs"
        original_lib = "mod ornaments;\n" + UNFORMATTED_SOURCE.format(name="step", value=1)
        original_child = UNFORMATTED_SOURCE.format(name="ornament", value=2)
        _write(wasm_lib, original_lib)
        _write(wasm_child, original_child)
        for check, expected in ((True, 1), (False, 0), (True, 0)):
            returncode, stdout, stderr = self.run_fleet(root, units[:1], check=check)
            self.assertEqual(returncode, expected, stdout + stderr)
            if check and expected:
                self.assertEqual(wasm_lib.read_text(), original_lib, "check must not rewrite its input")
                self.assertEqual(wasm_child.read_text(), original_child)
        self.assertIn("-> u8 {", wasm_lib.read_text())
        self.assertIn("-> u8 {", wasm_child.read_text())

    def test_include_discovery_excludes_generated_vendored_and_other_package_files(self) -> None:
        root, units = _fleet_checkout(self.directory)
        protected = {
            "third-party/foreign.rs": UNFORMATTED_SOURCE.format(name="foreign", value=1),
            "vendor/foreign.rs": UNFORMATTED_SOURCE.format(name="vendored", value=1),
            "src/generated.rs": "// @generated\n" + UNFORMATTED_SOURCE.format(name="generated", value=1),
            "target/generated.rs": UNFORMATTED_SOURCE.format(name="output", value=1),
        }
        _write(root / ".gitignore", "/target/\n")
        for name, source in protected.items():
            _write(root / name, source)
        external = _write(self.directory / "external.rs", UNFORMATTED_SOURCE.format(name="external", value=1))
        (root / "src/linked.rs").symlink_to(external)
        _write(
            root / "src/lib.rs",
            'include!("../third-party/foreign.rs");\n'
            'include!("../vendor/foreign.rs");\n'
            'include!("linked.rs");\n'
            'include!("generated.rs");\n'
            'include!("../target/generated.rs");\n'
            'include!("../crates/apps/unselected/src/lib.rs");\n'
            'include!(concat!(env!("OUT_DIR"), "/generated.rs"));\n'
            'const TEXT: &str = r#"include!(unknown)"#;\n'
            '/* nested /* comment */ include!(also_unknown) */\n',
        )
        returncode, stdout, stderr = self.run_fleet(root, units[:1])
        self.assertEqual(returncode, 0, stdout + stderr)
        for expected in ("skipping generated OUT_DIR include!", "skipping generated source", "outside owned package sources"):
            self.assertIn(expected, stderr)
        for name, source in protected.items():
            self.assertEqual((root / name).read_text(), source)
        self.assertEqual(external.read_text(), UNFORMATTED_SOURCE.format(name="external", value=1))
        self.assertEqual((root / "crates/apps/unselected/src/lib.rs").read_text(),
                         UNFORMATTED_SOURCE.format(name="unselected", value=2))

    def test_dynamic_include_refuses_write_and_check_with_its_source_location(self) -> None:
        root, units = _fleet_checkout(self.directory)
        source = 'include!(concat!("part", ".rs"));\n'
        _write(root / "src/lib.rs", source)
        for check in (False, True):
            returncode, stdout, stderr = self.run_fleet(root, units[:1], check=check)
            self.assertEqual(returncode, 1, stdout + stderr)
            self.assertIn("src/lib.rs:1: unsupported dynamic include!", stderr)
            self.assertEqual((root / "src/lib.rs").read_text(), source)

    def test_source_only_fleet_finishes_while_another_process_owns_archive_publication(self) -> None:
        import crate_archive_store

        root, units = _fleet_checkout(self.directory)
        store_root = self.directory / "archive-store"
        store_root.mkdir(mode=0o700)
        store = crate_archive_store.open_cache(store_root)
        # Route only this disposable checkout's cache helper to the fixture
        # store. No test touches the account's live publication lock.
        helper = root / "scripts/shared_build_cache.py"
        text = helper.read_text(encoding="utf-8")
        original = "return Path(pwd.getpwuid(os.geteuid()).pw_dir) / RELATIVE"
        self.assertIn(original, text)
        atomic_file.write_text(helper, text.replace(original, f"return Path({str(store_root)!r})"))

        app = root / "apps/demo"
        _write(root / "TestJobDefinitions.json", json.dumps({"app_api_crates": ["alpha"]}))
        _write(
            app / "Cargo.toml",
            '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n'
            '[workspace]\nmembers = ["helper"]\n'
            '[dependencies]\nalpha = { version = "*", registry = "seeddesk-app-api" }\n',
        )
        _write(app / "seeddesk-app.toml", "")
        _write(app / "helper/Cargo.toml", '[package]\nname = "demo-helper"\nversion = "0.1.0"\nedition = "2021"\n')
        for relative, name in (("src/lib.rs", "demo"), ("tests/test.rs", "integration"),
                               ("examples/demo.rs", "main"), ("benches/demo.rs", "main"),
                               ("helper/src/lib.rs", "helper")):
            _write(app / relative, UNFORMATTED_SOURCE.format(name=name, value=3))
        units = (*units, rust_formatting.app_unit(root / "target", SimpleNamespace(
            identifier="demo", cargo_manifest=app / "Cargo.toml", directory=app,
        )))
        # Both old cache paths would wait: setup restores a missing archive,
        # and successful cleanup republishes an already-kept archive. Neither
        # archive is needed to enumerate or format the local source targets.
        lock = "version = 4\n"
        kept = root / "target/seeddesk-kept-crates/registry/cache/index.crates.io-fixture"
        kept.mkdir(parents=True)
        for name in ("already-kept", "only-store"):
            payload = name.encode()
            checksum = hashlib.sha256(payload).hexdigest()
            source = self.directory / f"{name}.crate"
            atomic_file.write_bytes(source, payload)
            store.publish(checksum, source)
            if name == "already-kept":
                atomic_file.write_bytes(kept / f"{name}-1.0.0.crate", payload)
            lock += (f'\n[[package]]\nname = "{name}"\nversion = "1.0.0"\n'
                     f'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                     f'checksum = "{checksum}"\n')
        for unit in units:
            atomic_file.write_text(unit.manifest.with_name("Cargo.lock"), lock)
        # An app's ordinary compile setup exports notices. Formatting must
        # never run that collector, which can itself fetch/publish archives.
        _write(root / "scripts/third_party_notices.py", 'raise SystemExit("formatting requested dependency notices")\n')
        holder_code = f"""
import sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / 'scripts')!r})
import crate_archive_store
from lock_context import LockPurpose
store = crate_archive_store.open_cache(Path({str(store_root)!r}))
with store.lock("publication", LockPurpose.DEPENDENCY_PUBLIC_PUBLICATION):
    print("held", flush=True)
    sys.stdin.buffer.read()
"""
        holder = subprocess.Popen((sys.executable, "-B", "-c", holder_code),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, text=True, start_new_session=True)
        self.addCleanup(self._reap, holder)
        self.assertTrue(select.select([holder.stdout], [], [], self.FLEET_DEADLINE_SECONDS)[0])
        self.assertEqual(holder.stdout.readline(), "held\n")
        with (store.locks / "publication").open("rb") as probe:
            def assert_held():
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(probe.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            assert_held()
            for check, expected in ((True, 1), (False, 0), (True, 0)):
                returncode, stdout, stderr = self.run_fleet(
                    root,
                    units,
                    check=check,
                    timeout_message="formatting waited for archive publication despite needing only local sources",
                )
                self.assertEqual(returncode, expected, stdout + stderr)
                self.assertNotIn("dependency_public_publication", stderr)
                assert_held()
        for unit in units:
            self.assertEqual(unit.manifest.with_name("Cargo.lock").read_text(), lock)
        for source in (root / "src/lib.rs", root / "crates/apps/alpha/src/lib.rs",
                       root / "crates/apps/beta/src/lib.rs", *app.rglob("*.rs")):
            self.assertIn("-> u8 {", source.read_text(), str(source))
        self.assertEqual((root / "crates/apps/unselected/src/lib.rs").read_text(),
                         UNFORMATTED_SOURCE.format(name="unselected", value=2))
        self.assertEqual(sorted(path.name for path in kept.iterdir()), ["already-kept-1.0.0.crate"])
        self.assertFalse((root / "target/seeddesk-app-notices").exists())
        self.assertFalse((root / ".artifacts/app-cargo-locks").exists())
        holder.communicate(timeout=self.FLEET_DEADLINE_SECONDS)
        self.assertEqual(holder.returncode, 0)

    def test_formatting_needs_no_capacity_pool_at_all(self) -> None:
        root, units = _fleet_checkout(self.directory)
        command = rust_formatting.cargo_format_command(
            root / "scripts/cargo.sh", units[0], check=False
        )
        completed = subprocess.run(
            command, cwd=units[0].manifest.parent, env=_fleet_environment(self.pool),
            capture_output=True, text=True, timeout=self.FLEET_DEADLINE_SECONDS,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("-> u8 {", self.formatted(root / "src/lib.rs"))

    def test_each_selection_is_named_as_it_starts_and_not_all_at_the_end(self) -> None:
        # Naming the whole fleet up front reads as a plan, and leaves a slow or
        # stalled selection indistinguishable from every other one.
        units = (
            rust_formatting.root_workspace_unit(ROOT, TARGET),
            rust_formatting.mutator_unit(ROOT, TARGET),
        )
        order: list[str] = []
        with mock.patch.object(
            rust_formatting.subprocess,
            "run",
            side_effect=lambda command, **_: order.append("ran"),
        ):
            rust_formatting.run_units(
                units,
                ROOT / "scripts" / "cargo.sh",
                check=True,
                announce=lambda unit: order.append(unit.label),
            )
        self.assertEqual(order, [units[0].label, "ran", units[1].label, "ran"])

    def test_the_write_goal_announces_every_selection_it_runs(self) -> None:
        with mock.patch.object(rust_formatting, "run_units") as run:
            with mock.patch.object(
                sys, "argv",
                ["rust_formatting.py", "write", "--root", os.fspath(ROOT),
                 "--target-directory", os.fspath(TARGET)],
            ), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(rust_formatting.main(), 0)
        announce = run.call_args.kwargs["announce"]
        self.assertIsNotNone(announce)
        unit = rust_formatting.mutator_unit(ROOT, TARGET)
        with mock.patch("builtins.print") as printed:
            announce(unit)
        self.assertIn(unit.label, printed.call_args.args[0])
        # Flushed, or a fleet's labels sit in a pipe's buffer until it ends,
        # which is the same silence as not printing them.
        self.assertIs(printed.call_args.kwargs["flush"], True)


class FormattingStaysWithinItsOwnOutputs(unittest.TestCase):
    def test_formatting_writes_nothing_a_gate_would_see_as_a_change(self) -> None:
        # Formatting runs beside a gate that compares this checkout's files,
        # untracked ones included. Anything it left in the worktree outside
        # the ignored build outputs would be a change the gate has to judge.
        target = ROOT / "target"
        units = list(rust_formatting.units_to_write(ROOT, target))
        self.assertTrue(units)
        for unit in units:
            with self.subTest(label=unit.label):
                self.assertTrue(
                    unit.target_directory == target
                    or target in unit.target_directory.parents,
                    unit.target_directory,
                )

    def test_each_lane_keeps_its_own_formatting_check(self) -> None:
        for script, fragment in (
            ("scripts/mutator-lane.sh", 'fmt -p "$package" -- --check'),
            ("scripts/desktop-lane.sh", 'fmt -p "$package" -- --check'),
        ):
            with self.subTest(script=script):
                self.assertIn(fragment, (ROOT / script).read_text(encoding="utf-8"))
        self.assertIn("format_shared_app_packages", (ROOT / "scripts/app_catalog.py").read_text(encoding="utf-8"))
        self.assertIn("format_app_owned_packages", (ROOT / "scripts/app_catalog.py").read_text(encoding="utf-8"))

    def test_write_memoization_is_byte_identical_invalidates_on_source_or_config_change_and_never_skips_check(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root, units = _fleet_checkout(Path(temporary))
            target, wrapper = root / "target", root / "scripts/cargo.sh"

            def run_memoized(*, check: bool = False) -> list[str]:
                ran: list[str] = []
                rust_formatting.run_units(
                    units, wrapper, check=check, announce=lambda u: ran.append(u.label),
                    workers=2, memo_root=root, memo_target=target,
                )
                return ran

            self.assertEqual(set(run_memoized()), {u.label for u in units})
            snapshot_after_first = {
                rel: (root / rel).read_bytes()
                for rel in ("src/lib.rs", "crates/apps/alpha/src/lib.rs", "crates/apps/beta/src/lib.rs")
            }

            self.assertEqual(run_memoized(), [])

            _write(root / "crates/apps/alpha/src/lib.rs", UNFORMATTED_SOURCE.format(name="alpha_v2", value=9))
            self.assertEqual(run_memoized(), ["shared app crate 'alpha'"])
            self.assertIn("-> u8 {", (root / "crates/apps/alpha/src/lib.rs").read_text(encoding="utf-8"))

            _write(root / "crates/apps/beta/rustfmt.toml", "max_width = 100\n")
            self.assertEqual(run_memoized(), ["shared app crate 'beta'"])

            # --check mode NEVER skips units via memoization even when memo_root/memo_target are passed.
            self.assertEqual(run_memoized(check=True), [u.label for u in units])

            # Byte-identical guarantee against an uncached write.
            (root / "crates/apps/beta/rustfmt.toml").unlink()
            _write(root / "crates/apps/alpha/src/lib.rs", UNFORMATTED_SOURCE.format(name="alpha", value=2))
            rust_formatting.run_units(units, wrapper, check=False, memo_root=None, memo_target=None)
            for rel, expected in snapshot_after_first.items():
                self.assertEqual((root / rel).read_bytes(), expected, rel)
