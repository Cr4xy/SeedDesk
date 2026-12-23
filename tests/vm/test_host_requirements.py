#!/usr/bin/env python3
"""Tests that config/host-requirements.json stays the single source of truth across launch checks,
controller preflight, job gate keys, and scripts/install-host-dependencies.sh, and drives the
install script against fake package tools.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

from dataclasses import replace
from contextlib import nullcontext
import io
import configparser
import ctypes
import ctypes.util
import json
import os
from pathlib import Path
import pwd
import pty
import select
import signal
import stat
import re
import subprocess
import sys
import tempfile
import tarfile
from types import SimpleNamespace
import unittest
from unittest import mock
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import host_requirements  # noqa: E402
import host_repair  # noqa: E402
import repo_test_support as support  # noqa: E402
import test_job_model  # noqa: E402
import xwayland_server  # noqa: E402

# Repair call sites name neutral needs; native package names belong only to
# the profile/backends. Table entries and literal arguments both count.
REPAIR_SOURCES = (
    "src/bin/seeddeskctl/preflight.rs",
    "src/bin/seeddeskctl/preflight/host.rs",
    "src/bin/seeddeskctl/preflight/agents.rs",
    "crates/seeddesk-shell-paint/src/raster.rs",
    "crates/seeddesk-mutator-backend/src/vm_controller/planning.rs",
    "crates/seeddesk-locale/build.rs",
    "scripts/cargo.sh",
    "scripts/xwayland_server.py",
)
APT_REPAIR = re.compile(r"apt(?:-get)? install")
NEED_PAIR = re.compile(r'\(\s*(?:[A-Z][A-Z0-9_]*|"[^"\n]*")\s*,\s*"([a-z0-9][a-z0-9-]*)"\s*,?\s*\)')
NEED_ARGUMENTS = re.compile(r'\brepair\(\s*&?\[([^]]*)\]')
NEED_COMMAND = re.compile(r'host_repair\.py["\']?\s+([a-z0-9][a-z0-9-]*)')
NEED_TEXT = re.compile(r'\bneeds? ([a-z0-9]+(?:-[a-z0-9]+)+)')


def repaired_needs(text: str) -> set[str]:
    found = set(NEED_PAIR.findall(text)) | set(NEED_COMMAND.findall(text)) | set(NEED_TEXT.findall(text))
    arguments = NEED_ARGUMENTS.findall(text)
    arguments += re.findall(r'\bhost_repair\.repair\([^,\n]+,\s*\[([^]]*)\]', text)
    for values in arguments:
        found.update(re.findall(r'''["']([a-z0-9][a-z0-9-]*)["']''', values))
    return found


FIXTURE_RELEASE = "fixture-1"


def document(packages: list[dict], environment: list[str] | None = None) -> bytes:
    needs, mappings = [], {}
    for index, package in enumerate(packages, 1):
        need = {"id": f"need-{index}", "tier": package["tier"], "for": package["for"]}
        if "minimum_version" in package:
            need["minimum_version"] = package["minimum_version"]
        needs.append(need)
        mappings[need["id"]] = {key: package[key] for key in ("name", "alternatives") if key in package}
    return json.dumps({"schema": 3, "needs": needs, "profiles": [{
        "id": "fixture", "backend": "dpkg", "unlock_pam_policy": "config/pam/seeddesk-unlock",
        "family": [{"id": "fixture"}], "packages": mappings, "test_environment": environment or [],
        "releases": [{"id": FIXTURE_RELEASE, "validated": True, "matches": [{"id": "fixture", "version_id": "1"}]}]}]}).encode()


def parse(data: bytes):
    return host_requirements.parse(data, profile=FIXTURE_RELEASE)


def requirements_document() -> dict:
    return json.loads((ROOT / host_requirements.REQUIREMENTS_FILE).read_bytes())


def completed(code: int = 0, stdout: str = "", stderr: str = "", args=()):
    return subprocess.CompletedProcess(list(args), code, stdout, stderr)


def patch_run(*, return_value=None, side_effect=None):
    if side_effect is not None:
        return mock.patch.object(host_requirements.subprocess, "run", side_effect=side_effect)
    return mock.patch.object(host_requirements.subprocess, "run", return_value=return_value)


def write_os_release(test_case: unittest.TestCase, text: str) -> Path:
    return support.write_file(support.temp_dir(test_case) / "os-release", text)


def assemblable(requirements):
    """A declared gap refuses claim assembly. Checks of the rest of a profile's
    claims treat its gaps as exempt, and gap refusal is tested on its own."""
    return replace(requirements, packages=tuple(
        replace(package, gap=None, not_applicable=package.gap) if package.gap is not None else package
        for package in requirements.packages))


class TheListTests(unittest.TestCase):
    def test_account_settings_declare_native_profile_and_password_packages(self) -> None:
        for profile, native_passwd in (("ubuntu-24.04", "passwd"), ("arch", "shadow")):
            requirements = host_requirements.load(ROOT, profile=profile)
            packages = {package.need_id: package for package in requirements.in_tiers(["install"])}
            with self.subTest(profile=profile):
                self.assertEqual(packages["account-profiles"].name, "accountsservice")
                self.assertEqual(packages["account-password"].name, native_passwd)

    def setUp(self) -> None:
        self.requirements = host_requirements.load(ROOT, profile="ubuntu-24.04")
        self.declared = {need["id"] for need in requirements_document()["needs"]}

    def test_every_repair_a_person_is_shown_names_a_declared_need(self) -> None:
        for source in REPAIR_SOURCES:
            text = (ROOT / source).read_text(encoding="utf-8")
            self.assertIsNone(APT_REPAIR.search(text), f"{source} still embeds a package backend's repair command")
            needs = repaired_needs(text)
            self.assertTrue(needs, f"{source} names no need any more; review REPAIR_SOURCES")
            for need in sorted(needs):
                with self.subTest(source=source, need=need):
                    self.assertIn(need, self.declared, f"{source} names need {need}, which the host profiles do not declare")

    def test_repair_references_name_needs_and_preserve_unknown_ids_for_validation(self) -> None:
        self.assertEqual(repaired_needs('repair(&["source-control", "interface-fonts"], false)'),
                         {"source-control", "interface-fonts"})
        self.assertEqual(repaired_needs('(UDISKS_DAEMON_PATH, "removable-storage"),'), {"removable-storage"})
        self.assertEqual(repaired_needs('python3 "$ROOT/scripts/host_repair.py" rust-toolchain'), {"rust-toolchain"})
        self.assertEqual(repaired_needs('repair(&["undeclared-need"], true)'), {"undeclared-need"})

    def test_the_x_server_build_needs_only_what_installing_brings(self) -> None:
        install = {package.need_id for package in self.requirements.in_tiers(["install"])}
        for _command, need in xwayland_server.BUILD_COMMANDS:
            self.assertIn(need, install)
        for _library, need in xwayland_server.BUILD_LIBRARIES:
            self.assertIn(need, install)

    def test_need_repairs_use_each_profile_without_reading_the_host(self) -> None:
        for profile, install, reinstall, verify in (
            ("ubuntu-24.04", "sudo apt install libicu-dev fonts-dejavu-core",
             "sudo apt install --reinstall libicu-dev fonts-dejavu-core", "dpkg-query -W libicu-dev fonts-dejavu-core"),
            ("arch", "sudo pacman -Syu --needed icu ttf-dejavu", "sudo pacman -Syu icu ttf-dejavu", "pacman -T icu ttf-dejavu"),
        ):
            with self.subTest(profile=profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                needs = ["locale-library", "interface-fonts", "locale-library"]
                self.assertEqual(host_repair.repair(requirements, needs), f"{install}. Verify packages: {verify}")
                self.assertEqual(host_repair.repair(requirements, needs, reinstall=True), f"{reinstall}. Verify packages: {verify}")
                with self.assertRaises(host_requirements.RequirementsError):
                    host_repair.repair(requirements, ["undeclared-need"])

    def test_cargo_repair_command_works_with_isolated_python(self) -> None:
        for profile, rules in host_requirements.validated_profiles((ROOT / host_requirements.REQUIREMENTS_FILE).read_bytes()).values():
            with self.subTest(profile=profile.profile_id), tempfile.TemporaryDirectory() as directory:
                identity = Path(directory) / "os-release"
                fields = {"id": "ID", "version_id": "VERSION_ID", "version_id_prefix": "VERSION_ID",
                          "id_like": "ID_LIKE", "ubuntu_codename": "UBUNTU_CODENAME"}
                atomic_file.write_text(identity, "".join(f'{fields[key]}="{value}"\n' for key, value in rules[0].items()))
                result = subprocess.run(["/usr/bin/python3", "-I", "-B", "scripts/host_repair.py",
                                         "--os-release", str(identity), "rust-toolchain"],
                                        cwd=ROOT, capture_output=True, text=True, check=False, timeout=30)
                self.assertEqual(result.stderr, "")
                gap = next(package.gap for package in profile.packages if package.need_id == "rust-toolchain")
                if gap is not None:
                    self.assertEqual(result.returncode, 1)
                    self.assertIn(gap, result.stdout)
                    self.assertIn("scripts/host_requirements.py check", result.stdout)
                    continue
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), host_repair.repair(profile, ["rust-toolchain"]))

    def test_the_job_keys_cover_exactly_the_declared_test_environment(self) -> None:
        with mock.patch.object(host_requirements, "read_os_release", side_effect=AssertionError("tree validation read the host")):
            definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        assert definitions is not None
        profiles = host_requirements.load_profiles(ROOT)
        self.assertEqual(set(definitions.host_packages),
                         {name for profile in profiles.values() for name in profile.test_environment})

    def test_testing_needs_are_never_asked_of_a_fast_install(self) -> None:
        install = {package.name for package in self.requirements.in_tiers(["install"])}
        for name in ("qemu-system-x86", "qemu-utils", "cloud-image-utils", "gdb", "pulseaudio"):
            self.assertNotIn(name, install, f"{name} serves only the tests")
        for requirements in host_requirements.load_profiles(ROOT).values():
            install = {package.need_id for package in requirements.in_tiers(["install"])}
            development = {package.need_id for package in requirements.in_tiers(["development"])}
            for need in ("media-pipeline-tools", "media-pipeline-sharing", "media-pipeline-plugins"):
                with self.subTest(profile=requirements.profile_id, need=need):
                    self.assertNotIn(need, install, f"{need} serves only the tests")
                    self.assertIn(need, development)



class ParsingTests(unittest.TestCase):
    def test_a_well_formed_list_reads(self) -> None:
        requirements, problems = parse(document(
            [{"name": "rustup", "tier": "install", "for": "builds"},
             {"name": "libavcodec60", "tier": "install", "for": "recording",
              "alternatives": ["libavcodec-extra60"]}],
            ["libavcodec-extra60", "libavcodec60"]))
        self.assertEqual(problems, [])
        assert requirements is not None
        self.assertEqual(requirements.test_environment, ("libavcodec-extra60", "libavcodec60"))

    def test_what_a_list_may_not_say(self) -> None:
        for name, packages, environment, fragment in (
            ("an option", [{"name": "-y", "tier": "install", "for": "x"}], [], "invalid native package name"),
            ("an unknown tier", [{"name": "a", "tier": "later", "for": "x"}], [], "has an invalid tier"),
            ("no reason", [{"name": "a", "tier": "install", "for": " "}], [], "must say what it is for"),
            ("a repeat", [{"name": "a", "tier": "install", "for": "x", "alternatives": ["a"]}],
             [], "declares a package twice"),
            ("an undeclared key", [{"name": "a", "tier": "install", "for": "x"}], ["b"],
             "test_environment must name mapped packages"),
        ):
            with self.subTest(name):
                requirements, problems = parse(document(packages, environment))
                self.assertIsNone(requirements)
                self.assertTrue(any(fragment in problem for problem in problems), problems)

    def test_the_keyed_packages_are_the_profiles_test_environment(self) -> None:
        definitions = test_job_model.Definitions(jobs=(), groups={}, hub_files=(), host_packages=())
        replaced, problems = test_job_model.with_host_requirements(
            definitions, document([{"name": "gcc", "tier": "install", "for": "x"}], ["gcc"]))
        self.assertEqual((replaced.host_packages, problems), (("gcc",), []))
        unchanged, problems = test_job_model.with_host_requirements(definitions, None)
        self.assertEqual((unchanged.host_packages, problems), ((), []))

    def test_only_schema_3_is_read(self) -> None:
        for schema in (1, 2, "3"):
            data = json.dumps({"schema": schema, "packages": [], "test_environment": []}).encode()
            with self.subTest(schema=schema):
                requirements, problems = parse(data)
                self.assertIsNone(requirements)
                self.assertTrue(problems)
                with self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.validated_profiles(data)


class MissingTests(unittest.TestCase):
    def setUp(self) -> None:
        requirements, _ = parse(document([
            {"name": "rustup", "tier": "install", "for": "builds"},
            {"name": "libavcodec60", "tier": "install", "for": "recording", "alternatives": ["libavcodec-extra60"]},
            {"name": "gdb", "tier": "development", "for": "backtraces"},
        ]))
        assert requirements is not None
        self.requirements = requirements

    def names(self, tier: str, installed: set[str]) -> list[str]:
        return [package.name for package in host_requirements.missing(
            self.requirements, host_requirements.tiers_for(tier), installed.__contains__)]

    def test_an_alternative_does_the_packages_job(self) -> None:
        self.assertEqual(self.names("development", {"rustup", "gdb", "libavcodec-extra60"}), [])

    def test_a_fast_install_asks_only_for_its_own_tier(self) -> None:
        self.assertEqual(self.names("install", set()), ["rustup", "libavcodec60"])
        self.assertEqual(self.names("development", set()), ["rustup", "libavcodec60", "gdb"])

    def test_the_gate_refuses_with_one_command_for_every_tier(self) -> None:
        refusal = host_requirements.gate_refusal(self.requirements, {"rustup", "libavcodec60"}.__contains__)
        assert refusal is not None
        self.assertIn("Repair: sudo apt install gdb.", refusal)
        self.assertIsNone(host_requirements.gate_refusal(
            self.requirements, {"rustup", "libavcodec60", "gdb"}.__contains__))

    def test_the_description_names_both_ways_to_install(self) -> None:
        missing = host_requirements.missing(self.requirements, ["install", "development"], set().__contains__)
        text = host_requirements.describe(missing, "this account has not installed Rust 1.97.1, the release SeedDesk pins",
                                          "development")
        self.assertIn("  sudo make run-fast", text)
        self.assertIn("sudo apt install rustup libavcodec60 gdb", text)
        self.assertIn("./scripts/cargo.sh install-toolchain", text)


class MinimumVersionTests(unittest.TestCase):
    def test_libpam_declares_the_confdir_abi_minimum(self):
        package = next(package for package in host_requirements.load(ROOT, profile="ubuntu-24.04").packages if package.name == "libpam0g")
        self.assertEqual(package.minimum_version, "1.4")

    def test_debian_ordering_includes_prereleases_revisions_and_epochs(self):
        for version, sufficient in (("1.3.1-5", False), ("1.4~rc1", False), ("1.4", True),
                                    ("1.4.0-1", True), ("1.5.3-5ubuntu5.7", True), ("1:1.3", True)):
            with patch_run(return_value=completed(0 if sufficient else 1)) as run:
                self.assertEqual(host_requirements.version_at_least(version, "1.4"), sufficient, version)
                self.assertEqual(run.call_args.args[0], ['/usr/bin/dpkg', '--compare-versions', version, 'ge', '1.4'])

    def test_invalid_minimum_versions_are_rejected(self):
        for value in (None, "", "-y", "1.4 extra", "1.4\n", "1.4;echo"):
            requirements, problems = parse(document([
                {"name": "libpam0g", "tier": "install", "for": "unlock", "minimum_version": value}]))
            self.assertIsNone(requirements)
            self.assertTrue(any("minimum_version" in problem for problem in problems))

    def test_an_installed_old_library_is_missing_in_both_launch_and_gate_probes(self):
        requirements, problems = parse(document([
            {"name": "libpam0g", "tier": "install", "for": "unlock", "minimum_version": "1.4"}]))
        self.assertEqual(problems, [])
        for version, expected in (("1.3.1-5", ["libpam0g"]), ("1.5.3-5ubuntu5.7", [])):
            query = completed(0, f"libpam0g:amd64\tii \t{version}\n")
            def run(arguments, **keywords):
                if arguments[0] == "dpkg-query":
                    return query
                self.assertEqual(arguments, ['/usr/bin/dpkg', '--compare-versions', version, 'ge', '1.4'])
                return completed(1 if expected else 0, args=arguments)
            with patch_run(side_effect=run):
                absent = host_requirements.probe_missing(requirements, host_requirements.TIERS)
                self.assertEqual([package.name for package in absent], expected)
                present = host_requirements.installed_packages(["libpam0g"], host_requirements.minimum_versions(requirements.packages))
                self.assertEqual(host_requirements.gate_refusal(requirements, present.__contains__) is not None, bool(expected))

    def test_a_failed_version_probe_never_counts_as_a_satisfied_requirement(self):
        with patch_run(return_value=completed(2)):
            with self.assertRaises(host_requirements.RequirementsError):
                host_requirements.version_at_least("1.4", "1.4")


class NativeToolchainTests(unittest.TestCase):

    def test_the_c_toolchain_answers_every_alternative_and_every_missing_package(self):
        import native_toolchain

        requirements = host_requirements.load(ROOT, profile="ubuntu-24.04")
        backend = host_requirements.BACKENDS[requirements.backend]
        with patch.object(backend, "environment_versions",
                          side_effect=lambda names: tuple((name, None) for name in sorted(names))) as versions:
            identity = native_toolchain.installed_identity(
                ROOT, ("c-compiler", "media-codecs", "virtual-machine-package-signatures"),
                requirements=requirements)
        self.assertEqual(versions.call_args.args[0], ["gcc", "libavcodec60", "libavcodec-extra60"])
        self.assertEqual(identity, {"profile": "ubuntu-24.04", "packages": {
            "gcc": None, "libavcodec-extra60": None, "libavcodec60": None}})
        arch = host_requirements.load(ROOT, profile="arch")
        with self.assertRaises(host_requirements.RequirementsError):
            native_toolchain.installed_identity(ROOT, ("no-such-need",), requirements=arch)
        gapped = replace(arch, packages=tuple(replace(package, gap="no safe package")
                                              if package.need_id == "c-compiler" else package
                                              for package in arch.packages))
        with self.assertRaises(host_requirements.RequirementsError):
            native_toolchain.installed_identity(ROOT, native_toolchain.C_TOOLCHAIN_NEEDS, requirements=gapped)


class NativeMappingMinimumTests(unittest.TestCase):
    def source(self, backend, minimum):
        return {"schema": 3,
            "needs": [{"id": "sandbox", "tier": "install", "for": "sandbox inputs", "minimum_version": "0.10.0"}],
            "profiles": [{"id": "fixture", "backend": backend,
                "unlock_pam_policy": "config/pam/seeddesk-unlock",
                "family": [{"id": "fixture", "release_from": "version_id"}],
                "packages": {"sandbox": {"name": "bubblewrap", "alternatives": ["bwrap-alternative"], "minimum_version": minimum}},
                "test_environment": [],
                "releases": [
                    {"id": "fixture-1", "validated": True, "matches": [{"id": "fixture", "version_id": "1"}]},
                    {"id": "fixture-2", "validated": False, "matches": [{"id": "fixture", "version_id": "2"}],
                     "packages": {"sandbox": {"name": "bubblewrap"}}}]},
                {"id": "other", "backend": backend,
                 "unlock_pam_policy": "config/pam/seeddesk-unlock",
                 "family": [{"id": "other"}], "test_environment": [],
                 "packages": {"sandbox": {"name": "bubblewrap"}},
                 "releases": [{"id": "other", "validated": True, "matches": [{"id": "other"}]}]}]}

    def test_native_override_is_local_and_other_mappings_fall_back_to_the_need(self):
        for backend, minimum in (("dpkg", "0.9.0-1ubuntu0.1"), ("pacman", "1:0.9_rc1-2"), ("dnf", "1:0.9^git-2.fc42")):
            with self.subTest(backend=backend):
                source = self.source(backend, minimum)
                profiles = host_requirements.parse_profiles(source)
                self.assertEqual([profiles[id][0].packages[0].minimum_version for id in ("fixture-1", "fixture-2", "other")],
                                 [minimum, "0.10.0", "0.10.0"])
                self.assertEqual(profiles.families[0].base.packages[0].minimum_version, minimum)
                requirement = profiles["fixture-1"][0]
                package = requirement.packages[0]
                self.assertEqual(host_requirements.minimum_versions(requirement.packages),
                                 {"bubblewrap": minimum, "bwrap-alternative": minimum})
                with mock.patch.object(host_requirements, "installed_packages", return_value=set()) as query:
                    self.assertEqual(host_requirements.probe_missing(requirement, ("install",)), (package,))
                    self.assertEqual(query.call_args.args[1], {"bubblewrap": minimum, "bwrap-alternative": minimum})
                    self.assertEqual(query.call_args.kwargs, {"backend": backend})
                compare = mock.Mock(return_value=False)
                self.assertEqual(host_requirements.unavailable(requirement, ("install",), {"bubblewrap": "0.8"}, compare), (package,))
                compare.assert_called_once_with("0.8", minimum)
                del source["needs"][0]["minimum_version"]
                profiles = host_requirements.parse_profiles(source)
                self.assertEqual(profiles["fixture-1"][0].packages[0].minimum_version, minimum)
                self.assertIsNone(profiles["fixture-2"][0].packages[0].minimum_version)

    def test_native_overrides_reject_invalid_versions_and_non_package_mappings(self):
        for backend, invalid in (("dpkg", "v0.9"), ("pacman", "0.9/bad"), ("dnf", "0.9-1-extra")):
            for minimum in (None, False, 3, "", "0.9 extra", "0.9\n", invalid):
                with self.subTest(backend=backend, minimum=minimum), self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.parse_profiles(self.source(backend, minimum))
            for kind in ("gap", "not_applicable"):
                source = self.source(backend, "0.9")
                source["profiles"][0]["packages"]["sandbox"] = {kind: "not available", "minimum_version": "0.9"}
                with self.subTest(backend=backend, kind=kind), self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.parse_profiles(source)

    def test_effective_minima_must_agree_for_a_shared_provider(self):
        source = self.source("dpkg", "0.9.0-1ubuntu0.1")
        source["needs"].append({"id": "second", "tier": "install", "for": "same provider", "minimum_version": "0.10.0"})
        for profile in source["profiles"]:
            profile["packages"]["second"] = {"name": "bubblewrap"}
        with self.assertRaisesRegex(host_requirements.RequirementsError, "conflicting minimum versions"):
            host_requirements.parse_profiles(source)

    def test_ubuntu_backport_updates_stale_packages_and_accepts_installed_mint_revision(self):
        profile = host_requirements.load(ROOT, profile="ubuntu-24.04")
        package = next(p for p in profile.packages if p.need_id == "application-sandbox")
        requirements = replace(profile, packages=(package,))
        for version, sufficient in (("0.9.0-1build1", False), ("0.9.0-1ubuntu0.1", True), ("0.9.0-1ubuntu0.3", True)):
            def run(arguments, **keywords):
                if arguments[0] == "dpkg-query":
                    return completed(0, f"bubblewrap\tii \t{version}\n", args=arguments)
                self.assertEqual(arguments, ["/usr/bin/dpkg", "--compare-versions", version, "ge", "0.9.0-1ubuntu0.1"])
                return completed(0 if sufficient else 1, args=arguments)
            with self.subTest(version=version), patch_run(side_effect=run):
                absent = host_requirements.probe_missing(requirements, ("install",))
            self.assertEqual(absent, () if sufficient else (package,))
            if absent:
                notice = host_requirements.describe(absent, None, "install", requirements.backend)
                self.assertIn("bubblewrap (>= 0.9.0-1ubuntu0.1)", notice)
                self.assertIn("sudo apt install bubblewrap", notice)

    def test_application_sandbox_declares_the_native_option_floor(self):
        for profile, minimum in (("ubuntu-24.04", "0.9.0-1ubuntu0.1"), ("fedora-44", "0.12.0"), ("arch", "0.12.0")):
            with self.subTest(profile=profile):
                requirements = host_requirements.load(ROOT, profile=profile)
                package = next(p for p in requirements.packages if p.need_id == "application-sandbox")
                self.assertEqual(package.minimum_version, minimum)


class DistributionProfilesTests(unittest.TestCase):
    def profile(self, id: str) -> host_requirements.Requirements:
        return host_requirements.load(ROOT, profile=id)

    def test_the_ubuntu_requirement_view_matches_the_reviewed_packages(self):
        import hashlib
        requirements = self.profile('ubuntu-24.04')
        packages = [dict(name=p.name, tier=p.tier, **{'for': p.purpose},
                         **({'alternatives': list(p.alternatives)} if p.alternatives else {}),
                         **({'minimum_version': p.minimum_version} if p.minimum_version else {}))
                    for p in requirements.packages if p.not_applicable is None]
        audio = next(package for package in packages if package['name'] == 'pulseaudio')
        self.assertEqual(audio.pop('alternatives'), ['pipewire-pulse'])
        discovery = next(package for package in packages if package['name'] == 'pkg-config')
        self.assertEqual(discovery.pop('alternatives'), ['pkgconf'])
        material = {'packages': packages, 'test_environment': list(requirements.test_environment)}
        encoded = json.dumps(material, sort_keys=True, separators=(',', ':')).encode()
        # Pin the reviewed requirement view after checking provider alternatives.
        # Native QR/C++ providers are install needs.
        # The Vulkan loader and Mesa lavapipe serve rendering tests and belong
        # to development and the pinned test environment on every host.
        # Includes reviewed GVfs/USB/FUSE and PipeWire V4L2 providers.
        # Attended remote input adds libeis1 at runtime and libei1 for the
        # approved EIS/VT test client, both in the pinned test environment.
        # Native network shares reuse gvfs-backends on Ubuntu, NFS shares too;
        # the fixture's explicitly declared openssl command is a development
        # requirement.
        # Account settings add AccountsService and the installed passwd tool.
        # The managed X server's libXau and XDMCP development files are named
        # install needs, no longer only libxcb1-dev's dependencies.
        # pw-dump is its own screen-sharing need, which pipewire-bin also serves.
        # acl supplies setfacl for the namespace entry's desktop-account grant.
        # The file-type check adds libglib2.0-bin's gio and shared-mime-info.
        # Bubblewrap needs Ubuntu's --ro-bind-fd security backport.
        # Settings tests load the NetworkManager typelib through their private fixture.
        # xdg-dbus-proxy filters each sandboxed app's private session bus, installed
        # and in the pinned test environment.
        # util-linux is named for runuser and flock only: File Explorer no
        # longer runs lsblk.
        # passt's pasta connects each sandboxed app with internet access to the
        # network: installed, and a host need of the one job testing it for real.
        self.assertEqual(hashlib.sha256(encoded).hexdigest(),
                         'ea3e4763db43f950d707a599bc73e81990239fac143d23f08fe7dd0c1d1eb46d')

    def test_qr_native_build_and_runtime_needs_map_to_the_reviewed_providers(self):
        needs = ('cxx-compiler', 'cxx-compiler-target', 'cxx-library-headers',
                 'cxx-library-runtime', 'qr-reader-library', 'qr-reader-runtime',
                 'native-unwind-runtime', 'qr-reader-support', 'qr-reader-image-support',
                 'qr-reader-compression-support')
        for profile, expected in (
            ('ubuntu-24.04', ('g++', 'g++-13-x86-64-linux-gnu', 'libstdc++-13-dev',
                             'libstdc++6', 'libzxing-dev', 'libzxing3', 'libgcc-s1')),
            ('arch', ('gcc', 'libstdc++', 'zxing-cpp', 'libgcc', 'zint', 'libpng', 'zlib')),
        ):
            with self.subTest(profile=profile):
                requirements = self.profile(profile)
                self.assertEqual(requirements.names_for_needs(needs), expected)
                for need in needs:
                    package = next(p for p in requirements.packages if p.need_id == need)
                    self.assertEqual(package.tier, 'install')
                    if need in ('qr-reader-library', 'qr-reader-runtime'):
                        self.assertEqual(package.minimum_version, '2.2.1')

    def test_native_fixture_dependencies_are_declared_per_profile_and_test_job(self):
        needs = ('test-debian-package-tools', 'test-python-dbus', 'test-python-gobject',
                 'test-compiler-tracer', 'test-network-manager-introspection')
        for profile, expected in (
            ('ubuntu-24.04', ('dpkg', 'python3-dbus', 'python3-gi', 'strace', 'gir1.2-nm-1.0')),
            ('arch', ('dpkg', 'python-dbus', 'python-gobject', 'strace', 'libnm')),
            ('fedora-44', ('dpkg', 'python3-dbus', 'python3-gobject', 'strace', 'NetworkManager-libnm')),
        ):
            with self.subTest(profile=profile):
                requirements = self.profile(profile)
                self.assertEqual(requirements.names_for_needs(needs), expected)
                self.assertEqual({package.tier for package in requirements.packages
                                  if package.need_id in needs}, {'development'})
                self.assertFalse(any(package.need_id in needs
                                     for package in requirements.in_tiers(['install'])))
        definitions, problems = test_job_model.parse_tree_definitions(ROOT)
        self.assertEqual(problems, [])
        for job in ('py-gate-lanes', 'py-vm-harness-runtime'):
            self.assertIn(needs[0], definitions.by_id[job].host_needs)
        self.assertEqual(definitions.by_id['tests-app-settings'].host_needs, (*needs[1:3], needs[4]),
                         'Settings tests omitted their private NetworkManager typelib need')
        self.assertNotIn(needs[1], definitions.by_id['build-rust-app-settings'].host_needs)
        self.assertNotIn(needs[4], definitions.by_id['build-rust-app-settings'].host_needs)
        capabilities = json.loads((ROOT / 'config/test-capabilities.json').read_text())
        selectors = [selector for selector in capabilities['skips']
                     if selector['capability'] == 'compiler-trace']
        self.assertTrue(selectors)
        for selector in selectors:
            self.assertEqual(selector['runner'], 'python')
            jobs = [job for job in definitions.jobs
                    if '--pattern ' + selector['module'] + '.py' in job.command]
            self.assertTrue(jobs, selector)
            for job in jobs:
                self.assertIn(needs[3], job.host_needs, job.id)


    def load_os_release(self, text: str) -> host_requirements.Requirements:
        return host_requirements.load(ROOT, os_release=write_os_release(self, text))

    def test_identity_is_injected_with_fixture_files_and_selects_exactly_one_profile(self):
        for text, expected in (
            ('ID=ubuntu\nVERSION_ID="24.04"\n', 'ubuntu-24.04'),
            ('ID=linuxmint\nID_LIKE="ubuntu debian"\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n', 'ubuntu-24.04'),
            ('ID=arch\n', 'arch'),
        ):
            self.assertEqual(self.load_os_release(text).profile_id, expected)
        # A known family's release that is not declared resolves unvalidated,
        # named by its own base release; Mint's comes from UBUNTU_CODENAME.
        for text, expected in (
            ('ID=ubuntu\nVERSION_ID="26.04"\nUBUNTU_CODENAME=resolute\n', 'ubuntu-26.04'),
            ('ID=linuxmint\nID_LIKE="ubuntu debian"\nVERSION_ID=23\nUBUNTU_CODENAME=resolute\n', 'ubuntu-resolute'),
            ('ID=linuxmint\nID_LIKE=ubuntu\nVERSION_ID=220\nUBUNTU_CODENAME=noble\n', 'ubuntu-noble'),
        ):
            selected = self.load_os_release(text)
            self.assertEqual((selected.profile_id, selected.family, selected.validated), (expected, 'ubuntu', False))
            self.assertEqual(selected.packages, self.profile('ubuntu-24.04').packages)
        self.assertTrue(self.profile('ubuntu-24.04').validated and self.profile('arch').validated)
        # Fedora 44 is validated with its guest recipe; other Fedora releases
        # take the family's names, unvalidated.
        for text, expected, validated in (('ID=fedora\nVERSION_ID=44\nVARIANT_ID=workstation\n', 'fedora-44', True),
                                          ('ID=fedora\nVERSION_ID=45\n', 'fedora-45', False)):
            selected = self.load_os_release(text)
            self.assertEqual((selected.profile_id, selected.family, selected.backend, selected.validated),
                             (expected, 'fedora', 'dnf', validated))
            self.assertEqual(selected.packages, self.profile('fedora-44').packages)
        # ID_LIKE alone never admits a derivative, and a family member must
        # name its release.
        for text in ('ID=opensuse-tumbleweed\nID_LIKE="opensuse suse"\nVERSION_ID=20261001\n',
                     'ID=nobara\nID_LIKE="rhel centos fedora"\nVERSION_ID=43\n', 'ID=fedora\n',
                     'ID=pop\nID_LIKE="ubuntu debian"\nVERSION_ID=24.04\nUBUNTU_CODENAME=noble\n',
                     'ID=zorin\nID_LIKE="ubuntu debian"\nVERSION_ID=17\n', 'ID=ubuntu\n',
                     'ID=linuxmint\nVERSION_ID=22.3\nUBUNTU_CODENAME=noble\n', 'ID=linuxmint\nID_LIKE=ubuntu\nVERSION_ID=23\n'):
            path = write_os_release(self, text)
            with self.assertRaisesRegex(host_requirements.RequirementsError, 'unsupported.*HOST_DISTRIBUTIONS'):
                host_requirements.load(ROOT, os_release=path)

    def test_release_overrides_replace_only_their_needs(self):
        document = requirements_document()
        ubuntu = document['profiles'][0]
        ubuntu['releases'].append({'id': 'ubuntu-26.04', 'validated': False,
                                   'matches': [{'id': 'ubuntu', 'version_id': '26.04'}],
                                   'packages': {'source-control': {'name': 'git-renamed', 'for': 'a renamed fixture package'}}})
        profiles = host_requirements.validated_profiles(json.dumps(document).encode())
        declared = host_requirements.select_profile(profiles, {'ID': 'ubuntu', 'VERSION_ID': '26.04'})
        noble = profiles['ubuntu-24.04'][0]
        self.assertEqual((declared.profile_id, declared.validated), ('ubuntu-26.04', False))
        changed = [(a.need_id, a.name, b.name) for a, b in zip(noble.packages, declared.packages) if a != b]
        self.assertEqual(changed, [('source-control', 'git', 'git-renamed')])
        self.assertEqual(host_requirements.select_profile(profiles, {'ID': 'ubuntu', 'VERSION_ID': '24.04'}), noble)
        ubuntu['releases'][1]['matches'].append({'id': 'ubuntu', 'version_id_prefix': '24'})
        overlapping = host_requirements.validated_profiles(json.dumps(document).encode())
        with self.assertRaisesRegex(host_requirements.RequirementsError, 'more than one ubuntu release'):
            host_requirements.select_profile(overlapping, {'ID': 'ubuntu', 'VERSION_ID': '24.04'})

    def test_profiles_validate_unselected_mappings_capabilities_and_ambiguity(self):
        document = requirements_document()
        for mutate in (
            lambda d: d['profiles'][0]['packages'].pop('source-control'),
            lambda d: d['profiles'][0]['packages']['source-control'].update(name='-S'),
            lambda d: d['profiles'][0].update(backend='unknown'),
            lambda d: d['profiles'][0].update(capabilities={'missing': {'available': False}}),
            lambda d: d['profiles'][0]['packages']['source-control'].update(gap='unavailable'),
            lambda d: d['profiles'][0].update(test_environment=['never-mapped']),
            lambda d: d['profiles'].append({**d['profiles'][1], 'id': 'another-arch'}),
        ):
            changed = json.loads(json.dumps(document))
            mutate(changed)
            requirements, problems = host_requirements.parse(json.dumps(changed).encode(), identity={'ID': 'arch'})
            self.assertIsNone(requirements)
            self.assertTrue(problems)
        for text in ('ID="arch\n', 'ID=arch extra\n', 'ID=arch\nID=ubuntu\n'):
            with self.assertRaises(host_requirements.RequirementsError):
                host_requirements.parse_os_release(text)

    def test_private_audio_providers_satisfy_development_and_fixture_gaps_refuse(self):
        requirements = self.profile('arch')
        present = {p.name for p in requirements.packages}
        self.assertIsNone(host_requirements.gate_refusal(requirements, present.__contains__))
        audio = next(p for p in requirements.packages if p.need_id == 'private-test-audio-server')
        self.assertEqual((audio.name, audio.alternatives), ('pipewire-pulse', ('pulseaudio',)))
        alternative = (present - {'pipewire-pulse'}) | {'pulseaudio'}
        self.assertIsNone(host_requirements.gate_refusal(requirements, alternative.__contains__))
        requirements = replace(requirements, packages=tuple(
            replace(p, gap='fixture capability is unavailable') if p is audio else p
            for p in requirements.packages))
        self.assertEqual(host_requirements.missing(requirements, ['install'], present.__contains__), ())
        reason = host_requirements.gate_refusal(requirements, present.__contains__)
        self.assertIn('pipewire-pulse', reason)
        self.assertNotIn('pacman -S', reason)
        with mock.patch.object(host_requirements, 'installed_packages', return_value=present), \
             mock.patch.object(host_requirements, 'load', return_value=requirements), \
             mock.patch('sys.stderr', new=io.StringIO()) as errors:
            self.assertEqual(host_requirements.gate(ROOT), 78)
            self.assertIn(host_requirements.HOST_UNUSABLE_PREFIX, errors.getvalue())
        self.assertIn('sudo pacman -Syu --needed', host_requirements.describe(
            host_requirements.missing(requirements, ['install'], set().__contains__), None, 'install', 'pacman'))

    def test_held_installed_dependencies_are_present_in_both_dpkg_query_orders(self):
        backend = host_requirements.BACKENDS['dpkg']
        for key_order in (False, True):
            for status in ('ii ', 'hi ', 'iiR', 'hiR', 'rc ', 'hu ', 'iU '):
                with self.subTest(key_order=key_order, status=status):
                    fields = ('pam', '1.7', status) if key_order else ('pam:amd64', status, '1.7')
                    with patch_run(return_value=completed(0, '\t'.join(fields) + '\n')):
                        expected = {'pam': '1.7'} if status[:2] in ('ii', 'hi') else {}
                        self.assertEqual(backend.versions(['pam'], key_order=key_order), expected)

    def test_both_package_backends_run_on_every_host_with_fixture_outputs(self):
        for backend, output, stderr, expected in (
            ('dpkg', 'pam:amd64\tii \t1.7.2-2\nold\trc \t9\n', '', {'pam': '1.7.2-2'}),
            ('pacman', 'pam 1.7.2-2\nffmpeg 2:9.0-1\n', "error: package 'old' was not found\n", {'pam': '1.7.2-2', 'ffmpeg': '2:9.0-1'}),
        ):
            tool = host_requirements.BACKENDS[backend]
            with patch_run(return_value=completed(1, output, stderr)) as run:
                self.assertEqual(tool.versions(['pam', 'old', 'ffmpeg']), expected)
                self.assertEqual(run.call_args.args[0][0], tool.query_tool)
                self.assertIn('-W' if backend == 'dpkg' else '-Q', run.call_args.args[0])
            with patch_run(side_effect=FileNotFoundError('fixture missing tool')):
                with self.assertRaisesRegex(host_requirements.RequirementsError, 'could not say which packages'):
                    tool.versions(['pam'])
            with patch_run(return_value=completed(2)):
                with self.assertRaises(host_requirements.RequirementsError):
                    tool.versions(['pam'])
        for output, expected in (('-1\n', False), ('0\n', True), ('1\n', True)):
            with patch_run(return_value=completed(0, output)) as run:
                self.assertEqual(host_requirements.BACKENDS['pacman'].version_at_least('1:1.7-2', '1.4'), expected)
                self.assertEqual(run.call_args.args[0], ['/usr/bin/vercmp', '1:1.7-2', '1.4'])
        for output in ('', 'nonsense'):
            with patch_run(return_value=completed(0, output)):
                with self.assertRaises(host_requirements.RequirementsError):
                    host_requirements.BACKENDS['pacman'].version_at_least('1.7', '1.4')
        pacman = host_requirements.BACKENDS['pacman']
        self.assertEqual(pacman.native_package_format, '.pkg.tar.xz')
        self.assertEqual(pacman.install_command(['pam', 'pam']), 'sudo pacman -Syu --needed pam')
        self.assertEqual(pacman.remove_command(['pam']), 'sudo pacman -R pam')
        self.assertEqual(pacman.archive_install_command(['./a.pkg.tar.xz']), 'sudo pacman -U -- ./a.pkg.tar.xz')


def apt_cache_policy(names, *, absent=(), virtual=(), versions=None):
    records = []
    for name in names:
        if name in absent:
            continue
        candidate = "(none)" if name in virtual else (versions or {}).get(name, "1:2.0-1ubuntu1")
        records.append(f"{name}:\n  Installed: (none)\n  Candidate: {candidate}\n  Version table:\n"
                       + ("" if name in virtual else f"     {candidate} 500\n        500 http://archive.ubuntu.com/ubuntu resolute/main amd64 Packages\n"))
    return "".join(records)


class UnvalidatedReleaseTests(unittest.TestCase):

    RESOLUTE = 'ID=ubuntu\nVERSION_ID="26.04"\nUBUNTU_CODENAME=resolute\n'

    def setUp(self):
        self.os_release = write_os_release(self, self.RESOLUTE)
        self.requirements = host_requirements.load(ROOT, os_release=self.os_release)
        self.commands = []

    def fake(self, *, absent=(), virtual=(), versions=None, older=()):
        def run(command, **kwargs):
            self.commands.append((list(command), kwargs))
            if command[0] == '/usr/bin/apt-cache':
                self.assertEqual(command[1], 'policy')
                self.assertEqual(kwargs['env'], {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C'})
                self.assertEqual(kwargs['cwd'], '/')
                return completed(0, apt_cache_policy(command[2:], absent=absent, virtual=virtual, versions=versions),
                                 'W: Target Packages is configured multiple times\n', args=command)
            if command[0] == '/usr/bin/dpkg':
                # dpkg --compare-versions VERSION ge MINIMUM
                return completed(1 if command[2] in older else 0, args=command)
            if command[0] == 'dpkg-query':
                return completed(0, ''.join(f'{name}\tii \t1.0\n' for name in command[3:]), args=command)
            raise AssertionError(f'unexpected command {command}')
        return patch_run(side_effect=run)

    def test_apt_cache_policy_offers_only_named_candidates(self):
        backend = host_requirements.BACKENDS['dpkg']
        names = ['gcc', 'mail-transport-agent', 'missing', 'zlib1g-dev']
        output = apt_cache_policy(names, absent=('missing',), virtual=('mail-transport-agent',),
                                  versions={'zlib1g-dev': '1:1.3.dfsg-3.1ubuntu2.2'})
        offered = backend.repository_result(completed(0, output + 'gcc:i386:\n  Candidate: 9\n'), names)
        self.assertEqual(offered, {'gcc': '1:2.0-1ubuntu1', 'zlib1g-dev': '1:1.3.dfsg-3.1ubuntu2.2'})
        self.assertEqual(backend.repository_query(['gcc', 'git']), ['/usr/bin/apt-cache', 'policy', 'gcc', 'git'])
        with self.assertRaisesRegex(host_requirements.RequirementsError, 'apt-cache could not say.*lists are locked'):
            backend.repository_result(completed(100, '', 'E: lists are locked'), names)
        with self.assertRaisesRegex(host_requirements.RequirementsError, 'invalid native package name'):
            backend.available_versions(['-o'])
        with self.assertRaisesRegex(host_requirements.RequirementsError, 'rolling release'):
            host_requirements.BACKENDS['pacman'].available_versions(['gcc'])

    def test_every_offered_package_proceeds_with_one_notice(self):
        stderr = io.StringIO()
        with self.fake(), mock.patch('sys.stderr', stderr):
            status = host_requirements.check(ROOT, 'development', toolchain=False, os_release=self.os_release)
        self.assertEqual(status, 0)
        notices = [line for line in stderr.getvalue().splitlines() if 'not been validated' in line]
        self.assertEqual(notices, [host_requirements.release_notice(self.requirements)])
        self.assertIn('ubuntu-26.04', notices[0])
        queries = [command for command, _ in self.commands if command[0] == '/usr/bin/apt-cache']
        self.assertEqual(len(queries), 1)
        wanted = {name for package in self.requirements.packages if package.gap is None and package.not_applicable is None
                  for name in (package.name, *package.alternatives)}
        self.assertEqual(set(queries[0][2:]), wanted)
        compared = {tuple(command[2:]) for command, _ in self.commands if command[0] == '/usr/bin/dpkg'}
        self.assertIn(('1:2.0-1ubuntu1', 'ge', '2.2.1'), compared)

    def test_missing_needs_and_packages_are_named_with_refresh_advice(self):
        stderr = io.StringIO()
        with self.fake(absent=('git', 'pkg-config'), virtual=('pkgconf',), versions={'libzxing-dev': '2.1.0-1'},
                       older=('2.1.0-1',)), mock.patch('sys.stderr', stderr):
            status = host_requirements.check(ROOT, 'install', toolchain=False, os_release=self.os_release)
        self.assertEqual(status, host_requirements.HOST_UNAVAILABLE_STATUS)
        text = stderr.getvalue()
        self.assertIn('SeedDesk has not been validated on this release (ubuntu-26.04) yet, and this machine\'s package sources do not offer everything it needs:', text)
        self.assertIn('  source-control: git, for every build and launch reads the exact commit of this checkout', text)
        self.assertIn('  native-library-discovery: pkg-config or pkgconf', text)
        self.assertIn('qr-reader-library: libzxing-dev (>= 2.2.1)', text)
        self.assertIn('refresh them with sudo apt update and try again', text)
        self.assertIn('needs its own package names in config/host-requirements.json', text)
        self.assertNotIn('dpkg-query', [command[0] for command, _ in self.commands])
        unoffered = {package.need_id for package in host_requirements.unavailable(
            self.requirements, ['install'], {'git': '1'}, lambda version, minimum: True)}
        self.assertNotIn('source-control', unoffered)
        self.assertIn('native-library-discovery', unoffered)

    def test_validated_releases_never_query_repositories(self):
        stderr = io.StringIO()
        noble = write_os_release(self, 'ID=ubuntu\nVERSION_ID=24.04\n')
        with self.fake(), mock.patch('sys.stderr', stderr):
            self.assertEqual(host_requirements.check(ROOT, 'install', toolchain=False, os_release=noble), 0)
        self.assertNotIn('/usr/bin/apt-cache', [command[0] for command, _ in self.commands])
        self.assertEqual(stderr.getvalue(), '')

    def test_gates_refuse_an_unvalidated_release_naming_the_missing_guest(self):
        stderr = io.StringIO()
        with self.fake(), mock.patch('sys.stderr', stderr):
            status = host_requirements.gate(ROOT, os_release=self.os_release)
        self.assertEqual(status, host_requirements.HOST_UNAVAILABLE_STATUS)
        self.assertEqual(self.commands, [])
        self.assertTrue(stderr.getvalue().startswith(host_requirements.HOST_UNUSABLE_PREFIX))
        self.assertIn('no guest recipe exists for ubuntu-26.04', stderr.getvalue())


class DnfReleaseTests(unittest.TestCase):

    def setUp(self):
        self.os_release = write_os_release(self, 'ID=fedora\nVERSION_ID=45\n')
        self.requirements = host_requirements.load(ROOT, os_release=self.os_release)
        self.backend = host_requirements.BACKENDS['dnf']

    def test_rpm_queries_count_absences_and_refuse_anything_else(self):
        command, environment = self.backend.query(['pam-libs', 'missing'], False)
        self.assertEqual(command, ['/usr/bin/rpm', '-q', '--queryformat=%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n',
                                   'pam-libs', 'missing'])
        self.assertEqual(environment, {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C'})
        self.assertEqual(self.backend.query_result(completed(1, 'pam-libs\t1.7.2-1.fc44\npam-libs\t1.7.2-1.fc44\npackage missing is not installed\n'),
                                                   ['pam-libs', 'missing'], False), {'pam-libs': '1.7.2-1.fc44'})
        for result in (completed(0, 'package missing is not installed\n'), completed(1), completed(0, 'pam-libs 1.7\n'),
                       completed(1, 'package other is not installed\n'), completed(0, 'pam-libs\t1-1\npam-libs\t2-1\n'),
                       completed(0, 'pam-libs\t1-1\n', 'error: rpmdb: damaged\n')):
            with self.subTest(result=result), self.assertRaises(host_requirements.RequirementsError):
                self.backend.query_result(result, ['pam-libs', 'missing'], False)
        many = [f'missing{n}' for n in range(300)]
        self.assertEqual(self.backend.query_result(completed(254, ''.join(f'package {name} is not installed\n' for name in many)), many, False), {})

    def test_minimum_versions_use_rpms_evr_ordering(self):
        self.assertEqual(self.backend.comparison('2.2.1-6.fc44', '2.2.1'),
                         ['/usr/bin/rpm', '--eval', '%{lua:print(rpm.vercmp("2.2.1-6.fc44", "2.2.1"))}'])
        for stdout, expected in (('1\n\n', True), ('0\n', True), ('-1\n', False)):
            self.assertEqual(self.backend.comparison_result(completed(0, stdout)), expected)
        for result in (completed(1, '1'), completed(0, '2'), completed(0, '1', 'error: lua')):
            with self.assertRaises(host_requirements.RequirementsError):
                self.backend.comparison_result(result)
        with self.assertRaisesRegex(host_requirements.RequirementsError, 'invalid native package version'):
            self.backend.version_at_least('1"); os.exit()', '1')

    def test_repository_rows_name_offered_versions(self):
        self.assertEqual(self.backend.repository_query(['gcc']),
                         ['/usr/bin/dnf', '--cacheonly', '--quiet', 'repoquery', '--available', '--latest-limit=1',
                          '--queryformat=%{name}\t%{evr}\n', 'gcc'])
        rows = 'gcc\t16.0.1-0.10.fc45\nzxing-cpp\t2.2.1-7.fc45\nzxing-cpp\t2.2.1-7.fc45\nunrequested\t1-1\n\n'
        self.assertEqual(self.backend.repository_result(completed(0, rows), ['gcc', 'zxing-cpp', 'missing']),
                         {'gcc': '16.0.1-0.10.fc45', 'zxing-cpp': '2.2.1-7.fc45'})
        for code, rows, pattern in ((1, '', 'dnf could not say.*no cache'), (0, 'gcc 16\n', 'unrecognized'),
                                    (0, 'gcc\t1-1\ngcc\t2-1\n', 'two different versions')):
            with self.assertRaisesRegex(host_requirements.RequirementsError, pattern):
                self.backend.repository_result(completed(code, rows, 'Cache-only enabled but no cache for repository'), ['gcc'])
        self.assertIn('sudo dnf makecache', self.backend.repository_refresh_advice())

    def test_account_queries_keep_dnf_log_and_metadata_out_of_the_home(self):
        seen = []
        def run(command, **kwargs):
            private = [argument for argument in command if argument.startswith('--setopt=')]
            seen.append(private)
            for argument in private:
                self.assertTrue(Path(argument.split('=', 2)[2]).parent.exists() or Path(argument.split('=', 2)[2]).exists())
            return completed(0, 'gcc\t16-1\n', args=command)
        with patch_run(side_effect=run), mock.patch.object(host_requirements.os, 'geteuid', return_value=1000):
            self.backend.available_versions(['gcc'])
            self.backend.probe(['/usr/bin/dnf', '--dump-main-config'])
        self.assertEqual([[argument.split('=', 2)[1] for argument in private] for private in seen],
                         [['logdir', 'cachedir'], ['logdir', 'cachedir']])
        self.assertFalse(Path(seen[0][0].split('=', 2)[2]).exists())
        seen.clear()
        with patch_run(side_effect=run), mock.patch.object(host_requirements.os, 'geteuid', return_value=0):
            self.backend.probe(['/usr/bin/dnf', '--dump-main-config'])
        self.assertEqual(seen, [[]])

    def fake(self, *, offered=lambda name: True):
        def run(command, **kwargs):
            if command[0] == '/usr/bin/dnf':
                self.assertEqual(kwargs['env'], {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C'})
                command = [command[0], *(argument for argument in command[1:] if not argument.startswith('--setopt='))]
                return completed(0, ''.join(f'{name}\t9.9-1.fc45\n' for name in command[7:] if offered(name)), args=command)
            if command[:2] == ['/usr/bin/rpm', '--eval']:
                return completed(0, '1\n', args=command)
            if command[:2] == ['/usr/bin/rpm', '-q']:
                return completed(0, ''.join(f'{name}\t1.0-1\n' for name in command[3:]), args=command)
            raise AssertionError(f'unexpected command {command}')
        return patch_run(side_effect=run)

    def test_an_unvalidated_release_with_every_package_offered_continues_with_one_notice(self):
        exempt = assemblable(self.requirements)
        for later, expected in ((False, [host_requirements.release_notice(exempt)]), (True, [])):
            stderr = io.StringIO()
            with self.subTest(later=later), self.fake(), mock.patch.object(host_requirements, 'load', return_value=exempt), \
                    mock.patch('sys.stderr', stderr):
                self.assertEqual(host_requirements.check(ROOT, 'development', toolchain=False,
                                                         os_release=self.os_release, release_notice_later=later), 0)
            self.assertEqual([line for line in stderr.getvalue().splitlines() if 'not been validated' in line], expected)
        self.assertEqual([package.need_id for package in self.requirements.packages if package.gap is not None], [])
        gapped = replace(self.requirements, packages=tuple(
            replace(package, gap="no package provides it") if package.need_id == "rust-toolchain" else package
            for package in self.requirements.packages))
        stderr = io.StringIO()
        with self.fake(), mock.patch.object(host_requirements, 'load', return_value=gapped), \
                mock.patch('sys.stderr', stderr):
            status = host_requirements.check(ROOT, 'install', toolchain=False, os_release=self.os_release)
        self.assertEqual(status, host_requirements.HOST_UNAVAILABLE_STATUS)
        self.assertIn('rust-toolchain: no package provides it', stderr.getvalue())
        self.assertIn('sudo dnf makecache', stderr.getvalue())

    def test_a_deferred_notice_still_precedes_a_refusal_that_ends_the_launch(self):
        exempt = assemblable(self.requirements)
        stderr = io.StringIO()
        with self.fake(), mock.patch.object(host_requirements, 'load', return_value=exempt), \
                mock.patch.object(host_requirements, 'probe_missing', return_value=exempt.packages[:1]), \
                mock.patch('sys.stderr', stderr):
            status = host_requirements.check(ROOT, 'install', toolchain=False, os_release=self.os_release, release_notice_later=True)
        self.assertEqual(status, host_requirements.MISSING_STATUS)
        lines = stderr.getvalue().splitlines()
        self.assertEqual(lines[0], host_requirements.release_notice(exempt))
        self.assertIn('sudo dnf install git', stderr.getvalue())

    def test_run_fast_defers_the_notice_to_the_controller_preflight(self):
        script = (ROOT / 'scripts/run.sh').read_text()
        self.assertIn('host_requirements.py --root "$ROOT" check --tier "$REQUIREMENTS_TIER" --defer-release-notice', script)
        self.assertIn('"$LAUNCH_CONTROLLER" preflight', script)


class DistributionLayerHardeningTests(unittest.TestCase):
    def test_the_shared_corpus_uses_the_production_validator(self):
        corpus = json.loads((ROOT / "config/host-profile-validation-corpus.json").read_text())
        with mock.patch.object(host_requirements, "read_os_release", side_effect=AssertionError("validation read host identity")):
            for fixture in corpus:
                with self.subTest(fixture["name"]):
                    if fixture["valid"]:
                        profiles = host_requirements.validated_profiles(json.dumps(fixture["document"]).encode())
                        self.assertTrue(profiles)
                    else:
                        with self.assertRaises(host_requirements.RequirementsError):
                            host_requirements.validated_profiles(json.dumps(fixture["document"]).encode())

    def test_pacman_only_unknown_requested_packages_can_establish_absence(self):
        backend = host_requirements.BACKENDS["pacman"]
        for code, stdout, stderr, valid in (
            (0, "pam 1.7.2-2\n", "", True),
            (1, "pam 1.7.2-2\n", "error: package 'missing' was not found\n", True),
            (1, "", "error: package 'pam' was not found\nerror: package 'missing' was not found\n", True),
            (1, "", "", False),
            (1, "", "error: config file /etc/pacman.conf could not be read\n", False),
            (1, "", "error: could not open database: Permission denied\n", False),
            (1, "pam 1.7.2-2\n", "error: package 'missing' was not found\nwarning: broken configuration\n", False),
            (1, "", "error: package 'unrequested' was not found\n", False),
            (1, "pam 1.7.2-2\n", "error: package 'pam' was not found\n", False),
            (0, "malformed\n", "", False),
            (2, "", "error: package 'missing' was not found\n", False),
        ):
            with self.subTest(code=code, stderr=stderr), patch_run(return_value=completed(code, stdout, stderr)) as run:
                if valid:
                    found = backend.versions(["pam", "missing"], key_order=True)
                    self.assertEqual(found, {"pam": "1.7.2-2"} if stdout else {})
                    self.assertEqual(run.call_args.kwargs["env"]["LC_ALL"], "C")
                else:
                    with self.assertRaises(host_requirements.RequirementsError):
                        backend.versions(["pam", "missing"], key_order=True)

    def test_os_release_fallback_only_hides_an_absent_primary(self):
        root = support.temp_dir(self)
        primary, fallback = root / "etc/os-release", root / "usr/lib/os-release"
        primary.parent.mkdir(parents=True)
        support.write_file(fallback, "ID=arch\n")
        self.assertEqual(host_requirements.read_os_release(primary, fallback=fallback), {"ID": "arch"})
        support.write_file(primary, "ID=ubuntu\nVERSION_ID=24.04\n")
        self.assertEqual(host_requirements.read_os_release(primary, fallback=fallback)["ID"], "ubuntu")
        support.write_file(primary, 'ID="broken\n')
        with self.assertRaises(host_requirements.HostDistributionUnavailable):
            host_requirements.read_os_release(primary, fallback=fallback)
        primary.unlink()
        primary.symlink_to(root / "missing")
        with self.assertRaises(host_requirements.HostDistributionUnavailable):
            host_requirements.read_os_release(primary, fallback=fallback)

    def test_unsupported_and_unrecognised_identity_are_host_conditions(self):
        path = support.temp_dir(self) / "os-release"
        for text in ("ID=unknown\n", "NAME=unrecognised\n", 'ID="broken\n'):
            atomic_file.write_text(path, text)
            with self.subTest(text=text), mock.patch("sys.stderr", new=io.StringIO()) as errors:
                status = host_requirements.main(["--root", str(ROOT), "--os-release", str(path), "gate"])
                self.assertEqual(status, 78)
                self.assertTrue(errors.getvalue().startswith(host_requirements.HOST_UNUSABLE_PREFIX))
        import test_job_gate
        with mock.patch.object(test_job_gate, "plan_gate", side_effect=test_job_gate.HostUnusable("fixture unsupported host")), \
                mock.patch.object(test_job_gate, "pin_asset_repository_clones"):
            messages = []
            self.assertEqual(test_job_gate.run(ROOT, hand_over=None, full_repository=False, say=messages.append), 78)
            self.assertEqual(messages, ["SeedDesk host unusable: fixture unsupported host"])

    def test_non_applicable_needs_are_silent_and_need_hints_deduplicate_providers(self):
        requirements = host_requirements.load(ROOT, identity={"ID": "arch"})
        policy = next(p for p in requirements.packages if p.need_id == "namespace-policy")
        self.assertIsNotNone(policy.not_applicable)
        self.assertTrue(policy.satisfied(lambda _name: self.fail("non-applicable need was probed")))
        self.assertNotIn("apparmor", requirements.test_environment)
        self.assertEqual(requirements.install_hint(["namespace-policy"]), "")
        gcc = [p.need_id for p in requirements.packages if p.name == "gcc"]
        self.assertGreater(len(gcc), 1)
        self.assertEqual(requirements.install_hint(gcc), "sudo pacman -Syu --needed gcc")
        self.assertEqual(requirements.reinstall_hint(gcc), "sudo pacman -Syu gcc")
        self.assertEqual(requirements.verify_hint(gcc), "pacman -T gcc")
        only_gcc = replace(requirements, packages=tuple(p for p in requirements.packages if p.name == "gcc"))
        refusal = host_requirements.gate_refusal(only_gcc, lambda _: False)
        self.assertIn("the packages gcc that", refusal)
        self.assertNotIn("gcc, gcc", refusal)
        described = host_requirements.describe(only_gcc.packages, None, "install", "pacman")
        self.assertEqual(described.count("  gcc:"), 1)
        self.assertIn("missing 1 package(s)", described)


class PacmanDependencyFixtures(unittest.TestCase):
    def test_dependency_test_preserves_providers_and_versioned_provides(self):
        backend = host_requirements.BACKENDS["pacman"]
        # The fixture models ffmpeg-full and mesa-git providing these names.
        # ALPM, rather than a package-name or upstream-version guess, decides.
        warning = "warning: config file /etc/pacman.conf, line 9: directive 'OldOption' in section 'options' not recognized.\n"
        for code, output, stderr, expected in (
            (0, "", "", {"ffmpeg", "mesa"}),
            (0, "", warning, {"ffmpeg", "mesa"}),
            (127, "ffmpeg>=8\n", warning, {"mesa"}),
            (127, "ffmpeg>=8\nmesa\n", "", set()),
        ):
            with self.subTest(code=code, output=output), patch_run(return_value=completed(code, output, stderr)) as run:
                self.assertEqual(backend.satisfied_packages(["ffmpeg", "mesa"], {"ffmpeg": "8"}), expected)
                self.assertEqual(run.call_args.args[0], [backend.query_tool, "-T", "--", "ffmpeg>=8", "mesa"])
                self.assertEqual(run.call_args.kwargs["cwd"], "/")
        for code, output, stderr in ((1, "", ""), (127, "", ""), (0, "mesa\n", ""), (127, "foreign\n", ""), (0, "", "warning: unknown problem\n"), (127, "mesa\nmesa\n", "")):
            with self.subTest(code=code, output=output, stderr=stderr), patch_run(return_value=completed(code, output, stderr)):
                with self.assertRaises(host_requirements.RequirementsError):
                    backend.satisfied_packages(["ffmpeg", "mesa"], {})

    def test_provider_name_and_version_are_job_key_inputs(self):
        backend = host_requirements.BACKENDS["pacman"]
        with patch_run(side_effect=[completed(0, "ffmpeg-full 8.0-2\n"), completed(0, "mesa-git 26.0-1\n")]):
            self.assertEqual(backend.environment_versions(["ffmpeg", "mesa"]), (("ffmpeg-full", "8.0-2"), ("mesa-git", "26.0-1")))

    def test_no_package_repair_is_printed_for_an_inapplicable_need(self):
        requirements = host_requirements.load(ROOT, identity={"ID": "arch"})
        self.assertEqual(host_repair.repair(requirements, ["namespace-policy"]), "")


class RustToolchainReadinessTests(unittest.TestCase):
    def test_rust_toolchain_problem_checks_pinned_targets_and_never_creates_a_store(self):
        import rust_toolchain

        checkout = Path(self.enterContext(tempfile.TemporaryDirectory()))
        home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        atomic_file.write_text(
            checkout / "rust-toolchain.toml",
            '[toolchain]\nchannel = "1.97.1"\nprofile = "minimal"\n'
            'components = ["clippy", "rustfmt", "llvm-tools"]\n'
            'targets = ["wasm32-unknown-unknown"]\n',
            encoding="utf-8",
        )
        selector = rust_toolchain.Selector("/usr/bin/rustup")

        with mock.patch.dict(os.environ, {"HOME": str(home)}, clear=True), \
                mock.patch.object(rust_toolchain, "select", return_value=selector), \
                patch_run(side_effect=AssertionError("must not invoke rustup without settings.toml")):
            problem = host_requirements.rust_toolchain_problem(checkout)
        self.assertIn("1.97.1", problem)
        self.assertFalse((home / ".rustup").exists())

        (home / ".rustup").mkdir()
        atomic_file.write_text(home / ".rustup/settings.toml", 'version = "12"\n', encoding="utf-8")

        # Release present, pinned target missing -> reports missing target and install-toolchain repair.
        with mock.patch.dict(os.environ, {"HOME": str(home)}, clear=True), \
                mock.patch.object(rust_toolchain, "select", return_value=selector), \
                patch_run(return_value=completed(0, "rustc 1.97.1\n")), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset({"x86_64-unknown-linux-gnu"})):
            problem = host_requirements.rust_toolchain_problem(checkout)
        self.assertEqual(problem, "Rust 1.97.1 is missing pinned target(s) wasm32-unknown-unknown")
        self.assertIn("./scripts/cargo.sh install-toolchain",
                      host_requirements.describe([], problem, "install"))

        # Release present, pinned target present -> ready.
        with mock.patch.dict(os.environ, {"HOME": str(home)}, clear=True), \
                mock.patch.object(rust_toolchain, "select", return_value=selector), \
                patch_run(return_value=completed(0, "rustc 1.97.1\n")), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  return_value=frozenset({"x86_64-unknown-linux-gnu", "wasm32-unknown-unknown"})):
            self.assertIsNone(host_requirements.rust_toolchain_problem(checkout))

        # Empty targets -> ready without querying targets.
        atomic_file.write_text(
            checkout / "rust-toolchain.toml",
            '[toolchain]\nchannel = "1.97.1"\nprofile = "minimal"\n'
            'components = ["clippy", "rustfmt", "llvm-tools"]\n',
            encoding="utf-8",
        )
        with mock.patch.dict(os.environ, {"HOME": str(home)}, clear=True), \
                mock.patch.object(rust_toolchain, "select", return_value=selector), \
                patch_run(return_value=completed(0, "rustc 1.97.1\n")), \
                mock.patch.object(rust_toolchain, "installed_targets",
                                  side_effect=AssertionError("empty targets should not query targets")):
            self.assertIsNone(host_requirements.rust_toolchain_problem(checkout))
