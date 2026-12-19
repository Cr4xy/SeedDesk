"""App participation stays with its temporary owner, using ordinary runners."""
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_test_capabilities as apps
import atomic_file
import test_capabilities as caps
from test_job_model import Job


class AppPolicyTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.app = self.root / "repository" / "demo"
        (self.root / "config").mkdir()
        (self.app / "src").mkdir(parents=True)
        self.shared = {"schema": 1, "capabilities": {"fixture-device": "A fixture test device"}, "skips": []}
        self.write(self.root / caps.POLICY_FILE, self.shared)
        atomic_file.write_text(self.app / "seeddesk-app.toml", 'id="demo"\n')
        atomic_file.write_text(self.app / "Cargo.toml", '[package]\nname="demo"\nversion="0.1.0"\n')
        atomic_file.write_text(self.app / "src/lib.rs", 'mod tests { #[test] fn draws() { assert!(ready()); } }\n')
        self.entry = {"runner": "rust", "package": "demo", "target": "lib:demo", "test": "tests::draws",
                      "capability": "fixture-device", "reason": "Must submit real work to the device"}

    def write(self, path, document):
        atomic_file.write_text(path, json.dumps(document))

    def declare(self, **extra):
        self.write(self.app / apps.CAPABILITIES, {"schema": 1, "skips": [self.entry], **extra})

    def test_app_declaration_uses_shared_vocabulary_and_exact_own_selectors(self):
        self.declare()
        apps.check_app(self.root, self.app)
        for field, value in (("package", "other"), ("test", "tests::absent"), ("capability", "unknown")):
            with self.subTest(field=field):
                self.write(self.app / apps.CAPABILITIES, {"schema": 1, "skips": [{**self.entry, field: value}]})
                with self.assertRaises(caps.CapabilityError):
                    apps.check_app(self.root, self.app)

    def test_app_probes_use_existing_kinds_and_cannot_redefine_vocabulary(self):
        self.declare(probes={"fixture-device": {"kind": "kvm"}})
        apps.check_app(self.root, self.app)
        self.declare(probes={"fixture-device": {"kind": "unknown"}})
        with self.assertRaises(caps.CapabilityError):
            apps.check_app(self.root, self.app)

    def test_app_only_probe_resolves_and_enters_the_key_with_an_empty_root_skip_list(self):
        self.declare(probes={"fixture-device": {"kind": "kvm"}})
        selected = apps.runtime_policy(self.root, self.app)
        absent = {"available": False, "reason": "fixture device absent"}
        with mock.patch.dict(os.environ), mock.patch("test_capability_probes.read_subprocess", return_value=absent) as probe:
            self.assertEqual(caps.host_capabilities(self.root, policy=selected)["fixture-device"], absent)
            probe.assert_called_once()
        contents = {caps.POLICY_FILE: json.dumps(self.shared).encode()}
        document = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        for profile in document["profiles"]:
            profile["capabilities"] = {}  # This fixture's only capability is declared by its app.
        contents["config/host-requirements.json"] = json.dumps(document).encode()
        for path, data in apps.directory_tree(self.app).contents.items():
            contents["app-repositories/temporary/demo/" + path] = data
        tree = apps.AppTree(contents)
        context = caps.tree_key_context(tree, document["profiles"][0]["releases"][0]["id"], probe=lambda definition: absent)
        self.assertEqual(context["declaration"], [self.entry])
        self.assertEqual(context["probes"]["fixture-device"], {"kind": "kvm"})
        self.assertEqual(context["host_absent"], {"fixture-device": absent["reason"]})
        self.declare(capabilities={"local": "invented vocabulary"})
        with self.assertRaises(caps.CapabilityError):
            apps.check_app(self.root, self.app)

    def test_standalone_python_handoff_resolves_only_its_app_probe(self):
        entry = {"runner": "python", "module": "test_local", "capability": "fixture-device",
                 "reason": "Must use the fixture device"}
        atomic_file.write_text(self.app / "test_local.py", "import unittest\nclass Case(unittest.TestCase):\n def test_local(self): assert True\n")
        self.write(self.app / apps.CAPABILITIES,
                   {"schema": 1, "skips": [entry], "probes": {"fixture-device": {"kind": "kvm"}}})
        job = Job("app-python", "tests",
                  f"python3 scripts/checkpoint_unittest.py --start-directory {self.app} --pattern test_local.py", "fixture")
        with mock.patch.dict(os.environ), mock.patch("test_capability_probes.read_subprocess",
                return_value={"broken": "fixture driver mismatch"}) as probe:
            context = caps.runtime_job_context(self.root, job)
            self.assertEqual(context["host_broken"], {"fixture-device": "fixture driver mismatch"})
            probe.assert_called_once()
            root_job = Job("root-python", "tests", "python3 scripts/checkpoint_unittest.py --start-directory . --pattern test_local.py", "fixture")
            self.assertIsNone(caps.runtime_job_context(self.root, root_job))
            probe.assert_called_once()

    def test_the_capability_context_keeps_the_composed_app_policy_and_reads_each_probe_once(self):
        # What SDScheduler's environment probe (scripts/sdscheduler_env_probe.py) hands it for a job's key: the
        # app's own declaration composed into the tree's policy, each probe read once however often it is asked.
        from test_job_model import git
        git(self.root, "init", "-q")
        self.declare(probes={"fixture-device": {"kind": "kvm"}})
        profiles = json.loads((ROOT / "config/host-requirements.json").read_bytes())
        for fixture_profile in profiles["profiles"]:
            fixture_profile["capabilities"] = {}  # Only the fixture app declares a capability here.
        contents = {caps.POLICY_FILE: json.dumps(self.shared).encode(),
                    "config/host-requirements.json": json.dumps(profiles).encode()}
        for path, data in apps.directory_tree(self.app).contents.items():
            contents["app-repositories/temporary/demo/" + path] = data
        tree = apps.AppTree(contents)
        job = Job("app-rust", "tests", "python3 scripts/test_job_rust.py --package demo --target lib:demo", "fixture")
        profile = profiles["profiles"][0]["releases"][0]["id"]
        reader = mock.Mock(return_value={"broken": "fixture driver mismatch"})
        probes = caps.CachedProbes(reader)
        contexts = [caps.context_for_job(caps.tree_key_context(tree, profile, "", probe=probes, jobs={job.id}), job)
                    for _ in range(2)]
        self.assertEqual(contexts[0], contexts[1])
        self.assertEqual(contexts[0]["host_broken"], {"fixture-device": "fixture driver mismatch"})
        reader.assert_called_once_with({"kind": "kvm"})

    def test_ordinary_rust_selection_and_report_use_app_declaration(self):
        self.declare()
        policy = apps.runtime_policy(self.root, self.app)
        environment = {"CARGO_PKG_NAME": "demo", "SEEDDESK_RUST_TEST_TARGET": "lib:demo"}
        with mock.patch("sys.stdout", io.StringIO()) as output:
            selected = caps.rust_selection(["tests::draws", "tests::other"], environment, policy=policy,
                                           capabilities={"fixture-device": {"available": False, "reason": "fixture absent"}})
        self.assertEqual(selected, ["tests::other"])
        self.assertIn("Capability skip:", output.getvalue())
        self.assertEqual(apps.runtime_policy(self.root).skips, ())

    def test_app_owns_its_opt_in_inventory_and_silent_helper_contracts(self):
        atomic_file.write_text(self.app / "src/lib.rs", '#[test] #[ignore = "opt-in performance workload"] fn measure() {}\n#[test] fn child() { if missing() { return; } }\n')
        with self.assertRaises(caps.CapabilityError):
            apps.check_app(self.root, self.app)
        self.write(self.app / apps.EXCLUSIONS, {"schema": 1, "rust_ignored": [
            {"path": "src/lib.rs", "function": "measure", "reason": "opt-in performance workload"}],
            "rust_helpers": [{"path": "src/lib.rs", "function": "child", "reason": "parent-launched helper invoked by its parent"}]})
        apps.check_app(self.root, self.app)
        atomic_file.write_text(self.app / "src/lib.rs", '#[test] fn case() { if missing() { return; } }\n')
        self.write(self.app / apps.EXCLUSIONS, {"schema": 1, "rust_ignored": []})
        with self.assertRaisesRegex(caps.CapabilityError, "silent"):
            apps.check_app(self.root, self.app)

    def test_composed_python_owners_are_independent_of_each_other_and_root_jobs(self):
        entry = {"runner": "python", "module": "test_device", "capability": "fixture-device", "reason": "Needs a device"}
        contents = {caps.POLICY_FILE: json.dumps(self.shared).encode()}
        for directory in ("app-repositories/one/a", "app-repositories/two/b"):
            contents.update({directory + "/seeddesk-app.toml": b'id="demo"',
                             directory + "/test_device.py": b"import unittest\nclass T(unittest.TestCase):\n def test_device(self): pass\n",
                             directory + "/test-capabilities.json": json.dumps({"schema": 1, "skips": [entry]}).encode()})
        policy = apps.tree_policy(apps.AppTree(contents))
        self.assertEqual({item["_app_directory"] for item in policy.skips}, {"app-repositories/one/a", "app-repositories/two/b"})
        jobs = [Job("py-a", "tests", "python3 scripts/checkpoint_unittest.py --start-directory app-repositories/one/a --pattern test_device.py", "fixture"),
                Job("py-b", "tests", "python3 scripts/checkpoint_unittest.py --start-directory app-repositories/two/b --pattern test_device.py", "fixture"),
                Job("py-root", "tests", "python3 scripts/checkpoint_unittest.py --start-directory tests/vm --pattern test_device.py", "fixture")]
        tree = apps.AppTree(contents)
        definitions = mock.Mock(jobs=jobs)
        with mock.patch("test_job_model.read_snapshot", return_value=mock.Mock(definitions=definitions)):
            tree.contents["TestJobDefinitions.json"] = b"{}"
            matches = caps.job_declarations(tree, policy.skips)
        self.assertEqual(len(matches["py-a"]), 1)
        self.assertEqual(len(matches["py-b"]), 1)
        self.assertNotIn("py-root", matches)

    def test_declaration_mapping_requires_the_apps_own_check(self):
        from test_job_coverage import _app_participation_mapping_problems
        directory = "app-repositories/temporary/demo"
        path = directory + "/test-capabilities.json"
        snapshot = mock.Mock(tree=apps.AppTree({path: b"{}"}), entries={path: mock.Mock(names=("tests-app-demo",))})
        self.assertTrue(_app_participation_mapping_problems(snapshot, {"demo": directory}, {directory: "check-app-demo"}))
        snapshot.entries[path].names = ("check-app-demo", "tests-app-demo")
        self.assertEqual(_app_participation_mapping_problems(snapshot, {"demo": directory}, {directory: "check-app-demo"}), [])
