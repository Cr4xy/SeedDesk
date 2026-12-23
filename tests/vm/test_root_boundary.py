"""The privilege cut rejects source sharing while preserving process interfaces."""
from pathlib import Path
from dataclasses import replace
import json
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file
import checkpoint_unittest
import root_boundary
import root_package_client


class Tree:
    def __init__(self, files):
        self.sources = {"root/Cargo.toml": b"[workspace]\n", **{
            name: value.encode() for name, value in files.items()
        }}

    def files(self):
        return self.sources

    def read_many(self, paths):
        return {path: self.sources[path] for path in paths}


class BoundaryTests(unittest.TestCase):
    def rejected(self, files):
        problems = root_boundary.problems(Tree(files))
        self.assertTrue(problems, files)
        return "\n".join(message for _, message in problems)

    def test_local_dependencies_include_development_and_target_tables(self):
        for section in ("dependencies", "dev-dependencies", 'target.\'cfg(unix)\'.build-dependencies', "patch.crates-io"):
            for manifest, target in (("root/Cargo.toml", "../crates/shared"), ("Cargo.toml", "root/shared")):
                with self.subTest(section=section, manifest=manifest):
                    self.assertIn("crosses", self.rejected({manifest: f'[{section}]\nshared = {{ path = "{target}" }}\n'}))

    def test_independent_copies_can_import_helpers_on_their_own_side(self):
        self.assertEqual(root_boundary.problems(Tree({
            "scripts/atomic_file.py": "pass\n", "root/scripts/atomic_file.py": "pass\n",
            "scripts/client.py": "import atomic_file\n", "root/scripts/builder.py": "import atomic_file\n",
            "root/main.rs": '#[path="support/helper.rs"] mod helper;',
            "root/support/helper.rs": "", "src/main.rs": 'include!("helper.rs");', "src/helper.rs": "",
        })), [])

    def test_includes_and_module_attributes_cannot_escape_either_way(self):
        for name, code in (
            ("root/main.rs", '#[path="../src/helper.rs"] mod helper;'),
            ("root/main.rs", '#[cfg_attr(test, path="../src/helper.rs")] mod helper;'),
            ("src/main.rs", 'include!("../root/helper.rs");'),
            ("src/main.rs", 'include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/root/private"));'),
            ("root/main.rs", 'include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../src/data"));'),
        ):
            with self.subTest(name=name, code=code):
                self.assertIn("crosses", self.rejected({name: code}))

    def test_a_top_level_makefile_cannot_shadow_the_root_routing(self):
        routing = "ifeq ($(shell /usr/bin/id -u),0)\nrun:\n\t@$(MAKE) -C root $@\nelse\ninclude scripts/account.mk\nendif\n"
        self.assertEqual(root_boundary.problems(Tree({"Makefile": routing, "scripts/account.mk": "check:\n",
                                                      "docs/makefile": "notes\n", "apps/notes/GNUmakefile": ""})), [])
        for shadow in ("GNUmakefile", "makefile"):
            with self.subTest(shadow=shadow):
                problems = root_boundary.problems(Tree({"Makefile": routing, shadow: "run:\n\t@:\n"}))
                self.assertEqual([path for path, _ in problems], [shadow])
                self.assertIn("before Makefile", problems[0][1])

    def test_comments_and_example_strings_do_not_create_dependencies(self):
        self.assertEqual(root_boundary.problems(Tree({"root/main.rs":
            '// include!("../user.rs");\nconst EXAMPLE: &str = r#"#[path="../user.rs"]"#;'})), [])

    def test_unknown_generated_source_forms_refuse(self):
        for code in ('include!(unknown!());', 'include!(env!("UNDECLARED_SOURCE"));'):
            self.rejected({"root/main.rs": code})
        self.assertEqual(root_boundary.problems(Tree({"root/main.rs":
            'include!(concat!(env!("OUT_DIR"), "/locations.rs"));'})), [])

    def test_generated_inputs_cannot_take_the_other_sides_producer(self):
        files = {"scripts/generator.py": 'OUTPUT = "SEEDDESK_FIXTURE_INPUT"\n',
                 "root/main.rs": 'include_str!(env!("SEEDDESK_FIXTURE_INPUT"));'}
        self.assertIn("crosses", self.rejected(files))

    def test_literal_macro_forwarding_checks_the_consuming_manifest(self):
        macro = '''macro_rules! embed { ($file:literal) => {
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $file))
        }; }
        macro_rules! forwarded { ($file:literal) => { embed!($file) }; }'''
        for macro_name in ("embed", "forwarded"):
            self.assertIn("crosses", self.rejected({"crates/helper/src/lib.rs": macro,
                "apps/demo/Cargo.toml": "[package]\nname='demo'\nversion='0.1.0'\n",
                "apps/demo/main.rs": f'{macro_name}!("../../root/private");'}))
        self.assertIn("one literal", self.rejected({"src/main.rs":
            'macro_rules! embed { ($other:literal, $file:literal) => { include!($file) }; } embed!("safe", "../root/private");'}))

    def test_python_imports_and_installed_sources_stay_on_their_side(self):
        self.assertIn("Python import", self.rejected({"scripts/shared.py": "pass\n", "root/builder.py": "import shared\n"}))
        self.assertIn("Python import", self.rejected({"root/private.py": "pass\n", "scripts/tool.py": "import private\n"}))
        self.assertIn("crosses", self.rejected({"root/package/files.json": json.dumps({"files": [{"source": "scripts/helper.py"}]})}))
        self.assertIn("crosses", self.rejected({"host/files.json": json.dumps({"files": [{"source": "root/helper.py"}]})}))

    def test_shell_and_make_sources_cannot_cross(self):
        for path, source in (("root/setup.sh", '. "$ROOT/scripts/helper.sh"'),
                             ("apps/demo/Makefile", 'include $(SEEDDESK_ROOT)/root/private.mk'),
                             ("scripts/helper.sh", '. "$ROOT/root/private.sh"')):
            with self.subTest(path=path):
                self.assertIn("crosses", self.rejected({path: source}))
        self.assertEqual(root_boundary.problems(Tree({"root/Makefile": 'include scripts/private.mk'})), [])

    def test_python_source_reads_and_dynamic_load_paths_cannot_cross(self):
        for path, target in (("root/scripts/builder.py", "scripts/helper.py"), ("scripts/tool.py", "root/private.py")):
            for operation in ('source.read_text()', 'importlib.util.spec_from_file_location("helper", source)', 'sys.path.insert(0, str(source))'):
                with self.subTest(path=path, operation=operation):
                    self.assertIn("crosses", self.rejected({path:
                        f'from pathlib import Path\nsource = ROOT / "{target}"\n{operation}\n'}))

    def test_build_script_inputs_cannot_cross_in_either_direction(self):
        for path, target in (("root/build.rs", "../config/data"), ("build.rs", "root/config/data")):
            for statement in (f'println!("cargo:rerun-if-changed={target}");', f'fs::read_to_string("{target}");'):
                with self.subTest(path=path, statement=statement):
                    self.assertIn("crosses", self.rejected({path: 'fn main() { ' + statement + ' }'}))
        self.assertIn("literal", self.rejected({"root/build.rs": 'fn main() { fs::read(input); }'}))
        self.assertIn("privileged", self.rejected({"build.rs": 'const INPUT: &str = "root/config/data"; fn main() { fs::read(INPUT); }'}))


class IndependentRunnerTests(unittest.TestCase):
    def test_cases_execute_in_a_separate_interpreter_and_report_their_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            runner = Path(temporary) / "runner.py"
            atomic_file.write_text(runner, '''import json, sys
assert "parent_only_fixture" not in sys.modules
if "--list" in sys.argv:
    print(json.dumps(["component.Cases.test_pass", "component.Cases.test_fail"]))
else:
    assert sys.argv[1] == "--case"
    if sys.argv[2].endswith("test_fail"):
        print("independent component refused", file=sys.stderr)
        raise SystemExit(7)
''')
            sys.modules["parent_only_fixture"] = object()
            self.addCleanup(sys.modules.pop, "parent_only_fixture", None)
            passed, failed = checkpoint_unittest.discover_process(runner, ["test_*.py"])
            self.assertEqual(passed.id(), "component.Cases.test_pass")
            result = unittest.TestResult()
            passed.run(result)
            failed.run(result)
            self.assertEqual(result.testsRun, 2)
            self.assertEqual(len(result.failures), 1)
            self.assertIn("independent component refused", result.failures[0][1])

    def test_invalid_or_empty_component_inventories_refuse(self):
        with tempfile.TemporaryDirectory() as temporary:
            runner = Path(temporary) / "runner.py"
            for inventory in ([], ["repeat", "repeat"], [None], {"case": "wrong shape"}):
                atomic_file.write_text(runner, "print(" + repr(json.dumps(inventory)) + ")\n")
                with self.subTest(inventory=inventory), self.assertRaises(ValueError):
                    checkpoint_unittest.discover_process(runner, ["test_*.py"])


class PackageProcessTests(unittest.TestCase):
    def test_each_package_backend_returns_claims_through_the_process_interface(self):
        from host_dependency_packages import claims
        from host_requirements import validated_profiles
        from unittest import mock

        root_package_client.clear_cache()
        profiles = validated_profiles((ROOT / "config/host-requirements.json").read_bytes())
        backends = {requirements.backend: requirements for requirements, _ in profiles.values()}
        for backend, requirements in backends.items():
            with self.subTest(backend=backend):
                prepared = claims(requirements, "development")
                self.assertTrue(prepared)
                with mock.patch.object(root_package_client.subprocess, "run",
                                       side_effect=AssertionError("cached claim properties must not spawn subprocesses")):
                    for claim in prepared:
                        self.assertEqual(claim.backend, backend)
                        self.assertTrue(claim.version)
                        has_native_spawner = any(
                            path == "usr/lib/seeddesk/spawner/seeddesk-spawner" for path, _ in claim.files
                        )
                        has_native_census = any(
                            path == "usr/lib/seeddesk/privileged-census.so" for path, _ in claim.files
                        )
                        expects_control = not (
                            backend == "pacman"
                            and (
                                (has_native_spawner and claim.guest_spawner is None)
                                or (has_native_census and claim.guest_census is None)
                            )
                        )
                        expected = {"version"} | ({"control"} if expects_control else set()) | (
                            {"install_script"} if backend != "dpkg" else set()
                        )
                        self.assertEqual(set(claim._computed), expected)
                        if expects_control:
                            self.assertTrue(claim.control)
                            self.assertEqual(claim.pkginfo, claim.control)
                        if backend != "dpkg":
                            self.assertIsInstance(claim.install_script, str)
                    # Repeated checkout-level queries hit the client cache.
                    self.assertEqual(claims(requirements, "development"), prepared)

    def test_guest_claim_changes_recompute_the_version_across_the_process_contract(self):
        from unittest import mock

        root_package_client.clear_cache()
        claim = root_package_client.Claim("seeddesk-fixture", "install", ("libc6",),
            (("usr/share/seeddesk/fixture", "fixture bytes"),), native_root=Path("/fixture"))
        wire = json.loads(json.dumps(root_package_client.encode(claim)))
        received = root_package_client.decode(wire)
        self.assertEqual(received, claim)
        calls = 0
        real_run = root_package_client.subprocess.run

        def counted(*args, **kwargs):
            nonlocal calls
            calls += 1
            return real_run(*args, **kwargs)

        with mock.patch.object(root_package_client.subprocess, "run", side_effect=counted):
            self.assertIn("Depends: libc6", received.control)
            # First attribute miss fetches the claim snapshot once and caches all properties.
            self.assertEqual(calls, 1)
            self.assertTrue(received.version)
            self.assertEqual(received.pkginfo, received.control)
            self.assertEqual(calls, 1)
            changed = replace(received, dependencies=())
            self.assertNotEqual(changed.version, received.version)
            self.assertNotIn("libc6", changed.control)
            self.assertEqual(calls, 2)

    def test_package_snapshot_fetches_claims_and_metadata_in_one_subprocess(self):
        from unittest import mock
        import host_spawner
        import root_helper_build

        root_package_client.clear_cache()
        calls = 0
        real_run = root_package_client.subprocess.run

        def counted(*args, **kwargs):
            nonlocal calls
            calls += 1
            return real_run(*args, **kwargs)

        with mock.patch.object(root_package_client.subprocess, "run", side_effect=counted):
            snapshot = root_package_client.package_snapshot("ubuntu-24.04", "development")
            self.assertEqual(calls, 1)
            self.assertTrue(snapshot["claims"])
            self.assertTrue(snapshot["spawner_identity"])
            self.assertTrue(snapshot["helper_version"])
            # Subsequent individual calls reuse the cached snapshot with zero subprocesses.
            self.assertEqual(host_spawner.identity(ROOT), snapshot["spawner_identity"])
            self.assertEqual(root_helper_build.version(ROOT), snapshot["helper_version"])
            self.assertEqual(calls, 1)

    def test_native_builder_narration_cannot_contaminate_the_json_reply(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            tools = directory / "bin"
            tools.mkdir()
            builder = tools / "dpkg-deb"
            atomic_file.write_text(builder, r"""#!/usr/bin/python3
import os, sys
os.write(1, b'native builder output\n')
os.write(2, b'native builder diagnostic\n')
with open(sys.argv[-1], 'xb') as archive:
    archive.write(b'fixture archive')
""")
            builder.chmod(0o755)
            claim = root_package_client.Claim("seeddesk-fixture", "install", (),
                (("usr/share/seeddesk/fixture", "fixture bytes"),))
            request = {"version": 1, "module": "host_dependency_packages", "operation": "build",
                       "args": root_package_client.encode((claim, directory / "packages")), "kwargs": {}}
            answer = subprocess.run(["/usr/bin/python3", "-I", "-B", str(ROOT / "root/scripts/package_api.py")],
                input=json.dumps(request), capture_output=True, text=True, check=False,
                env={**os.environ, "PATH": str(tools) + os.pathsep + os.defpath})
            self.assertEqual(answer.returncode, 0, answer.stderr)
            reply = json.loads(answer.stdout)
            self.assertEqual(reply["version"], 1)
            archive = root_package_client.decode(reply["result"])
            self.assertEqual(archive.read_bytes(), b"fixture archive")
            self.assertIn("native builder output", answer.stderr)
            self.assertIn("native builder diagnostic", answer.stderr)

    def test_unknown_module_names_refuse_before_importing(self):
        request = {"version": 1, "module": "os", "operation": "system", "args": [], "kwargs": {}}
        answer = subprocess.run(["/usr/bin/python3", "-I", "-B", str(ROOT / "root/scripts/package_api.py")],
            input=json.dumps(request), capture_output=True, text=True, check=False)
        self.assertEqual(answer.returncode, 1)
        self.assertEqual(answer.stdout, "")
        self.assertIn("unsupported package interface operation", answer.stderr)


class BoundaryContractTests(unittest.TestCase):
    """Cross-boundary agreement checks via the process interface (zero imports or file reads into root/)."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.root_contract = root_package_client.call("contract", "snapshot")

    def test_rust_toolchain_pins_agree_across_the_boundary(self):
        import rust_toolchain

        user_pin = rust_toolchain.read_pin(ROOT)
        root_pin = self.root_contract["toolchain"]
        # root/rust-toolchain.toml intentionally has no `targets` support (privileged root code
        # builds only for the host target), so cross-boundary parity compares release/profile/components.
        self.assertEqual(
            {"channel": user_pin.release, "profile": user_pin.profile, "components": tuple(user_pin.components)},
            root_pin,
            "rust-toolchain.toml and root/rust-toolchain.toml must pin the exact same Rust release and components",
        )

    def test_every_user_space_host_need_is_covered_by_the_root_installer(self):
        def freeze(value):
            if isinstance(value, list):
                return tuple(freeze(item) for item in value)
            if isinstance(value, dict):
                return {key: freeze(item) for key, item in value.items()}
            return value

        user_doc = json.loads((ROOT / "config/host-requirements.json").read_text(encoding="utf-8"))
        root_doc = self.root_contract["host_requirements"]
        user_needs = {item["id"]: item for item in user_doc["needs"]}
        root_needs = {item["id"]: item for item in root_doc["needs"]}
        self.assertEqual(
            set(user_needs) - set(root_needs),
            set(),
            "every host need requested by user-space preflight must be declared in root/config/host-requirements.json",
        )
        for need_id, user_need in user_needs.items():
            self.assertEqual(user_need["tier"], root_needs[need_id]["tier"], f"tier mismatch for {need_id}")
        user_profiles = {profile["id"]: profile for profile in user_doc["profiles"]}
        root_profiles = {profile["id"]: profile for profile in root_doc["profiles"]}
        self.assertTrue(set(user_profiles) <= set(root_profiles), "missing profile in root/config/host-requirements.json")
        for profile_id, user_profile in user_profiles.items():
            root_packages = root_profiles[profile_id]["packages"]
            for need_id, user_mapping in user_profile["packages"].items():
                self.assertIn(need_id, root_packages, f"{profile_id} missing {need_id} in root")
                self.assertEqual(
                    root_packages[need_id],
                    freeze(user_mapping),
                    f"host-requirements mapping drifted for {profile_id}.{need_id}",
                )

    def test_shared_locations_constants_agree_across_the_boundary(self):
        user_only_keys = frozenset({"SDSCHEDULER_PATH"})
        user_locations = {}
        for line in (ROOT / "src/locations.conf").read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            key, value = stripped.split("=", 1)
            user_locations[key] = value
        root_locations = self.root_contract["locations"]
        missing_in_root = set(user_locations) - set(root_locations) - user_only_keys
        self.assertEqual(
            missing_in_root,
            set(),
            f"root-relevant location constants missing from root/config/locations.conf: {sorted(missing_in_root)}",
        )
        for key in sorted(set(user_locations) & set(root_locations)):
            self.assertEqual(
                root_locations[key],
                user_locations[key],
                f"location constant {key} drifted between src/locations.conf and root/config/locations.conf",
            )

    def test_shared_safety_and_determinism_clippy_bans_agree(self):
        import tomllib

        user_clippy = tomllib.loads((ROOT / "clippy.toml").read_text(encoding="utf-8"))
        user_bans = {entry["path"] for entry in user_clippy.get("disallowed-methods", [])}
        root_bans = set(self.root_contract["clippy_disallowed_methods"])
        shared_bans = {
            "std::thread::sleep",
            "std::thread::sleep_ms",
            "std::thread::sleep_until",
            "std::thread::park_timeout",
            "std::thread::park_timeout_ms",
            "std::sync::Condvar::wait_timeout",
            "std::sync::Condvar::wait_timeout_while",
            "std::sync::Condvar::wait_timeout_ms",
            "std::hint::spin_loop",
            "libc::sleep",
            "libc::usleep",
            "libc::nanosleep",
            "libc::clock_nanosleep",
            "rustix::thread::nanosleep",
            "rustix::thread::clock_nanosleep_relative",
            "rustix::thread::clock_nanosleep_absolute",
            "std::fs::write",
            "std::fs::File::create",
            "std::time::Instant::now",
            "std::time::Instant::elapsed",
            "std::time::SystemTime::now",
            "std::time::SystemTime::elapsed",
            "libc::clock_gettime",
            "libc::gettimeofday",
            "libc::time",
            "libc::localtime",
            "libc::localtime_r",
            "libc::mktime",
            "libc::flock",
            "rustix::fs::flock",
            "std::fs::File::lock",
            "std::fs::File::try_lock",
            "std::fs::File::lock_shared",
            "std::fs::File::try_lock_shared",
        }
        self.assertEqual(shared_bans - user_bans, set(), "missing shared ban(s) in clippy.toml")
        self.assertEqual(shared_bans - root_bans, set(), "missing shared ban(s) in root/clippy.toml")
