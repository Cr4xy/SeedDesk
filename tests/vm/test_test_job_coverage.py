"""
TestJobDefinitions.json is the sole statement of what gates run; rules in
scripts/test_job_coverage.py run first in every gate (make tree-check) so VM cases, tests, Cargo
packages, apps, shared crates, or notice inputs cannot silently go unchecked.
Proves each rule on a fixture and the real tree without reading outside the tree; on the host,
python3 scripts/check_history.py --job-coverage compares the inventory with actual gate runs.
"""

from __future__ import annotations

import ast
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
for path in (ROOT / "scripts", ROOT / "tests" / "vm"):
    if os.fspath(path) not in sys.path:
        sys.path.insert(0, os.fspath(path))
import test_job_coverage  # noqa: E402
from test_job_coverage import DeclaredCase  # noqa: E402
import test_job_model  # noqa: E402
from vm_acceptance.registry import VM_SCENARIO_GRAPHS  # noqa: E402
import atomic_file
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    init_git_repo,
    job_def,
    replace_job,
    temp_dir,
    write_file,
    write_files,
    write_job_definitions,
)


def load_definitions() -> test_job_model.Definitions:
    definitions, problems = test_job_model.parse_tree_definitions(ROOT)
    if definitions is None or problems:
        raise AssertionError("TestJobDefinitions.json is not well formed: " + "; ".join(problems[:20]))
    return definitions


DEFINITIONS = load_definitions()
DECLARED = test_job_coverage.declared(DEFINITIONS)
JOBS = DEFINITIONS.by_id


def script_imports(node: ast.Import | ast.ImportFrom) -> set[str]:
    if isinstance(node, ast.ImportFrom):
        return {node.module.split(".")[0]} if node.module and not node.level else set()
    return {alias.name.split(".")[0] for alias in node.names}


RUNTIME_COMPONENT_RELEASE_BUILDS = ("build-runtime-root", "build-runtime-desktop", "build-runtime-renderer",
                                    "build-runtime-mutator", "build-runtime-merge-manager")


class RealInventoryTests(unittest.TestCase):

    def test_registry_and_shared_png_decoder_need_no_guest_native_bindings(self):
        blocked = '''
import importlib.abc, sys
class NoGuestBindings(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path=None, target=None):
        if fullname.split('.')[0] in {'dbus', 'gi'}:
            raise ModuleNotFoundError('Guest binding unavailable: '+fullname)
sys.meta_path.insert(0, NoGuestBindings())
'''
        decoder = '''
from portal_client import decode_png_rgb
import struct, zlib
def chunk(kind, payload):
    return struct.pack('>I',len(payload))+kind+payload+struct.pack('>I',zlib.crc32(kind+payload))
pixels = bytes((17,34,51))
png = bytes((137,80,78,71,13,10,26,10))+chunk(b'IHDR',struct.pack('>IIBBBBB',1,1,8,2,0,0,0))+chunk(b'IDAT',zlib.compress(b'\\0'+pixels))+chunk(b'IEND',b'')
assert decode_png_rgb(png) == (1,1,pixels)
'''
        result = subprocess.run(['/usr/bin/python3','-I','-B','-c',
            blocked + test_job_coverage.REGISTRY_PROBE + decoder], cwd=ROOT,
            capture_output=True, text=True, timeout=test_job_coverage.PROBE_TIMEOUT_SECONDS)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(json.loads(result.stdout)), set(VM_SCENARIO_GRAPHS))

    def test_the_real_inventory_passes_every_rule(self) -> None:
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(ROOT))
        self.assertEqual(test_job_coverage.inventory_problems(ROOT, snapshot), [])

    def test_each_runtime_component_compiles_the_packages_its_manifests_declare(self) -> None:
        tree = test_job_model.WorkingTree(ROOT)
        packages, problems = test_job_coverage.rust_packages(tree)
        self.assertEqual(problems, [])
        manifests = {package.name: package.manifest for package in packages}
        compiled = {
            component: {test_job_model.directory_of(manifest)
                        for manifest in test_job_coverage.release_manifests(tree, manifests[package])}
            for component, package in test_job_coverage.RUNTIME_COMPONENT_PACKAGES.items()
        }
        # Every component links the shared core, and through it the crates
        # the stable root binaries' mappings once left out.
        for component, directories in compiled.items():
            with self.subTest(component=component):
                self.assertLessEqual({"crates/seeddesk-core", "crates/seeddesk-atomic-file"}, directories)
                # A dev-dependency reaches only tests.
                self.assertNotIn("crates/seeddesk-test-seal", directories)
        # Only standing root binaries compile the root package; desktop, renderer, mutator, and
        # merge-manager depend on core instead so broker-only changes rebuild none of them.
        self.assertIn("", compiled["root"])
        for component in ("desktop", "renderer", "mutator", "merge-manager"):
            self.assertNotIn("", compiled[component])
        theirs = {"crates/seeddesk-workflow", "crates/seeddesk-asset-repositories"}
        for component in ("mutator", "merge-manager"):
            self.assertLessEqual(theirs, compiled[component])
        for component in ("root", "desktop", "renderer"):
            self.assertFalse(theirs & compiled[component])
        # Only mutator and root (for VM probes built by its default native feature) compile
        # SeedDesk's Wayland extension clients (seeddesk-protocol-clients); desktop, renderer, and
        # merge-manager do not.
        clients = "crates/seeddesk-protocol-clients"
        for component in ("root", "mutator"):
            self.assertIn(clients, compiled[component])
        for component in ("desktop", "renderer", "merge-manager"):
            self.assertNotIn(clients, compiled[component])
        # Only root (via its default native feature), renderer, and mutator compile seeddesk-gpu;
        # desktop and merge-manager depend on core instead and omit it.
        self.assertIn("crates/seeddesk-gpu", compiled["root"])
        self.assertIn("crates/seeddesk-gpu", compiled["renderer"])
        self.assertIn("crates/seeddesk-gpu", compiled["mutator"])
        self.assertNotIn("crates/seeddesk-gpu", compiled["desktop"])
        self.assertNotIn("crates/seeddesk-gpu", compiled["merge-manager"])
        # The render engine's GPU render and daemon crates are built by the
        # dedicated renderer runtime component alone, so changes to them
        # rebuild neither the broker nor the desktop shell. The hardware-free
        # retained scene crate is shared by the renderer, the desktop shell
        # generation and the Mutator backend (which validates previewed theme
        # bundle paths), keeping the standing broker and merge manager independent.
        render_gpu = {"crates/seeddesk-render", "crates/seeddesk-renderer"}
        self.assertLessEqual(render_gpu, compiled["renderer"])
        for component, directories in compiled.items():
            if component == "renderer":
                continue
            with self.subTest(component=component):
                self.assertFalse(render_gpu & directories)
        scene = "crates/seeddesk-scene"
        for component in ("desktop", "renderer", "mutator"):
            self.assertIn(scene, compiled[component])
        for component in ("root", "merge-manager"):
            self.assertNotIn(scene, compiled[component])

    def test_the_runtime_component_packages_are_the_ones_the_release_builds_select(self) -> None:
        self.assertEqual(tuple(test_job_coverage.RUNTIME_COMPONENT_PACKAGES), test_job_coverage.RUNTIME_COMPONENTS)
        script = ROOT / "scripts/release-builds.py"
        specification = importlib.util.spec_from_file_location("seeddesk_release_builds_coverage_test", script)
        assert specification is not None and specification.loader is not None
        release_builds = importlib.util.module_from_spec(specification)
        # Its dataclasses look their module up while they are defined.
        sys.modules[specification.name] = release_builds
        try:
            specification.loader.exec_module(release_builds)
        finally:
            sys.modules.pop(specification.name, None)
        selected = {component: package for component, (package, _label) in release_builds.COMPONENT_PACKAGES.items()}
        for component in ("desktop", "mutator"):
            lane = (ROOT / f"scripts/{component}-lane.sh").read_text(encoding="utf-8")
            selected[component] = re.search(r"^PACKAGE=(\S+)$", lane, re.MULTILINE).group(1)
        self.assertEqual(selected, test_job_coverage.RUNTIME_COMPONENT_PACKAGES)

    def test_a_build_keys_what_it_compiles_and_the_scripts_that_compile_it(self) -> None:
        # A build's pass proves its key, and a proven build runs again only for
        # a reader: an input its key leaves out is checked by nothing until a
        # reader in somebody else's gate pulls the build in.
        snapshot = test_job_model.read_snapshot(test_job_model.WorkingTree(ROOT))
        files = test_job_model.files_by_job(snapshot)
        groups = snapshot.definitions.groups
        for release, fault in (("build-rust-mutator", "build-rust-mutator-fault"),
                               ("build-rust-merge-manager", "build-rust-merge-manager-fault")):
            self.assertEqual(sorted(set(files[release]) - set(files[fault])), [], fault)
        for build in ("build-rust-mutator-fault", "build-rust-merge-manager-fault", "build-theme-check"):
            self.assertIn(build, groups["rust-root"])
        calculator = [path for path in test_job_model.mapped_files(snapshot.tree.files())
                      if path.startswith("apps/calculator/")]
        self.assertIn("apps/calculator/Cargo.lock", calculator)
        shared = {path for path, ways in files["build-app-calculator"].items()
                  if any(way is not None and way.startswith("app-payloads-using-") for way in ways)}
        self.assertTrue(shared)
        self.assertEqual(sorted({*calculator, *shared, "scripts/cargo.sh"} - set(files["build-calculator-footage"])),
                         [])
        payload = files["build-app-seedterm"]
        seedterm = {path for path in payload if path.startswith("apps/seedterm/")}
        shared = {path for path, ways in payload.items()
                  if any(way is not None and way.startswith("app-payloads-using-") for way in ways)}
        self.assertIn("apps/seedterm/Cargo.lock", seedterm)
        self.assertIn("crates/apps/seeddesk-app-window/src/shell.rs", shared)
        self.assertEqual(sorted({*seedterm, *shared, "scripts/cargo.sh"} - set(files["build-seedterm-footage"])),
                         [])
        # The fault compositions run runtime_components.py, which imports these.
        for build in ("build-runtime-fault", "build-runtime-fault-mutator"):
            for module in ("build_identity", "build_inputs", "component_store", "production_build_inputs"):
                self.assertIn(f"scripts/{module}.py", files[build], build)
        self.assertIn("crates/apps/seeddesk-app-commons/Cargo.lock", files["build-rust-shared-seeddesk-app-commons"])
        # A checked test build runs test_job_rust.py build: every script its
        # build path imports, and the store a restore reads.
        tree = ast.parse((ROOT / "scripts/test_job_rust.py").read_text(encoding="utf-8"))
        run_only = {"registered_tests", "run", "run_executable"}
        imported = {"checked_test_store"}
        for node in tree.body:
            inner = ([node] if isinstance(node, (ast.Import, ast.ImportFrom)) else
                     list(ast.walk(node)) if isinstance(node, ast.FunctionDef) and node.name not in run_only else [])
            for statement in inner:
                if isinstance(statement, (ast.Import, ast.ImportFrom)):
                    imported.update(script_imports(statement))
        helpers = sorted(f"scripts/{name}.py" for name in imported if (ROOT / "scripts" / f"{name}.py").is_file())
        self.assertIn("scripts/test_job_model.py", helpers)
        builds = [job for job in groups["rust-tests"] if snapshot.definitions.by_id[job].kind == "build"]
        missing = {build: [path for path in helpers if path not in files[build]] for build in builds}
        self.assertEqual({build: paths for build, paths in missing.items() if paths}, {})

    def test_the_real_python_layout_is_covered_with_both_mandatory_roots(self) -> None:
        # Discovery uses paths and package markers, not module contents. Keep
        # that fixture from the real layout, including scripts' gate code.
        files = {path: None for path in test_job_model.WorkingTree(ROOT).files() if path.endswith(".py")}
        self.assertIn("tools/fresh-install/test_footprint.py", files)
        self.assertEqual(test_job_coverage._python_problems(files, DECLARED), [])

    def test_the_harness_plans_each_vm_job_as_the_rules_read_it(self) -> None:
        registry = test_job_coverage.read_registry(ROOT)
        self.assertEqual(
            {mode: tuple((case.case_id, case.kind, case.depends_on) for case in cases)
             for mode, cases in registry.items()},
            {mode: tuple((case.case_id, case.kind.value, tuple(case.depends_on)) for case in graph.cases)
             for mode, graph in VM_SCENARIO_GRAPHS.items()},
        )
        for vm in DECLARED.vm_runs:
            with self.subTest(job=vm.job):
                # What `scripts/run-vm-layer.sh` asks the harness for: one plan
                # over every selected case, as the guest will run it.
                plan = VM_SCENARIO_GRAPHS[vm.mode].plan(vm.cases)
                self.assertEqual(plan.case_ids, test_job_coverage.vm_closure(registry, vm.mode, vm.cases))

    def test_the_real_inventory_stays_covered_with_a_configured_repository(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            checkout = Path(directory)
            init_git_repo(checkout, branch=None, user_name=None, user_email=None)
            # An independent app with the same standard job declaration the
            # real layout uses. No configured repository's contents are read.
            ignored = ('fn main() {}\nmod performance {\n#[test]\n'
                       '#[ignore = "opt-in performance workload"]\nfn workload() {}\n}\n')
            workload = {"id": "fixture-workload", "package": "app:fixture-example",
                        "test": "performance::workload", "component": "fixture", "units": "operations",
                        "description": "The fixture workload.", "sources": ["src/main.rs"], "tags": []}
            write_files(checkout, {
                "fixture-example/seeddesk-app.toml": 'id = "fixture-example"\n',
                "fixture-example/Cargo.toml": '[package]\nname = "fixture-example"\nversion = "0.1.0"\n'
                                              'edition = "2021"\n',
                "fixture-example/src/lib.rs": '#[test]\nfn works() {}\n',
                "fixture-example/src/main.rs": ignored,
                "fixture-example/performance.json": {"cases": [workload]},
                "fixture-example/TestJobDefinitions.json": {"standard_jobs": {
                    "uses": [], "formatted": [{"suffix": "", "package": "fixture-example"}],
                    "unit": ["-p fixture-example --all-targets"],
                    "tests": [{"suffix": "", "package": "fixture-example", "target": "lib:fixture_example"}],
                }},
            })
            composed = test_job_model.with_repositories(
                ROOT, test_job_model.WorkingTree(ROOT), side="working",
                repositories=(test_job_model.HostRepository("fixture-apps", checkout),))
            snapshot = test_job_model.read_snapshot(composed)
            self.assertEqual(list(snapshot.problems), [])
            self.assertEqual(test_job_coverage.inventory_problems(ROOT, snapshot), [])
            # Repository exemptions use the app's own exact selectors, never
            # a bare ignore attribute or SeedDesk's central exclusions.
            source = checkout / "fixture-example/src/main.rs"
            inventory = checkout / "fixture-example/performance.json"
            for label, content, cases in (
                    ("no declaration", ignored, []),
                    ("wrong module", ignored, [dict(workload, test="other::workload")]),
                    ("wrong package", ignored, [dict(workload, package="app:other")]),
                    ("another ignored test", ignored + '#[test]\n#[ignore]\nfn other() {}\n', [workload]),
                    ("mandatory test", ignored + '#[test]\nfn mandatory() {}\n', [workload])):
                with self.subTest(label=label):
                    atomic_file.write_text(source, content, encoding="utf-8")
                    atomic_file.write_text(inventory, json.dumps({"cases": cases}), encoding="utf-8")
                    fresh = test_job_model.with_repositories(
                        ROOT, test_job_model.WorkingTree(ROOT), side="working",
                        repositories=(test_job_model.HostRepository("fixture-apps", checkout),))
                    problems = test_job_coverage.inventory_problems(ROOT, test_job_model.read_snapshot(fresh))
                    target = "bin:fixture-example"
                    self.assertEqual([(problem.path, str(problem)) for problem in problems], [(
                        "app-repositories/fixture-apps/fixture-example/src/main.rs",
                        missing_rust_target("", "fixture-example", target)[1]
                        + "; for ignored workloads, declare every exact test selector in "
                        "app-repositories/fixture-apps/fixture-example/performance.json")])


RUST = "python3 -B scripts/test_job_rust.py"


def job(identifier: str, kind: str, command: str, **fields) -> dict:
    return job_def(identifier, command, kind=kind, **fields)


FIXTURE_JOBS = [
    job("fmt-core", "format", './scripts/cargo.sh --target-dir "$PWD/target" fmt -p core -- --check'),
    job("fmt-tool", "format", './scripts/cargo.sh --target-dir "$PWD/target" fmt -p tool -- --check'),
    job("fmt-demo", "format", './scripts/cargo.sh --manifest-path "$PWD/apps/demo/Cargo.toml" fmt -p demo -- --check'),
    job("fmt-shared", "format", './scripts/cargo.sh --manifest-path "$PWD/crates/apps/shared/Cargo.toml" fmt -- --check'),
    *(job(f"build-runtime-{component}", "build",
          f"python3 -B scripts/runtime_components.py reuse build-runtime-{component} || ./scripts/release-builds.py "
          f'--component {component} --production-target-dir "$PWD/target"', skip_hashing=True)
      for component in ("root", "desktop", "renderer", "mutator", "merge-manager")),
    *(job(fault, "build", f"{RUST} build --record {fault} --target-name {fault} --fault-executables "
                          f"--build-invocation='-p core' && python3 -B scripts/runtime_components.py fault {fault}",
          skip_hashing=True)
      for fault in ("build-rust-root-all-features", "build-rust-desktop-all-features", "build-rust-mutator-fault",
                    "build-rust-merge-manager-fault")),
    job("build-xserver", "build", "python3 -B scripts/runtime_components.py reuse build-xserver || python3 -B "
                                  'scripts/xwayland_server.py build --cache-directory "$PWD/target/x" '
                                  '--output "$PWD/target/release/Xwayland"', skip_hashing=True),
    job("build-app-demo", "build", 'python3 -B scripts/runtime_components.py reuse build-app-demo || '
                                   './scripts/cargo.sh --app-directory "$PWD/apps/demo" build && '
                                   "python3 -B scripts/test_job_apps.py probe demo", skip_hashing=True),
    job("build-runtime", "build", "python3 -B scripts/runtime_components.py compose", skip_hashing=True,
        depends_on=["build-runtime-root", "build-runtime-desktop", "build-runtime-renderer",
                    "build-runtime-mutator", "build-runtime-merge-manager", "build-xserver", "build-app-demo"]),
    job("build-runtime-fault", "build", "python3 -B scripts/runtime_components.py compose-fault", skip_hashing=True,
        depends_on=["build-runtime", "build-rust-root-all-features", "build-rust-desktop-all-features",
                    "build-rust-mutator-fault", "build-rust-merge-manager-fault"]),
    job("vm-one", "vm", "./scripts/run-vm-layer.sh --mode desktop --case one", depends_on=["build-runtime-fault"]),
    job("build-core", "build", f"{RUST} build --record core --invocation='-p core --all-targets'", skip_hashing=True),
    job("build-app-tests-demo", "build", f"{RUST} build --record app-demo --app demo --invocation='-p demo'",
        skip_hashing=True),
    # The shared crate's tests, once in every distinct graph the apps build it in.
    job("build-shared-tests", "build", f"{RUST} build --record shared-shared --shared shared", skip_hashing=True),
    job("osv-demo", "check", '/usr/bin/env -i PATH=/usr/bin /usr/bin/python3 -I scripts/dependency_security.py '
                             '--manifest "$PWD/apps/demo/Cargo.toml"', skip_hashing=True),
    job("tests-core", "tests", f"{RUST} run --record core --package core --target lib:core",
        depends_on=["build-core"]),
    job("tests-demo", "tests", f"{RUST} run --record app-demo --package demo --target lib:demo",
        depends_on=["build-app-tests-demo"]),
    job("tests-shared", "tests", f"{RUST} run --record shared-shared --package shared --target lib:shared",
        depends_on=["build-shared-tests"]),
    job("py-a", "tests", "SEEDDESK_GATE_SLOT_HELD=1 python3 -B scripts/checkpoint_unittest.py "
                         "--start-directory tests/vm --pattern test_a.py"),
    job("py-fresh-install-footprint", "tests", "python3 -B scripts/checkpoint_unittest.py "
                                             "--start-directory tools/fresh-install --pattern test_footprint.py"),
    job("clippy-core", "check", './scripts/cargo.sh --target-dir "$PWD/target" clippy --release -p core --all-targets --locked -- -D warnings'),
    job("clippy-tool", "check", './scripts/cargo.sh --target-dir "$PWD/target" clippy --release -p tool --all-targets --locked -- -D warnings'),
    job("clippy-shared", "check", './scripts/cargo.sh --manifest-path "$PWD/crates/apps/shared/Cargo.toml" --target-dir "$PWD/target" clippy --release --locked --all-targets --all-features -p shared -- -D warnings'),
    job("clippy-demo", "check", './scripts/cargo.sh --app-directory "$PWD/apps/demo" clippy'),
    job("check-demo", "check", 'python3 -B scripts/app_checks.py "apps/demo"'),
    job("doctests-shared", "check", './scripts/cargo.sh --manifest-path "$PWD/apps/demo/Cargo.toml" '
                                    "test --release --locked --doc -p shared"),
]

FIXTURE_FILES = {
    "Cargo.toml": '[package]\nname = "core"\nversion = "0.1.0"\n\n[workspace]\nmembers = ["crates/tool"]\n',
    "src/lib.rs": "#[test]\nfn works() {}\n",
    # A workspace member with no test needs no job to run its tests.
    "crates/tool/Cargo.toml": '[package]\nname = "tool"\nversion = "0.1.0"\n',
    "crates/tool/src/main.rs": "fn main() {}\n",
    "tests/vm/test_a.py": "import unittest\n",
    "tools/fresh-install/test_footprint.py": "import unittest\n",
    "tests/vm/vm_acceptance/registry.py": "",
    "apps/demo/seeddesk-app.toml": 'id = "demo"\n',
    "apps/demo/Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\n\n[dependencies]\n'
                            'shared = { version = "*", registry = "seeddesk-app-api" }\n',
    "apps/demo/src/lib.rs": "#[test]\nfn demo() {}\n",
    "crates/apps/shared/Cargo.toml": '[package]\nname = "shared"\nversion = "0.1.0"\n\n[workspace]\n',
    "crates/apps/shared/src/lib.rs": "#[test]\nfn shared() {}\n",
}

FIXTURE_REGISTRY = {
    "desktop": (DeclaredCase("one", "acceptance"), DeclaredCase("heavy", "stress", ("one",))),
}
DEFINITIONS_PATH = test_job_model.DEFINITIONS_FILE
REGISTRY_PATH = test_job_coverage.REGISTRY_FILE


def missing_rust_target(path: str, package: str, target: str) -> tuple[str, str]:
    return (path, f"Rust test target {target} of package {package!r} has tests, but no tests job runs it; "
                  f"add a job selecting scripts/test_job_rust.py run --package {package} --target {target}")


def family_groups(jobs: list[dict]) -> dict[str, list[str]]:
    return {
        # A check of another job's inputs is reached wherever that job is.
        "all": [entry["id"] for entry in jobs if "checks_inputs_of" not in entry],
        "vm": [entry["id"] for entry in jobs if entry["kind"] == "vm"],
        "python-tests": [entry["id"] for entry in jobs if "checkpoint_unittest.py" in entry["command"]
                         and "checks_inputs_of" not in entry],
        "rust-tests": [entry["id"] for entry in jobs if "test_job_rust.py" in entry["command"]],
        "app-payloads-using-shared": [entry["id"] for entry in jobs if entry["id"] == "build-app-demo"],
        "app-test-builds-using-shared": [entry["id"] for entry in jobs if entry["id"] == "build-app-tests-demo"],
        "app-tests-of-shared": [entry["id"] for entry in jobs if "--record shared-shared" in entry["command"]],
    }


class InventoryRuleTests(unittest.TestCase):

    def problems(self, *, jobs=None, without=(), add=(), files=None, groups=None, registry=None,
                 app_api=("shared", "tool"), app_facing=("tests-shared",), root_fields=None, repositories=None):
        chosen = [dict(entry, depends_on=[dependency for dependency in entry["depends_on"]
                                          if dependency not in without])
                  if "depends_on" in entry else entry
                  for entry in (FIXTURE_JOBS if jobs is None else jobs) if entry["id"] not in without]
        chosen = [*chosen, *add]
        tree = {**FIXTURE_FILES, **(files or {})}
        # A fixture whose jobs leave an app-facing job out cannot list it.
        app_facing = None if app_facing is None else [
            identifier for identifier in app_facing if any(entry["id"] == identifier for entry in chosen)]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "seeddesk"
            init_git_repo(root, branch=None, user_name=None, user_email=None)
            tree[DEFINITIONS_PATH] = json.dumps({
                "hub_files": [],
                **({} if app_api is None else {"app_api_crates": list(app_api)}),
                **({} if app_facing is None else {"app_facing_jobs": list(app_facing)}),
                "groups": {name: members for name, members in
                           (family_groups(chosen) if groups is None else groups).items() if members},
                "jobs": chosen,
                **(root_fields or {}),
            })
            write_files(root, tree)
            named = []
            for name, repository_files in (repositories or {}).items():
                checkout = Path(directory) / name
                init_git_repo(checkout, branch=None, user_name=None, user_email=None)
                write_files(checkout, repository_files)
                named.append(test_job_model.HostRepository(name, checkout))
            composed = test_job_model.with_repositories(
                root, test_job_model.WorkingTree(root), side="working", repositories=tuple(named))
            snapshot = test_job_model.read_snapshot(composed)
            self.assertEqual(list(snapshot.problems), [])
            found = test_job_coverage.inventory_problems(
                root, snapshot, registry=FIXTURE_REGISTRY if registry is None else registry)
        return [(problem.path, str(problem)) for problem in found]

    def test_the_complete_fixture_has_no_problem(self) -> None:
        self.assertEqual(self.problems(), [])

    def test_every_acceptance_case_is_in_exactly_one_vm_job_and_no_stress_case_in_any(self) -> None:
        self.assertEqual(self.problems(without=("vm-one",)), [
            (REGISTRY_PATH, "acceptance VM case desktop/one is selected by no VM job")])
        self.assertEqual(self.problems(add=[job("vm-again", "vm", "./scripts/run-vm-layer.sh --mode desktop "
                                                "--case one", depends_on=["build-runtime-fault"])]), [
            (DEFINITIONS_PATH, "acceptance VM case desktop/one is selected by 2 VM jobs (vm-one, vm-again); "
                               "each case belongs to exactly one")])
        self.assertEqual(self.problems(add=[job("vm-heavy", "vm", "./scripts/run-vm-layer.sh --mode desktop "
                                                "--case heavy", depends_on=["build-runtime-fault"])]), [
            (DEFINITIONS_PATH, "job 'vm-heavy' runs VM case desktop/heavy, which the registry marks as a stress "
                               "case; those stay opt-in, so no job may run one")])
        self.assertEqual(self.problems(add=[job("vm-other", "vm", "./scripts/run-vm-layer.sh --mode other "
                                                "--case one", depends_on=["build-runtime-fault"]),
                                            job("vm-typo", "vm", "./scripts/run-vm-layer.sh --mode desktop "
                                                "--case onw", depends_on=["build-runtime-fault"])]), [
            (DEFINITIONS_PATH, "job 'vm-other' boots a 'other' guest, a VM mode the registry does not declare"),
            (DEFINITIONS_PATH, "job 'vm-typo' selects VM case desktop/onw, which the registry does not declare")])

    def test_every_guest_is_one_vm_job_on_a_built_runtime(self) -> None:
        unbuilt = replace_job(FIXTURE_JOBS, "vm-one", depends_on=[])
        self.assertEqual(self.problems(jobs=unbuilt), [
            (DEFINITIONS_PATH, "job 'vm-one' boots a VM guest but depends on no job that composes the VM "
                               "runtime (scripts/runtime_components.py compose-fault)")])
        # The release runtime a gate hands over carries no fault executable,
        # so it is no runtime a guest can boot.
        released = replace_job(FIXTURE_JOBS, "vm-one", depends_on=["build-runtime"])
        self.assertEqual(self.problems(jobs=released), [
            (DEFINITIONS_PATH, "job 'vm-one' boots a VM guest but depends on no job that composes the VM "
                               "runtime (scripts/runtime_components.py compose-fault)")])
        self.assertIn(
            (DEFINITIONS_PATH, "job 'vm-check' boots a VM guest but is a check job; only a vm job fails when it "
                               "runs no case"),
            self.problems(add=[job("vm-check", "check", "./scripts/run-vm-layer.sh --mode desktop --case heavy",
                                   depends_on=["build-runtime-fault"])]))
        self.assertIn(
            (DEFINITIONS_PATH, "vm job 'vm-two' must boot exactly one guest: one scripts/run-vm-layer.sh with one "
                               "--mode and at least one --case"),
            self.problems(add=[job("vm-two", "vm", "./scripts/run-vm-layer.sh --mode desktop --mode full "
                                   "--case one", depends_on=["build-runtime-fault"])]))

    def test_every_python_test_module_is_in_a_job(self) -> None:
        self.assertEqual(self.problems(files={"tests/vm/test_b.py": ""}), [
            ("tests/vm/test_b.py", "Python test module tests/vm/test_b.py is in no job")])
        # Discovery enters packages only; the same rule holds there.
        self.assertEqual(self.problems(files={"tests/vm/pkg/test_c.py": ""}), [])
        self.assertEqual(self.problems(files={"tests/vm/pkg/__init__.py": "", "tests/vm/pkg/test_c.py": ""}), [
            ("tests/vm/pkg/test_c.py", "Python test module tests/vm/pkg/test_c.py is in no job")])
        typo = replace_job(FIXTURE_JOBS, "py-a", command=lambda e: e["command"].replace("test_a.py", "test_aa.py"))
        self.assertEqual(self.problems(jobs=typo), [
            (DEFINITIONS_PATH, "job 'py-a' runs the Python test modules 'test_aa.py' below tests/vm, and no "
                               "module matches"),
            ("tests/vm/test_a.py", "Python test module tests/vm/test_a.py is in no job")])

    def test_a_module_split_into_shares_runs_every_share_in_exactly_one_job(self) -> None:
        big = "tests/vm/test_big.py"
        files = {big: "import unittest\n"}

        def py(identifier: str, *selection: str, **fields) -> dict:
            return job(identifier, "tests", "python3 -B scripts/checkpoint_unittest.py --start-directory tests/vm "
                                            "--pattern test_big.py " + " ".join(selection), **fields)

        first = py("py-big", "--share test_big:1/3")
        second = py("py-big-2", "--share test_big:2/3", checks_inputs_of="py-big")
        third = py("py-big-3", "--share test_big:3/3", checks_inputs_of="py-big")
        self.assertEqual(self.problems(files=files, add=[first, second, third]), [])
        cases = (
            ("a share in two jobs", [first, second, py("py-big-3", "--share test_big:2/3", checks_inputs_of="py-big")],
             [(big, f"share 2/3 of {big} is run by 2 jobs (py-big-2, py-big-3); each share runs in exactly one"),
              (big, f"{big} is split into 3 shares, and no job runs share 3, so its tests run nowhere")]),
            ("a share in no job", [first, second],
             [(big, f"{big} is split into 3 shares, and no job runs share 3, so its tests run nowhere")]),
            # Keyed by (module, count) like the scheduler's share_parent, test_job_model.share_of
            # holds this first share of 2 to check no other job's inputs, so only the mismatched
            # counts (2 vs 3) fail.
            ("shares of different counts", [first, second, py("py-big-3", "--share test_big:2/2")],
             [(big, f"{big} is split into shares of different counts (2, 3); every job holding a share of it must "
                    "divide it the same way")]),
            ("a whole run besides", [first, second, third, py("py-big-whole")],
             [(big, f"{big} is split into shares, and py-big-whole runs it whole besides")]),
            ("not a share", [first, second, third, py("py-big-4", "--share test_big:4/3 --share test_big",
                                                      checks_inputs_of="py-big")],
             [(DEFINITIONS_PATH, "job 'py-big-4' names --share test_big:4/3, which is not MODULE:K/N with "
                                 "1 <= K <= N and N >= 2"),
              (DEFINITIONS_PATH, "job 'py-big-4' names --share test_big, which is not MODULE:K/N with "
                                 "1 <= K <= N and N >= 2"),
              (big, f"{big} is split into shares, and py-big-4 runs it whole besides")]),
            ("two shares in one job", [py("py-big", "--share test_big:1/2 --share test_big:2/2")],
             [(DEFINITIONS_PATH, "job 'py-big' names more than one share of test_big"),
              (big, f"{big} is split into 2 shares, and no job runs share 2, so its tests run nowhere")]),
            # A later share of test_big in 3, so it checks the inputs of the first (the split rule): only its
            # patterns stand as the problem.
            ("a module no pattern selects", [first, second, third, job(
                "py-big-a", "tests", "python3 -B scripts/checkpoint_unittest.py --start-directory tests/vm "
                                     "--pattern test_a.py --share test_big:1/3", checks_inputs_of="py-big")],
             [(DEFINITIONS_PATH, "job 'py-big-a' names --share test_big:1/3, but none of its patterns selects a "
                                 "module 'test_big' below tests/vm")]),
        )
        for name, added, expected in cases:
            with self.subTest(name):
                self.assertEqual(sorted(self.problems(files=files, add=added)), sorted(expected))

    def test_every_rust_package_with_tests_has_them_run_and_every_package_is_formatted(self) -> None:
        self.assertEqual(self.problems(without=("tests-demo",)), [
            missing_rust_target("apps/demo/src/lib.rs", "demo", "lib:demo")])
        self.assertEqual(self.problems(files={"crates/tool/src/lib.rs": "#[test]\nfn tool() {}\n"}), [
            missing_rust_target("crates/tool/src/lib.rs", "tool", "lib:tool")])
        self.assertEqual(self.problems(without=("fmt-tool",)), [
            ("crates/tool/Cargo.toml", "no job checks the formatting of Rust package 'tool'")])
        # `cargo fmt` without -p formats its manifest's package.
        self.assertEqual(self.problems(without=("fmt-shared",)), [
            ("crates/apps/shared/Cargo.toml", "no job checks the formatting of Rust package 'shared'")])

    def test_a_test_job_runs_what_a_build_it_depends_on_records(self) -> None:
        self.assertEqual(self.problems(jobs=replace_job(FIXTURE_JOBS, "tests-core", depends_on=[])), [
            (DEFINITIONS_PATH, "job 'tests-core' runs test executables from record 'core' but does not depend on "
                               "'build-core', which builds them")])
        self.assertEqual(self.problems(add=[job("tests-orphan", "tests", f"{RUST} run --record gone --package core "
                                                "--target bin:core", depends_on=["build-core"])]), [
            (DEFINITIONS_PATH, "job 'tests-orphan' runs test executables from record 'gone', which no job builds")])
        self.assertIn(
            (DEFINITIONS_PATH, "record 'core' is written by 2 build jobs (build-core, build-core-again); each record "
                               "has one"),
            self.problems(add=[job("build-core-again", "build", f"{RUST} build --record core --invocation=-p",
                                   skip_hashing=True)]))

    def test_a_binary_split_by_module_leaves_nothing_out_and_runs_nothing_twice(self) -> None:
        def split(*runs: tuple[str, str]) -> list[dict]:
            return [entry for entry in FIXTURE_JOBS if entry["id"] != "tests-core"] + [
                job(identifier, "tests", f"{RUST} run --record core --package core --target lib:core {selection}",
                    depends_on=["build-core"]) for identifier, selection in runs]

        binary = "the lib target 'core' of 'core' (record 'core')"
        self.assertEqual(self.problems(jobs=split(("tests-core-a", "--module a"), ("tests-core-b", "--module b"),
                                                  ("tests-core-rest", "--except-module a --except-module b"))), [])
        self.assertEqual(self.problems(jobs=split(("tests-core-a", "--module a"), ("tests-core-b", "--module b"),
                                                  ("tests-core-rest", "--except-module a"))), [
            (DEFINITIONS_PATH, f"module 'b' of {binary} is run by 'tests-core-b' and again by 'tests-core-rest', "
                               "which does not except it")])
        self.assertEqual(self.problems(jobs=split(("tests-core-a", "--module a"),
                                                  ("tests-core-rest", "--except-module a --except-module c"))), [
            (DEFINITIONS_PATH, f"job 'tests-core-rest' leaves module 'c' of {binary} to another job, but no job "
                               "selects it")])
        self.assertEqual(self.problems(jobs=split(("tests-core-a", "--module a"))), [
            (DEFINITIONS_PATH, f"job 'tests-core-a' runs only part of {binary}, and no other job runs the rest")])
        self.assertEqual(self.problems(jobs=split(("tests-core-a", "--module a"), ("tests-core-all", ""))), [
            (DEFINITIONS_PATH, f"{binary} is run whole by tests-core-all and again by other jobs")])

    def test_every_app_has_its_lockfile_checked_its_code_linted_and_its_payload_probed(self) -> None:
        self.assertEqual(self.problems(without=("osv-demo", "clippy-demo", "build-app-demo")), [
            ("apps/demo/Cargo.toml", "no job checks the lockfile of app demo against public advisories "
                                     "(scripts/dependency_security.py --manifest apps/demo/Cargo.toml)"),
            ("apps/demo/Cargo.toml", "no job runs Clippy over app demo"),
            ("apps/demo/seeddesk-app.toml", "no job builds the release payload of app demo and probes its build "
                                            "identity (scripts/test_job_apps.py probe demo)"),
            ("apps/demo/seeddesk-app.toml", "job 'build-runtime' composes the release runtime but depends on no "
                                            "job that builds app demo's release payload "
                                            "(scripts/test_job_apps.py probe demo)")])
        self.assertEqual(self.problems(without=("check-demo",)), [
            ("apps/demo/seeddesk-app.toml", "no job checks what SeedDesk requires of app demo on its own "
                                            "(scripts/app_checks.py apps/demo)")])

    def test_the_runtime_compositions_depend_on_a_build_of_every_component(self) -> None:
        composition = "job 'build-runtime' composes the release runtime but depends on no job that builds"
        self.assertEqual(self.problems(without=("build-runtime-desktop",)), [
            (DEFINITIONS_PATH, f"{composition} its desktop component (scripts/release-builds.py --component "
                               "desktop)")])
        def drop_dep(dep):
            return lambda e: [j for j in e["depends_on"] if j != dep]
        unpublished = replace_job(FIXTURE_JOBS, "build-runtime-fault", depends_on=drop_dep("build-rust-mutator-fault"))
        self.assertEqual(self.problems(jobs=unpublished), [
            (DEFINITIONS_PATH, "job 'build-runtime-fault' composes the VM runtime but depends on no job that "
                               "publishes the fault executables seeddesk-mutator (scripts/runtime_components.py "
                               "fault build-rust-mutator-fault)")])
        bare = replace_job(FIXTURE_JOBS, "build-runtime-fault", depends_on=drop_dep("build-runtime"))
        self.assertEqual(self.problems(jobs=bare), [
            (DEFINITIONS_PATH, "job 'build-runtime-fault' composes the VM runtime but depends on no job that "
                               "composes the release runtime it lays the fault executables over "
                               "(scripts/runtime_components.py compose)")])
        faulted = replace_job(FIXTURE_JOBS, "build-runtime",
                              depends_on=lambda e: [*e["depends_on"], "build-rust-mutator-fault"])
        self.assertEqual(self.problems(jobs=faulted), [
            (DEFINITIONS_PATH, "job 'build-runtime' composes the release runtime a gate hands over but depends on "
                               "'build-rust-mutator-fault', which publishes fault executables no hand-over reads; "
                               "the VM runtime lays them over it (scripts/runtime_components.py compose-fault)")])
        # A checked build publishes only the executables its own record names.
        borrowed = replace_job(
            FIXTURE_JOBS, "build-rust-desktop-all-features",
            command=lambda e: e["command"].replace("fault build-rust-desktop-all-features",
                                                   "fault build-rust-root-all-features"),
        )
        self.assertEqual(self.problems(jobs=borrowed), [
            (DEFINITIONS_PATH, "job 'build-rust-desktop-all-features' publishes the fault executables of "
                               "'build-rust-root-all-features'; a checked build publishes only its own "
                               "(scripts/runtime_components.py fault)"),
            (DEFINITIONS_PATH, "job 'build-runtime-fault' composes the VM runtime but depends on no job that "
                               "publishes the fault executables seeddesk-desktop, seeddesk-session-bus-holder "
                               "(scripts/runtime_components.py fault build-rust-desktop-all-features)")])
        self.assertEqual(self.problems(without=("build-xserver",)), [
            (DEFINITIONS_PATH, f"{composition} the X server (scripts/xwayland_server.py build)")])
        unmet = replace_job(FIXTURE_JOBS, "build-runtime", depends_on=drop_dep("build-app-demo"))
        self.assertEqual(self.problems(jobs=unmet), [
            ("apps/demo/seeddesk-app.toml", f"{composition} app demo's release payload "
                                            "(scripts/test_job_apps.py probe demo)")])

    def test_only_fault_mutator_consumers_need_the_complete_composition(self):
        minimal = replace_job(
            FIXTURE_JOBS, "build-runtime-fault",
            command=lambda e: e["command"] + " --without-mutator",
            depends_on=lambda e: [d for d in e["depends_on"] if d != "build-rust-mutator-fault"],
        )
        self.assertEqual(self.problems(jobs=minimal), [])
        for case in ('lifecycle', 'window-control-cancellation'):
            with self.subTest(case=case):
                # A selected case may consume the fault Mutator through its
                # prerequisite closure, not just its direct case arguments.
                registry = {'mutator': (DeclaredCase(case, 'acceptance'),
                                        DeclaredCase('later', 'acceptance', (case,)))}
                chain = replace_job(minimal, "vm-one",
                                    command="./scripts/run-vm-layer.sh --mode mutator --case later --case " + case)
                self.assertEqual(self.problems(jobs=chain, registry=registry), [
                    (DEFINITIONS_PATH, "job 'vm-one' runs the fault Mutator but depends on no complete fault "
                     "composition (scripts/runtime_components.py compose-fault without --without-mutator)")])
                complete = replace_job(
                    chain, "build-runtime-fault",
                    command="python3 -B scripts/runtime_components.py compose-fault",
                    depends_on=lambda e: [*e["depends_on"], "build-rust-mutator-fault"],
                )
                self.assertEqual(self.problems(jobs=complete, registry=registry), [])

    def test_a_component_built_when_needed_is_checked_by_a_production_check_of_itself(self) -> None:
        def built_when_needed(component: str) -> list[dict]:
            jobs = []
            for entry in FIXTURE_JOBS:
                jobs.append(dict(entry, built_when_needed=True) if entry["id"] == "build-runtime-mutator" else entry)
                if entry["id"] == "build-runtime-mutator":
                    jobs.append(job("check-production-mutator", "check",
                                    f"python3 -B scripts/production_check.py {component}",
                                    checks_inputs_of="build-runtime-mutator"))
            return jobs

        self.assertEqual(self.problems(jobs=built_when_needed("mutator")), [])
        self.assertEqual(self.problems(jobs=built_when_needed("root")), [
            (DEFINITIONS_PATH, "job 'build-runtime-mutator' builds the mutator component only where its outputs are "
                               "needed, but no job that checks its inputs runs scripts/production_check.py mutator"),
            (DEFINITIONS_PATH, "job 'check-production-mutator' checks the production configuration of root; it must "
                               "check exactly the inputs of the job that builds that component (checks_inputs_of)")])

    def test_every_shared_app_crate_has_its_documentation_tests_run(self) -> None:
        self.assertEqual(self.problems(without=("doctests-shared",)), [
            ("crates/apps/shared/Cargo.toml", "no job runs the documentation tests of shared app crate 'shared'")])

    def test_every_shared_app_and_root_crate_is_linted_by_clippy(self) -> None:
        self.assertEqual(self.problems(without=("clippy-shared",)), [
            ("crates/apps/shared/Cargo.toml", "no job runs Clippy over shared app crate 'shared'")])
        self.assertEqual(self.problems(without=("clippy-tool",)), [
            ("crates/tool/Cargo.toml", "no job runs Clippy over Rust package 'tool'")])

    def test_an_app_built_on_demand_is_checked_in_its_own_production_selection(self) -> None:
        for directory, expected in (("apps/demo", []), ("apps/other", [
            (DEFINITIONS_PATH, "job 'build-app-demo' builds app demo's payload only where needed, but no job "
                               "checking its inputs runs that app's production-check goal")])):
            chosen = []
            for entry in FIXTURE_JOBS:
                chosen.append(dict(entry, built_when_needed=True) if entry["id"] == "build-app-demo" else entry)
                if entry["id"] == "build-app-demo":
                    chosen.append(job("check-production-app-demo", "check",
                                      f'./scripts/cargo.sh --app-directory "$PWD/{directory}" production-check',
                                      checks_inputs_of="build-app-demo"))
            groups = family_groups(chosen)
            self.assertEqual(self.problems(jobs=chosen, groups=groups), expected)

    def test_the_root_library_group_holds_every_test_job_of_a_package_that_compiles_it(self) -> None:
        groups = family_groups(FIXTURE_JOBS)
        groups["root-library"] = [*RUNTIME_COMPONENT_RELEASE_BUILDS, "build-core", "tests-core"]
        self.assertEqual(self.problems(groups=groups), [])
        requiring = FIXTURE_FILES["apps/demo/Cargo.toml"] + 'core = { version = "*", registry = "seeddesk-app-api" }\n'
        # The fixture offers its apps the root package here, so this asks only
        # about the group; what an app may depend on is AppApiTests' question.
        self.assertEqual(self.problems(groups=groups, files={"apps/demo/Cargo.toml": requiring},
                                       app_api=("shared", "tool", "core")), [
            (DEFINITIONS_PATH, "group 'root-library' must hold every job that builds or runs test executables of a "
                               "package that compiles the root library (core, demo), and every release build of a "
                               "root workspace runtime component; it misses build-app-tests-demo, tests-demo")])
        # An optional dependency compiles nothing until a feature asks for it.
        optional = requiring.replace('core = { version = "*", registry = "seeddesk-app-api" }',
                                     'core = { version = "*", registry = "seeddesk-app-api", optional = true }')
        self.assertEqual(self.problems(groups=groups, files={"apps/demo/Cargo.toml": optional},
                                       app_api=("shared", "tool", "core")), [])
        groups["root-library"] = ["build-core", "tests-core"]
        self.assertEqual(self.problems(groups=groups), [
            (DEFINITIONS_PATH, "group 'root-library' must hold every job that builds or runs test executables of a "
                               "package that compiles the root library (core), and every release build of a root "
                               "workspace runtime component; it misses build-runtime-root, build-runtime-desktop, "
                               "build-runtime-renderer, build-runtime-mutator, build-runtime-merge-manager")])

    def test_every_package_a_runtime_component_compiles_names_its_build_job(self) -> None:
        def package(name: str, body: str = "") -> str:
            return f'[package]\nname = "{name}"\nversion = "0.1.0"\n{body}'

        # Root enables optional engine by default and codec/extra with codec's defaults disabled:
        # build-dependencies compile, whereas dev-dependencies, unenabled optionals, and disabled
        # defaults do not.
        files = {
            "Cargo.toml": package("core", '\n[workspace]\nmembers = ["crates/tool"]\n\n[features]\n'
                                          'default = ["fast"]\nfast = ["dep:engine", "codec/extra"]\n'
                                          'slow = ["dep:unused"]\n\n[dependencies]\n'
                                          'codec = { path = "crates/codec", default-features = false }\n'
                                          'engine = { path = "crates/engine", optional = true }\n'
                                          'unused = { path = "crates/unused", optional = true }\n\n'
                                          '[build-dependencies]\ngenerator = { path = "crates/generator" }\n\n'
                                          '[dev-dependencies]\ntesting = { path = "crates/testing" }\n'),
            "crates/codec/Cargo.toml": package("codec", '\n[features]\ndefault = ["dep:heavy"]\n'
                                                        'extra = ["dep:light"]\n\n[dependencies]\n'
                                                        'heavy = { path = "../heavy", optional = true }\n'
                                                        'light = { path = "../light", optional = true }\n'),
            "crates/engine/Cargo.toml": package("engine"),
            "crates/engine/build.rs": "fn main() {}\n",
            **{f"crates/{name}/Cargo.toml": package(name) for name in ("heavy", "light", "unused", "generator",
                                                                        "testing")},
            **{f"crates/{name}/src/lib.rs": "" for name in ("codec", "engine", "heavy", "light", "unused",
                                                            "generator", "testing")},
        }
        compiled = ["Cargo.toml", "src/lib.rs", "crates/codec/Cargo.toml", "crates/codec/src/lib.rs",
                    "crates/engine/Cargo.toml", "crates/engine/src/lib.rs", "crates/engine/build.rs",
                    "crates/generator/Cargo.toml", "crates/generator/src/lib.rs", "crates/light/Cargo.toml",
                    "crates/light/src/lib.rs"]

        def missing(paths: list[str]) -> list[tuple[str, str]]:
            def package_of(path: str) -> str:
                parts = PurePosixPath(path).parts
                return "/".join(parts[:2]) if parts[0] == "crates" else "the root package"

            return [(path, f"{path} must name build-runtime-root: the root runtime component's release build "
                           f"compiles {package_of(path)}, and the runtime component store reuses that job's "
                           "outputs by a key that covers only the files naming it")
                    for path in paths]

        def naming(paths: list[str]) -> dict[str, str]:
            entries: dict[str, dict] = {}
            for path in paths:
                entries.setdefault(test_job_model.mapping_path(test_job_model.directory_of(path)), {})[
                    PurePosixPath(path).name] = {"jobs": ["build-runtime-root"]}
            return {mapping: json.dumps(entry) for mapping, entry in entries.items()}

        with mock.patch.dict(test_job_coverage.RUNTIME_COMPONENT_PACKAGES, {"root": "core"}, clear=True):
            self.assertEqual(self.problems(files=files), missing(compiled))
            self.assertEqual(self.problems(files={**files, **naming(compiled)}), [])
            # A package two dependents ask for different features of builds
            # with both: the engine's default codec brings the heavy crate in.
            unified = {**files, **naming(compiled),
                       "crates/engine/Cargo.toml": package("engine", '\n[dependencies]\ncodec = { path = "../codec" }\n')}
            self.assertEqual(self.problems(files=unified), missing(["crates/heavy/Cargo.toml",
                                                                    "crates/heavy/src/lib.rs"]))

    def test_every_file_notices_are_read_from_names_the_job_that_checks_it(self) -> None:
        checker = job("py-notices", "tests", "python3 -B scripts/checkpoint_unittest.py --start-directory tests/vm "
                                             "--pattern test_third_party_notices.py")
        inputs = {
            "tests/vm/test_third_party_notices.py": "",
            "Cargo.lock": "",
            "third-party/smithay/src/lib.rs": "",
            "third-party/smithay/src/tjm.json": json.dumps({"lib.rs": {"jobs": []}}),
            "apps/demo/fonts/OFL.txt": "",
            # An inventory an older revision committed is no notice input.
            "apps/demo/third-party/inventory.json": "{}",
            "crates/apps/shared/data/rules.dat": "",
        }

        def stale(path: str, scope: str, checker: str = "'py-notices', which runs "
                  "tests/vm/test_third_party_notices.py") -> tuple[str, str]:
            return (path, f"{path} is read into the {scope!r} third-party notices, so its entry must "
                          f"name {checker}; without it a change to the file passes its gate unchecked")

        self.assertEqual(self.problems(add=[checker], files=inputs), [
            stale("Cargo.lock", "."),
            # An app's notices are the app's own check's, never SeedDesk's.
            stale("apps/demo/fonts/OFL.txt", "apps/demo",
                  "'check-demo', which runs the app's own check (scripts/app_checks.py apps/demo)"),
            stale("crates/apps/shared/data/rules.dat", "crates/apps/shared"),
            stale("third-party/smithay/src/lib.rs", "."),
        ])
        self.assertEqual(self.problems(add=[checker], files={
            **inputs,
            "tjm.json": json.dumps({"Cargo.lock": {"jobs": ["py-notices"]}}),
            "third-party/smithay/src/tjm.json": json.dumps({"lib.rs": {"jobs": ["py-notices"]}}),
            "apps/demo/fonts/tjm.json": json.dumps({"OFL.txt": {"jobs": ["check-demo"]}}),
            "crates/apps/shared/data/tjm.json": json.dumps({"rules.dat": {"jobs": ["py-notices"]}}),
        }), [])
        # With no notice check to name there is nothing to require.
        self.assertEqual(self.problems(files={"Cargo.lock": ""}), [])

    def test_a_family_group_holds_its_whole_family(self) -> None:
        groups = family_groups(FIXTURE_JOBS)
        groups["vm"] = ["build-runtime"]
        self.assertEqual(self.problems(groups=groups), [
            (DEFINITIONS_PATH, "group 'vm' must hold every job that boots a VM guest; it misses vm-one"),
            (DEFINITIONS_PATH, "group 'vm' must hold only every job that boots a VM guest; it also holds "
                               "build-runtime")])


class MandatoryPythonRootTests(unittest.TestCase):
    """Coverage policy survives removal or narrowing of the jobs it checks."""

    problems = InventoryRuleTests.problems

    def test_removing_the_fresh_install_job_leaves_its_module_uncovered(self) -> None:
        self.assertEqual(self.problems(without=("py-fresh-install-footprint",)), [
            ("tools/fresh-install/test_footprint.py",
             "Python test module tools/fresh-install/test_footprint.py is in no job")])

    def test_every_eligible_neighbor_requires_a_job_in_each_mandatory_root(self) -> None:
        for root in ("tests/vm", "tools/fresh-install"):
            with self.subTest(root=root):
                path = f"{root}/test_neighbor.py"
                self.assertEqual(self.problems(files={path: ""}), [
                    (path, f"Python test module {path} is in no job")])
                covering = job("py-neighbors", "tests", "python3 -B scripts/checkpoint_unittest.py "
                               f"--start-directory {root} --pattern 'test_*.py'")
                self.assertEqual(self.problems(files={path: ""}, add=[covering]), [])

    def test_discovery_requires_every_intermediate_package_marker(self) -> None:
        for root in ("tests/vm", "tools/fresh-install"):
            with self.subTest(root=root):
                path = f"{root}/pkg/nested/test_neighbor.py"
                files = {path: "", f"{root}/helper.py": "", f"{root}/test_neighbor.txt": ""}
                self.assertEqual(self.problems(files=files), [])
                files[f"{root}/pkg/nested/__init__.py"] = ""
                self.assertEqual(self.problems(files=files), [])
                files[f"{root}/pkg/__init__.py"] = ""
                self.assertEqual(self.problems(files=files), [
                    (path, f"Python test module {path} is in no job")])
                covering = job("py-packages", "tests", "python3 -B scripts/checkpoint_unittest.py "
                               f"--start-directory {root} --pattern test_neighbor.py")
                self.assertEqual(self.problems(files=files, add=[covering]), [])

    def test_scripts_gate_code_is_outside_the_mandatory_roots(self) -> None:
        self.assertEqual(self.problems(files={"scripts/__init__.py": "", "scripts/test_gate_code.py": ""}), [])

    def test_configured_repositories_do_not_inherit_seeddesks_mandatory_roots(self) -> None:
        repositories = {"fixture-apps": {
            "tests/vm/test_unselected.py": "",
            "tools/fresh-install/test_footprint.py": "",
            "tools/fresh-install/pkg/__init__.py": "",
            "tools/fresh-install/pkg/test_unselected.py": "",
        }}
        self.assertEqual(self.problems(repositories=repositories), [])
        self.assertEqual(self.problems(repositories=repositories, without=("py-fresh-install-footprint",)), [
            ("tools/fresh-install/test_footprint.py",
             "Python test module tools/fresh-install/test_footprint.py is in no job")])


class RustTargetCoverageTests(unittest.TestCase):
    """A package's library job cannot silently stand in for another program."""

    problems = InventoryRuleTests.problems
    EXTRA = {"tests/extra.rs": "#[test]\nfn extra() {}\n"}

    def test_an_unselected_integration_target_is_refused_and_a_selecting_job_covers_it(self) -> None:
        self.assertEqual(self.problems(files=self.EXTRA), [missing_rust_target("tests/extra.rs", "core", "test:extra")])
        selecting = job("tests-extra", "tests", f"{RUST} run --record core --package core --target test:extra",
                        depends_on=["build-core"])
        self.assertEqual(self.problems(files=self.EXTRA, add=[selecting]), [])

    def test_a_whole_package_job_covers_library_binary_and_integration_targets(self) -> None:
        files = {**self.EXTRA, "src/main.rs": "fn main() {}\n#[test]\nfn bin_test() {}\n"}
        whole = [dict(entry, command="./scripts/cargo.sh test --package core")
                 if entry["id"] == "tests-core" else entry for entry in FIXTURE_JOBS]
        self.assertEqual(self.problems(files=files, jobs=whole), [])
        for selection in ("--package=core", "-pcore --tests", "-p core --all-targets",
                          "-p core --lib --bin core --test=extra"):
            with self.subTest(selection=selection):
                selected = [dict(entry, command="./scripts/cargo.sh test " + selection)
                            if entry["id"] == "tests-core" else entry for entry in whole]
                self.assertEqual(self.problems(files=files, jobs=selected), [])
        for flags in ("--lib", "--lib --no-run", "--doc"):
            with self.subTest(flags=flags):
                narrowed = [dict(entry, command=entry["command"] + " " + flags)
                            if entry["id"] == "tests-core" else entry for entry in whole]
                problems = self.problems(files=files, jobs=narrowed)
                self.assertIn(missing_rust_target("tests/extra.rs", "core", "test:extra"), problems)
                self.assertIn(missing_rust_target("src/main.rs", "core", "bin:core"), problems)

    def test_ignored_tests_exempt_a_target_only_through_the_existing_inventory(self) -> None:
        ignored = '#[test]\n#[ignore = "opt-in performance workload"]\nfn extra() {}\n'
        files = {"tests/extra.rs": ignored}
        missing = [missing_rust_target("tests/extra.rs", "core", "test:extra")]
        self.assertEqual(self.problems(files=files), missing)
        files["config/test-exclusions.json"] = json.dumps({"schema": 1, "rust_ignored": [
            {"path": "tests/extra.rs", "function": "extra", "reason": "opt-in performance workload"}]})
        self.assertEqual(self.problems(files=files), [])
        self.assertEqual(self.problems(files={**files, "tests/extra.rs": ignored + '#[test]\nfn mandatory() {}\n'}),
                         missing)
        self.assertEqual(self.problems(files={**files, "tests/extra.rs": ignored.replace("extra()", "other()")}),
                         missing)

    def test_explicit_test_targets_and_test_false_override_discovery(self) -> None:
        manifest = FIXTURE_FILES["Cargo.toml"].replace('version = "0.1.0"', 'version = "0.1.0"\nedition = "2021"')
        explicit = '\n[[test]]\nname = "custom"\npath = "checks/custom.rs"\n'
        files = {"Cargo.toml": manifest + explicit, "checks/custom.rs": "#[test]\nfn custom() {}\n"}
        self.assertEqual(self.problems(files=files), [missing_rust_target("checks/custom.rs", "core", "test:custom")])
        self.assertEqual(self.problems(files={**files, "Cargo.toml": manifest + explicit + "test = false\n"}), [])
        override = '\n[[test]]\nname = "extra"\ntest = false\n'
        self.assertEqual(self.problems(files={**self.EXTRA, "Cargo.toml": manifest + override}), [])
        self.assertEqual(self.problems(files={**self.EXTRA, "Cargo.toml": manifest.replace(
            '[workspace]', 'autotests = false\n\n[workspace]')}), [])

    def test_binary_discovery_library_names_and_disabled_targets(self) -> None:
        files = {"src/bin/extra/main.rs": "#[test]\nfn extra() {}\n"}
        self.assertEqual(self.problems(files=files), [missing_rust_target("src/bin/extra/main.rs", "core", "bin:extra")])
        manifest = FIXTURE_FILES["Cargo.toml"].replace('[workspace]', 'autobins = false\n\n[workspace]')
        self.assertEqual(self.problems(files={**files, "Cargo.toml": manifest}), [])
        manifest = FIXTURE_FILES["Cargo.toml"] + '\n[lib]\nname = "renamed"\n'
        self.assertEqual(self.problems(files={"Cargo.toml": manifest}), [
            missing_rust_target("src/lib.rs", "core", "lib:renamed")])
        self.assertEqual(self.problems(files={"Cargo.toml": manifest + "test = false\n"}, without=("tests-core",)), [])

    def test_target_modules_are_followed_and_comment_fixtures_are_not_tests(self) -> None:
        files = {"tests/extra.rs": '#[path = "common/body.rs"] mod body;\n',
                 "tests/common/body.rs": '#[test]\nfn extra() {}\n'}
        self.assertEqual(self.problems(files=files), [missing_rust_target("tests/extra.rs", "core", "test:extra")])
        self.assertEqual(self.problems(files={"tests/extra.rs": '// #[test] fn unused() {}\n'
                                                              'const TEXT: &str = "#[test] fn unused() {}";\n'}), [])

    def test_examples_opted_into_testing_and_custom_harnesses_require_a_job(self) -> None:
        example = '\n[[example]]\nname = "sample"\ntest = true\n'
        files = {"Cargo.toml": FIXTURE_FILES["Cargo.toml"] + example,
                 "examples/sample.rs": '#[test]\nfn sample() {}\n'}
        self.assertEqual(self.problems(files=files), [
            missing_rust_target("examples/sample.rs", "core", "example:sample")])
        custom = '\n[[test]]\nname = "custom"\npath = "checks/custom.rs"\nharness = false\n'
        self.assertEqual(self.problems(files={"Cargo.toml": FIXTURE_FILES["Cargo.toml"] + custom,
                                              "checks/custom.rs": "fn main() {}\n"}), [
            missing_rust_target("checks/custom.rs", "core", "test:custom")])


class ConsumerGroupTests(unittest.TestCase):
    """The groups a shared crate's files name instead of the apps that use it."""

    problems = InventoryRuleTests.problems

    # demo uses shared, and shared uses tool: demo reaches both.
    USES = {
        "crates/apps/shared/Cargo.toml": '[package]\nname = "shared"\nversion = "0.1.0"\n\n[dependencies]\n'
                                         'tool = { path = "../../tool" }\n\n[workspace]\n',
    }
    UNUSED = {**USES, "apps/demo/Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\n'}

    def consumer_groups(self, **members) -> dict[str, list[str]]:
        groups = family_groups(FIXTURE_JOBS)
        for crate in ("shared", "tool"):
            groups[f"app-payloads-using-{crate}"] = ["build-app-demo"]
            groups[f"app-test-builds-using-{crate}"] = ["build-app-tests-demo"]
            groups[f"app-tests-of-{crate}"] = []
        groups["app-tests-of-shared"] = ["build-shared-tests", "tests-shared"]
        groups.update(members)
        return groups

    def test_every_app_that_reaches_a_crate_joins_its_groups_and_no_other_does(self) -> None:
        self.assertEqual(self.problems(groups=self.consumer_groups(), files=self.USES), [])
        # The fixture leaves an empty group out of its definitions, so the
        # group holds a stranger instead of the app's payload build.
        self.assertEqual(self.problems(groups=self.consumer_groups(**{"app-payloads-using-tool": ["build-core"]}),
                                       files=self.USES), [
            ("apps/demo/TestJobDefinitions.json",
             "apps/demo/TestJobDefinitions.json must add build-app-demo to group 'app-payloads-using-tool' "
             "(its Cargo.toml reaches 'tool'); a change to the files that name that group would never reach it"),
            (DEFINITIONS_PATH, "group 'app-payloads-using-tool' holds 'build-core', which is not owed by an app "
                               "whose Cargo.toml reaches that crate")])
        self.assertEqual(self.problems(groups=self.consumer_groups(), files=self.UNUSED), [
            (DEFINITIONS_PATH, "build-shared-tests builds the tests of 'shared' in every app graph that reaches it, "
                               "but no app's Cargo.toml reaches it"),
            *((DEFINITIONS_PATH, f"group {name!r} holds {member!r}, which is not owed by an app whose Cargo.toml "
                                 "reaches that crate")
              for name, member in (
                  ("app-payloads-using-shared", "build-app-demo"),
                  ("app-test-builds-using-shared", "build-app-tests-demo"),
                  ("app-payloads-using-tool", "build-app-demo"),
                  ("app-test-builds-using-tool", "build-app-tests-demo"),
              ))])

    def test_selected_optional_facade_dependency_owes_consumer_and_exercising_groups(self) -> None:
        facade = self.USES["crates/apps/shared/Cargo.toml"].replace(
            'tool = { path = "../../tool" }', 'tool = { path = "../../tool", optional = true }')
        facade += '\n[features]\nnetwork = ["dep:tool"]\n'
        app = FIXTURE_FILES["apps/demo/Cargo.toml"].replace(
            'registry = "seeddesk-app-api"', 'registry = "seeddesk-app-api", features = ["network"]')
        files = {"crates/apps/shared/Cargo.toml": facade, "apps/demo/Cargo.toml": app}
        groups = self.consumer_groups()
        self.assertEqual(self.problems(groups=groups, files=files), [])
        groups["app-checks-exercising-tool"] = ["fmt-demo"]
        self.assertIn(("apps/demo/TestJobDefinitions.json",
            "apps/demo/TestJobDefinitions.json must add tests-demo to group 'app-checks-exercising-tool' "
            "(its Cargo.toml reaches 'tool', and its tests observe what that crate does); a change to the files "
            "that name that group would never run them"), self.problems(groups=groups, files=files))

    def test_a_crates_own_tests_group_holds_its_shared_build_and_runs_and_no_app_joins_it(self) -> None:
        """`@app-tests-of-<crate>` reaches the crate's own tests in every app
        graph: the shared build and what runs from its record, never an app's
        jobs, which no longer run the crate's tests at all."""

        self.assertEqual(self.problems(groups=self.consumer_groups(
            **{"app-tests-of-shared": ["build-shared-tests"]}), files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-tests-of-shared' must hold every job that builds or runs the tests of "
                               "'shared' in the apps' graphs; it misses tests-shared")])
        self.assertEqual(self.problems(groups=self.consumer_groups(
            **{"app-tests-of-shared": ["build-app-tests-demo", "build-shared-tests", "tests-shared"]}),
            files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-tests-of-shared' holds 'build-app-tests-demo', which neither builds nor "
                               "runs the tests of 'shared' in the apps' graphs (scripts/test_job_rust.py build "
                               "--shared shared)")])
        groups = self.consumer_groups()
        del groups["app-tests-of-shared"]
        self.assertEqual(self.problems(groups=groups, files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-tests-of-shared' is not defined, but build-shared-tests, tests-shared "
                               "build or run the tests of 'shared' in the apps' graphs and must join it")])

    def declared_unit_problems(self, unit: list[str], *, without=()) -> list[tuple[str, str]]:
        """Problems when demo declares standard_jobs unit goal unit (making its test build from
        build-rust-app-demo like a repository app), omitting root jobs named in without.
        """

        jobs = [dict(entry, depends_on=["build-rust-app-demo"]) if entry["id"] == "tests-demo" else entry
                for entry in FIXTURE_JOBS if entry["id"] not in ("build-app-tests-demo", *without)]
        groups = {name: members for name, members in family_groups(jobs).items() if members}
        groups["app-test-builds-using-shared"] = []
        root_fields = {
            "app_job_slots": {"build-rust-app-": "build-core"},
            "app_job_template": [{
                "id": "build-rust-app-{app}", "kind": "build", "skip_hashing": True,
                "command": f"{RUST} build --record app-{{app}} --app {{app}}{{unit_arguments}}",
                "description": "The {app} test build fixture.",
                "groups": ["all", "rust-tests", "app-test-builds-using-{uses}"],
            }],
            "groups": groups,
        }
        declaration = {"uses": ["shared"], "formatted": [{"suffix": "", "package": "demo"}], "unit": unit,
                       "tests": [{"suffix": "", "package": "demo", "target": "lib:demo"}]}
        return self.problems(jobs=jobs, root_fields=root_fields, files={
            "apps/demo/TestJobDefinitions.json": json.dumps({"standard_jobs": declaration})})

    def test_a_unit_goal_leaves_its_shared_crates_to_their_shared_builds(self) -> None:
        # A declared unit goal may test the shared crate on a line of its own:
        # `make unit` runs it, and the shared build compiles it in every app
        # graph rather than the app's own test build.
        self.assertEqual(self.declared_unit_problems(["-p demo", "-p shared"]), [])
        compiling = ("job 'build-app-tests-demo' compiles `cargo test -p shared` in app demo's graph; a crate the "
                     "apps share has its tests compiled once in every distinct app graph by a shared build "
                     "(scripts/test_job_rust.py build --shared shared), never once per app")
        twice = [dict(entry, command=entry["command"] + " --invocation='-p shared'")
                 if entry["id"] == "build-app-tests-demo" else entry for entry in FIXTURE_JOBS]
        self.assertEqual(self.problems(jobs=twice), [(DEFINITIONS_PATH, compiling)])
        per_app = job("tests-demo-shared", "tests", f"{RUST} run --record app-demo --package shared "
                                                    "--target lib:shared", depends_on=["build-app-tests-demo"])
        self.assertEqual(self.problems(jobs=[*twice, per_app]), [
            (DEFINITIONS_PATH, "job 'tests-demo-shared' runs the tests of 'shared' from app demo's record; a crate "
                               "the apps share has its tests run once in every distinct app graph by a shared build "
                               "(scripts/test_job_rust.py build --shared shared), never once per app"),
            (DEFINITIONS_PATH, compiling)])
        # A declared unit line for a shared crate no shared build compiles
        # would leave that crate's tests in the app's graph unrun.
        self.assertEqual(self.declared_unit_problems(["-p demo", "-p shared"],
                                                     without=("build-shared-tests", "tests-shared")), [
            missing_rust_target("crates/apps/shared/src/lib.rs", "shared", "lib:shared"),
            ("apps/demo/TestJobDefinitions.json",
             "apps/demo/TestJobDefinitions.json declares the unit invocation `-p shared`, which app demo's own test "
             "build leaves to the crate's shared build, but no job builds its tests in the apps' graphs "
             "(scripts/test_job_rust.py build --shared shared)")])
        unknown = job("build-shared-gone", "build", f"{RUST} build --record shared-gone --shared gone",
                      skip_hashing=True)
        self.assertIn(
            (DEFINITIONS_PATH, "job 'build-shared-gone' builds the tests of 'gone' in every app graph, but the tree "
                               "declares no Rust package of that name"),
            self.problems(add=[unknown]))

    def test_the_files_that_decide_an_apps_graph_name_the_shared_test_runs(self) -> None:
        """A change to an app's Cargo.lock or Cargo.toml can make its graph of a
        shared crate diverge from another app's or converge with it, so both
        entries name the crate's shared test runs, and only while it reaches it."""

        def mapping(*jobs: str) -> dict[str, str]:
            # The app's notices are read from the lockfile as well, which the
            # app's own check holds.
            return {"apps/demo/Cargo.lock": "",
                    "apps/demo/tjm.json": json.dumps({name: {"jobs": [*jobs, "check-demo"]}
                                                      for name in ("Cargo.toml", "Cargo.lock")})}

        self.assertEqual(self.problems(files=mapping("tests-shared")), [])
        self.assertEqual(self.problems(files=mapping("tests-demo")), [
            (f"apps/demo/{name}", f"apps/demo/{name} must name tests-shared: it decides which graph of 'shared' "
                                  "app demo builds, so a change to it runs that crate's tests again in every graph")
            for name in ("Cargo.toml", "Cargo.lock")])
        self.assertIn(
            ("apps/demo/Cargo.lock", "apps/demo/Cargo.lock names tests-shared, but app demo's Cargo.toml does not "
                                     "reach 'shared'"),
            self.problems(files={**mapping("tests-shared"), **self.UNUSED}))

    def test_a_group_an_app_owes_must_be_defined(self) -> None:
        groups = self.consumer_groups()
        del groups["app-test-builds-using-tool"]
        self.assertEqual(self.problems(groups=groups, files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-test-builds-using-tool' is not defined, but demo reaches 'tool' and "
                               "must join it")])

    def test_groups_for_a_package_the_tree_lacks_are_refused(self) -> None:
        groups = self.consumer_groups(**{"app-payloads-using-gone": ["build-app-demo"]})
        self.assertIn((DEFINITIONS_PATH, "groups for the users of 'gone' name no Rust package the tree declares"),
                      self.problems(groups=groups, files=self.USES))

    def declared_tests_problems(self, tests_groups=("app-checks-exercising-{uses}",), *, exercising=(),
                                own_groups=None, defined=True) -> list[tuple[str, str]]:
        """Problems when demo uses template-generated test build/run joining tests_groups plus
        own_groups, with root defining app-checks-exercising-shared (holding exercising) when
        defined is true.
        """

        jobs = [entry for entry in FIXTURE_JOBS if entry["id"] not in ("build-app-tests-demo", "tests-demo")]
        groups = {name: members for name, members in family_groups(jobs).items() if members}
        groups["app-test-builds-using-shared"] = []
        if defined:
            groups["app-checks-exercising-shared"] = list(exercising)
        root_fields = {
            "app_job_slots": {"build-rust-app-": "build-core", "tests-app-": "tests-core"},
            "app_job_template": [{
                "id": "build-rust-app-{app}", "kind": "build", "skip_hashing": True,
                "command": f"{RUST} build --record app-{{app}} --app {{app}}{{unit_arguments}}",
                "description": "The {app} test build fixture.",
                "groups": ["all", "rust-tests", "app-test-builds-using-{uses}"],
            }, {
                "each": "tests", "id": "tests-app-{app}{suffix}", "kind": "tests",
                "depends_on": ["build-rust-app-{app}"],
                "command": f"{RUST} run --record app-{{app}} --package {{package}} --target {{target}}",
                "description": "The {app} test run fixture.",
                "groups": ["all", "rust-tests", *tests_groups],
            }],
            "groups": groups,
        }
        declaration = {"uses": ["shared"], "formatted": [{"suffix": "", "package": "demo"}], "unit": ["-p demo"],
                       "tests": [{"suffix": "", "package": "demo", "target": "lib:demo"}]}
        return self.problems(jobs=jobs, root_fields=root_fields, files={
            "apps/demo/TestJobDefinitions.json": json.dumps({"standard_jobs": declaration,
                                                             **({"groups": own_groups} if own_groups else {})})})

    def test_every_app_that_reaches_a_crate_has_its_tests_exercise_it(self) -> None:
        """Shared files whose behaviour apps observe name @app-checks-exercising-<crate>; every app
        reaching the crate owes that group all its test runs (auto-joined via uses so changes cannot
        break apps unseen).
        """

        self.assertEqual(self.declared_tests_problems(), [])
        self.assertEqual(self.declared_tests_problems(()), [
            ("apps/demo/TestJobDefinitions.json",
             "apps/demo/TestJobDefinitions.json must add tests-app-demo to group 'app-checks-exercising-shared' "
             "(its Cargo.toml reaches 'shared', and its tests observe what that crate does); a change to the files "
             "that name that group would never run them")])
        # An app that writes its jobs out joins with them itself.
        self.assertEqual(self.declared_tests_problems(
            (), own_groups={"app-checks-exercising-shared": ["tests-app-demo"]}), [])
        # A crate none of whose files name the group asks nothing of its apps.
        self.assertEqual(self.declared_tests_problems((), defined=False), [])

    def test_only_an_app_that_reaches_a_crate_may_say_its_checks_exercise_it(self) -> None:
        refused = "which is not a test, check or formatting job of an app whose Cargo.toml reaches that crate"
        self.assertEqual(self.declared_tests_problems(
            exercising=["tests-core"], own_groups={"app-checks-exercising-shared": ["build-rust-app-demo"]}), [
            (DEFINITIONS_PATH, f"group 'app-checks-exercising-shared' holds 'tests-core', {refused}"),
            ("apps/demo/TestJobDefinitions.json",
             f"group 'app-checks-exercising-shared' holds 'build-rust-app-demo', {refused}"),
        ])

    def test_an_app_family_group_holds_every_app_and_nothing_else(self) -> None:
        groups = self.consumer_groups(**{"app-advisories": ["osv-demo", "tests-core"], "app-clippy": []})
        # An empty group is left out of the fixture's definitions, and an
        # undefined family group asks nothing of the apps.
        self.assertEqual(self.problems(groups=groups, files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-advisories' holds 'tests-core', which is not every app's advisory check")])
        groups["app-clippy"] = ["fmt-demo"]
        self.assertEqual(self.problems(groups=groups, files=self.USES), [
            (DEFINITIONS_PATH, "group 'app-advisories' holds 'tests-core', which is not every app's advisory check"),
            ("apps/demo/TestJobDefinitions.json",
             "apps/demo/TestJobDefinitions.json must add clippy-demo to group 'app-clippy' (every app's Clippy "
             "run); a change to the files that name that group would never reach it"),
            (DEFINITIONS_PATH, "group 'app-clippy' holds 'fmt-demo', which is not every app's Clippy run"),
        ])


class AppApiTests(unittest.TestCase):
    """An app builds on SeedDesk only through the packages `app_api_crates`
    offers, named from the app interface rather than by where they lie."""

    problems = InventoryRuleTests.problems

    INTERFACE = '{ version = "*", registry = "seeddesk-app-api" }'
    REFUSED = ("which is not one of the SeedDesk packages an app may depend on; "
               "TestJobDefinitions.json lists those in 'app_api_crates'")

    @classmethod
    def demo_naming(cls, *crates: str, extra: str = "") -> dict[str, str]:
        dependencies = "".join(f"{crate} = {cls.INTERFACE}\n" for crate in crates)
        return {"apps/demo/Cargo.toml": f'[package]\nname = "demo"\nversion = "0.1.0"\n\n[dependencies]\n'
                                        f'{dependencies}{extra}'}

    @staticmethod
    def by_path(manifest: str, directory: str) -> tuple[str, str]:
        return (manifest, f"{manifest} depends on {directory} by its path, which says where something outside "
                          "the app lies; an app takes a SeedDesk package from the app interface instead, as "
                          '<name> = { version = "*", registry = "seeddesk-app-api" }, and only one '
                          "TestJobDefinitions.json lists in 'app_api_crates'")

    def api_problems(self, **arguments) -> list[tuple[str, str]]:
        return [found for found in self.problems(**arguments)
                if "app_api_crates" in found[1] or "app interface" in found[1]]

    def test_an_app_may_name_an_offered_package_from_the_app_interface(self) -> None:
        self.assertEqual(self.api_problems(files=self.demo_naming("shared", "tool")), [])

    def test_the_inspected_tree_refuses_workspace_dependency_inheritance(self) -> None:
        for extra in ('[workspace.dependencies]\n',
                      '[dependencies]\nshared = { workspace = true }\n',
                      '[target.\'cfg(unix)\'.dev-dependencies]\nordinary = { workspace = true }\n',
                      '[build-dependencies]\nordinary = { workspace = true }\n'):
            for path in ('apps/demo/Cargo.toml', 'apps/demo/member/Cargo.toml'):
                with self.subTest(extra=extra, path=path):
                    files = {path: '[package]\nname = "sample"\nversion = "0.1.0"\n' + extra}
                    found = [problem for problem in self.problems(files=files)
                             if 'declares every dependency directly' in problem[1]]
                    self.assertEqual(len(found), 1)
                    self.assertEqual(found[0][0], path)
                    self.assertIn('name = { version = "*", registry = "seeddesk-app-api" }', found[0][1])

    def test_an_app_may_not_name_a_package_seeddesk_does_not_offer(self) -> None:
        self.assertEqual(self.api_problems(files=self.demo_naming("core", "shared")), [
            ("apps/demo/Cargo.toml", f"apps/demo/Cargo.toml depends on 'core', {self.REFUSED}")])
        self.assertEqual(self.api_problems(files=self.demo_naming("tool"), app_api=("shared",)), [
            ("apps/demo/Cargo.toml", f"apps/demo/Cargo.toml depends on 'tool', {self.REFUSED}")])

    def test_an_app_never_names_where_anything_outside_its_directory_lies(self) -> None:
        # Not even an offered package, and not even optionally: the app could
        # no longer move.
        extra = ('tool = { path = "../../crates/tool" }\n'
                 'elsewhere = { path = "../../crates/elsewhere", optional = true }\n')
        self.assertEqual(self.api_problems(files=self.demo_naming("shared", extra=extra)), [
            self.by_path("apps/demo/Cargo.toml", "crates/tool"),
            self.by_path("apps/demo/Cargo.toml", "crates/elsewhere")])

    def test_an_app_may_depend_on_its_own_packages_by_path(self) -> None:
        files = {**self.demo_naming("shared", extra='probe = { path = "probe" }\n'),
                 "apps/demo/probe/Cargo.toml": '[package]\nname = "demo-probe"\nversion = "0.1.0"\n'
                                               f'\n[dependencies]\ntool = {self.INTERFACE}\n'}
        self.assertEqual(self.api_problems(files=files), [])
        files["apps/demo/probe/Cargo.toml"] += 'local-tool = { path = "../../../crates/tool" }\n'
        self.assertEqual(self.api_problems(files=files), [self.by_path("apps/demo/probe/Cargo.toml", "crates/tool")])

    def test_only_an_app_names_packages_from_the_app_interface(self) -> None:
        shared = '[package]\nname = "shared"\nversion = "0.1.0"\n\n[dependencies]\n' \
                 f'tool = {self.INTERFACE}\n\n[workspace]\n'
        self.assertEqual(self.api_problems(files={"crates/apps/shared/Cargo.toml": shared}), [
            ("crates/apps/shared/Cargo.toml", "crates/apps/shared/Cargo.toml names tool from the app interface "
                                              "(registry 'seeddesk-app-api'), which only an app's build supplies; "
                                              "SeedDesk's own packages name each other by path")])

    def test_the_offered_packages_are_declared_and_are_seeddesk_packages(self) -> None:
        self.assertEqual(self.api_problems(app_api=None), [
            (DEFINITIONS_PATH, "TestJobDefinitions.json must list in 'app_api_crates' the SeedDesk packages an app "
                               "may depend on, because the tree holds repository apps")])
        self.assertEqual(self.api_problems(app_api=("shared", "gone", "demo")), [
            (DEFINITIONS_PATH, "'app_api_crates' lists 'gone', which names no Rust package the tree declares"),
            (DEFINITIONS_PATH, "'app_api_crates' lists 'demo', which is an app's own package rather than "
                               "SeedDesk's")])


class AppFacingTests(unittest.TestCase):
    """The root jobs an app's files may name besides its own (`app_facing_jobs`)."""

    problems = InventoryRuleTests.problems
    COMPARISON = job("app-catalog", "check",
                     'python3 -B scripts/app_catalog.py validate --root "$PWD" --target-directory "$PWD/target"')
    CLAIMS = "it states what app demo claims beside every other app, which its own check and the comparison " \
             "of every app hold"

    def facing_problems(self, **arguments) -> list[tuple[str, str]]:
        return [found for found in self.problems(**arguments)
                if "app_facing_jobs" in found[1] or self.CLAIMS in found[1]]

    def test_a_tree_with_apps_declares_what_they_may_name(self) -> None:
        self.assertEqual(self.facing_problems(app_facing=None), [
            (DEFINITIONS_PATH, "TestJobDefinitions.json must list in 'app_facing_jobs' the root jobs an app's files "
                               "may name, because the tree holds repository apps")])

    def test_every_root_job_apps_must_name_is_one_they_may_name(self) -> None:
        required = "apps' files are required to name it, so an app in another repository could not do without it"
        self.assertEqual(self.facing_problems(add=[self.COMPARISON], app_facing=()), [
            (DEFINITIONS_PATH, f"'app_facing_jobs' must list 'tests-shared': {required}"),
            (DEFINITIONS_PATH, f"'app_facing_jobs' must list 'app-catalog': {required}")])
        self.assertEqual(self.facing_problems(add=[self.COMPARISON], app_facing=("tests-shared", "app-catalog")), [])

    def test_an_apps_claims_reach_its_own_check_and_the_comparison(self) -> None:
        def entries(*jobs: str) -> dict[str, str]:
            return {"apps/demo/performance.json": "{}",
                    "apps/demo/tjm.json": json.dumps({name: {"jobs": list(jobs)}
                                                      for name in ("seeddesk-app.toml", "performance.json")})}

        arguments = {"add": [self.COMPARISON], "app_facing": ("tests-shared", "app-catalog")}
        self.assertEqual(self.facing_problems(files=entries("check-demo"), **arguments), [
            (f"apps/demo/{name}", f"apps/demo/{name} must name app-catalog: {self.CLAIMS}")
            for name in ("seeddesk-app.toml", "performance.json")])
        self.assertEqual(self.facing_problems(files=entries("app-catalog"), **arguments), [
            (f"apps/demo/{name}", f"apps/demo/{name} must name check-demo: {self.CLAIMS}")
            for name in ("seeddesk-app.toml", "performance.json")])
        self.assertEqual(self.facing_problems(files=entries("check-demo", "app-catalog"), **arguments), [])


class CommandReadingTests(unittest.TestCase):

    def definitions(self, *commands: str) -> test_job_model.Definitions:
        jobs = tuple(test_job_model.Job(f"job-{index}", "tests", command, "A fixture.", index=index)
                     for index, command in enumerate(commands))
        return test_job_model.Definitions(jobs=jobs, groups={}, hub_files=(), host_packages=())

    def test_simple_commands_split_at_shell_operators_and_keep_quotes(self) -> None:
        self.assertEqual(
            test_job_coverage.segments("A=1 python3 -B x.py --flag='a b' && ./y.sh; z | w"),
            [["A=1", "python3", "-B", "x.py", "--flag=a b"], ["./y.sh"], ["z"], ["w"]],
        )

    def test_a_conditional_assignment_of_its_own_name_is_read_as_an_assignment(self) -> None:
        # `${NAME:+"NAME=value"}` assigns NAME only where it is set: the osv
        # jobs hand a gate runner server's supplied crate standing through
        # `env -i` this way. It stands before or after `env` like any other.
        supplied = ('${SEEDDESK_CRATE_STANDING_SUPPLIED:+"SEEDDESK_CRATE_STANDING_SUPPLIED='
                    '$SEEDDESK_CRATE_STANDING_SUPPLIED"}')
        declared = test_job_coverage.declared(self.definitions(
            f'/usr/bin/env -i PATH=/usr/bin {supplied} /usr/bin/python3 -I scripts/dependency_security.py '
            '--manifest "$PWD/Cargo.toml"',
            f'{supplied} python3 -B scripts/dependency_security.py --manifest "$PWD/apps/a/Cargo.toml"',
        ))
        self.assertEqual(declared.osv_runs, (test_job_coverage.OsvRun("job-0", "Cargo.toml"),
                                             test_job_coverage.OsvRun("job-1", "apps/a/Cargo.toml")))
        # Only that exact shape: another name, a default or no assignment is
        # a word the command runs, never one the reader may skip.
        for word in ('${A:+"B=1"}', '${A:-"A=1"}', '${A:+"A"}', '${A:+"A=1"}x'):
            with self.subTest(word=word):
                [words] = test_job_coverage.segments(f"{word} python3 -B x.py")
                self.assertNotEqual(test_job_coverage._program(words)[0], "x.py")

    def test_each_runner_is_read_from_its_own_arguments(self) -> None:
        declared = test_job_coverage.declared(self.definitions(
            "SEEDDESK_GATE_SLOT_HELD=1 python3 -B scripts/checkpoint_unittest.py --start-directory tests/vm "
            "--pattern test_a.py --pattern test_b.py",
            "python3 -B scripts/test_job_rust.py run --record r --package p --target bin:b --module m",
            "python3 -B scripts/test_job_rust.py build --record r --app a --invocation='--all-targets -p x'",
            './scripts/run-vm-layer.sh --mode desktop --case one --case two --production-release-directory "$PWD/t"',
            './scripts/cargo.sh --manifest-path "$PWD/apps/a/Cargo.toml" --target-dir "$PWD/t" fmt -p a -- --check',
            "python3 -B scripts/runtime_components.py compose",
            '/usr/bin/env -i PATH=/usr/bin LANG=C.UTF-8 /usr/bin/python3 -I scripts/dependency_security.py '
            '--manifest "$PWD/Cargo.toml"',
            './scripts/cargo.sh --app-directory "$PWD/apps/a" build && python3 -B scripts/test_job_apps.py probe a',
            'python3 -B scripts/runtime_components.py reuse build-runtime-desktop || ./scripts/release-builds.py '
            '--component desktop --production-target-dir "$PWD/target"',
            'python3 -B scripts/xwayland_server.py build --cache-directory "$PWD/x" --output "$PWD/target/X"',
            "python3 -B scripts/test_job_rust.py build --record f --target-name f --fault-executables "
            "--build-invocation='-p x' && python3 -B scripts/runtime_components.py fault job-10",
        ))
        self.assertEqual(declared.python_runs, (test_job_coverage.PythonRun(
            "job-0", ("test_a", "test_b"), "tests/vm", ("test_a.py", "test_b.py")),))
        self.assertEqual(declared.rust_runs, (test_job_coverage.RustRun(
            "job-1", "r", "p", "bin", "b", ("m",), (), None),))
        self.assertEqual(declared.rust_builds, (test_job_coverage.RustBuild("job-2", "r", "a", ("--all-targets -p x",)),
                                                test_job_coverage.RustBuild("job-10", "f", None, ())))
        self.assertEqual(declared.vm_runs, (test_job_coverage.VmRun("job-3", "desktop", ("one", "two")),))
        self.assertEqual([(run.job, run.manifest, run.app_directory, run.command, run.packages)
                          for run in declared.cargo_runs],
                         [("job-4", "apps/a/Cargo.toml", None, "fmt", ("a",)), ("job-7", None, "apps/a", "build", ())])
        self.assertEqual(declared.runtime_builds, ("job-5",))
        self.assertEqual(declared.osv_runs, (test_job_coverage.OsvRun("job-6", "Cargo.toml"),))
        self.assertEqual(declared.app_probes, (test_job_coverage.AppProbe("job-7", "a"),))
        self.assertEqual(declared.component_builds, (test_job_coverage.ComponentBuild("job-8", "desktop"),))
        self.assertEqual(declared.x_server_builds, ("job-9",))
        self.assertEqual(declared.fault_publications, (test_job_coverage.FaultPublication("job-10", "job-10"),))


class HistoryCoverageTests(unittest.TestCase):

    def setUp(self) -> None:
        base_dir = temp_dir(self)
        repo = FixtureRepo(base_dir / "checkout", user_name="Test Jobs")
        self.root = repo.root
        write_job_definitions(self.root, [
            {"id": "py-a", "kind": "tests", "description": "Runs test_a.",
             "command": "python3 -B scripts/checkpoint_unittest.py --start-directory tests/vm --pattern test_a.py"},
            {"id": "vm-rendering", "kind": "vm", "description": "Boots a VKMS guest.",
             "command": "./scripts/run-vm-layer.sh --mode vkms --case rendering"},
        ])
        self.first = repo.commit("first", allow_empty=False)
        repo.commit("second")
        self.history = base_dir / "history"
        (self.history / "sets").mkdir(parents=True)
        (self.history / "chunks").mkdir()

    def record_run(self, name: str, commit: str, ended: int, identities: list[str], **fields) -> None:
        chunk = f"{name:0>64}"[-64:]
        atomic_file.write_text(self.history / "chunks" / f"{chunk}.txt", "\n".join(identities) + "\n")
        atomic_file.write_text(self.history / "sets" / f"{chunk}.txt", chunk + "\n")
        record = {"schema": 1, "record": "run", "run": name, "commit": commit, "route": "full",
                  "verdict": "passed", "observation": "complete", "executed_set": chunk,
                  "ended_unix_ms": ended, **fields}
        with (self.history / "2026-09.jsonl").open("a") as stream:
            stream.write(json.dumps(record) + "\n")

    def test_the_newest_clean_full_run_head_contains_is_the_reference(self) -> None:
        import check_history

        self.record_run("chat:old", self.first, 1, ["harness:test_a.A.old"])
        self.record_run("chat:partial", self.first, 3, ["harness:test_a.A.partial"], observation="partial")
        self.record_run("chat:elsewhere", "0" * 40, 4, ["harness:test_a.A.elsewhere"])
        self.record_run("chat:newest", self.first, 2, ["harness:test_a.A.newest"])
        run, executed = check_history.newest_clean_full_run(self.root, self.history)
        self.assertEqual(run["run"], "chat:newest")
        self.assertEqual(executed, frozenset({"harness:test_a.A.newest"}))

    def test_a_full_repository_run_is_the_reference_and_a_job_gate_is_not(self) -> None:
        import check_history

        # A Full Repository run records its scope and no route; so does a job
        # gate, which ran only what was pending.
        self.record_run("chat:complete-route", self.first, 1, ["harness:test_a.A.old"])
        self.record_run("chat:full-repository", self.first, 2, ["harness:test_a.A.full"],
                        route=None, scope="full")
        self.record_run("chat:job-gate", self.first, 3, ["harness:test_a.A.pending"],
                        route=None, scope="jobs")
        run, executed = check_history.newest_clean_full_run(self.root, self.history)
        self.assertEqual(run["run"], "chat:full-repository")
        self.assertEqual(executed, frozenset({"harness:test_a.A.full"}))
        self.assertTrue(check_history.ran_every_check({"route": "full"}))
        self.assertTrue(check_history.ran_every_check({"scope": "full"}))
        self.assertFalse(check_history.ran_every_check({"scope": "jobs"}))
        self.assertFalse(check_history.ran_every_check({"route": "apps"}))

    def test_an_identity_no_job_runs_is_listed(self) -> None:
        executed = frozenset({"harness:test_a.A.b", "harness:test_other.C.d", "vm:vkms/rendering",
                              "vm:full/shutdown"})
        registry = {"vkms": (DeclaredCase("rendering", "acceptance"),), "full": (DeclaredCase("shutdown", "acceptance"),)}
        missing, problems = test_job_coverage.uncovered(self.root, executed, build=False,
                                                        report=lambda line: None, registry=registry)
        self.assertEqual(problems, [])
        self.assertEqual(missing, ["harness:test_other.C.d", "vm:full/shutdown"])
        lines = test_job_coverage.coverage_report(executed, missing, problems)
        self.assertIn("2 executed check identities are covered by no job:", lines)
        self.assertIn("  harness       1 of      2 covered", lines)


class SelectedLocalDependencyTests(unittest.TestCase):
    """The same committed feature facts serve coverage and shared enumeration."""

    def test_a_legacy_facade_manifest_feature_change_makes_shared_tests_pending(self) -> None:
        from pool_host_stand_in import OfflineSDScheduler, fixture_host_requirements
        repo = FixtureRepo(
            temp_dir(self), branch=None, user_name="Fixture", user_email="fixture@example.invalid",
            files={
                "TestJobDefinitions.json": {"jobs": [job("tests-extension", "tests", "true")],
                                            "groups": {}, "hub_files": []},
                "tjm.json": {"TestJobDefinitions.json": {"jobs": []}},
                "config/host-requirements.json": fixture_host_requirements(),
                "config/tjm.json": {"host-requirements.json": {"jobs": []}},
                "apps/demo/Cargo.toml": '[dependencies]\nfacade = { features = ["http"] }\n',
                "apps/demo/tjm.json": {"Cargo.toml": {"jobs": ["tests-extension"]}},
            },
        )
        base = repo.commit("fixture", allow_empty=False)
        repo.write("apps/demo/Cargo.toml", '[dependencies]\nfacade = { features = ["sign-in"] }\n')
        head = repo.commit("fixture", allow_empty=False)
        # SDScheduler, which alone selects, plans it with no proof store and no asset repository.
        plan = OfflineSDScheduler(None).run("plan", os.fspath(repo.root), "--base", base)
        self.assertEqual(plan["head"], head)
        self.assertEqual([item["id"] for item in plan["pending"]], ["tests-extension"])

    def test_optional_alias_defaults_weak_forwarding_and_declared_test_selection(self) -> None:
        documents = {
            "Cargo.toml": {"workspace": {"members": ["crates/tool"]}},
            "apps/demo/Cargo.toml": {"package": {"name": "demo"}, "dependencies": {
                "facade": {"registry": "seeddesk-app-api", "package": "shared",
                           "default-features": False, "features": ["network"]}}},
            "crates/apps/shared/Cargo.toml": {"package": {"name": "shared"}, "features": {
                "default": ["network"], "network": ["dep:extension"],
                "test-support": ["extension?/test-support"]}, "dependencies": {
                "extension": {"package": "tool", "path": "../../tool", "optional": True}}},
            "crates/tool/Cargo.toml": {"package": {"name": "tool"}},
        }
        root = temp_dir(self)
        init_git_repo(root, branch=None, user_name=None, user_email=None)
        write_files(root, {**{path: self.toml(doc) for path, doc in documents.items()},
                           "apps/demo/seeddesk-app.toml": ""})
        tree = test_job_model.WorkingTree(root)
        self.assertEqual(test_job_coverage.apps_reaching(tree, "tool"), ["demo"])
        import test_job_rust
        with mock.patch("test_job_rust.host_repositories", return_value=()):
            request = test_job_rust.shared_request(root, "tool-tests", "tool")
            self.assertEqual(request.document["apps"], [["demo", "apps/demo/Cargo.toml"]])
            self.assertEqual(request.document["selections"], [["demo", ["-p", "tool"]]])
            documents["apps/demo/Cargo.toml"]["dependencies"]["facade"]["features"] = ["test-support"]
            write_file(root / "apps/demo/Cargo.toml", self.toml(documents["apps/demo/Cargo.toml"]))
            self.assertEqual(test_job_coverage.apps_reaching(tree, "tool"), [])
            with self.assertRaisesRegex(test_job_rust.RustJobError, "no repository app"):
                test_job_rust.shared_request(root, "tool-tests", "tool")
            write_file(root / "apps/demo/TestJobDefinitions.json", json.dumps({
                "standard_jobs": {"unit": ["--features facade/network"]}}))
            tree = test_job_model.WorkingTree(root)
            self.assertEqual(test_job_coverage.apps_reaching(tree, "tool"), ["demo"])
            request = test_job_rust.shared_request(root, "tool-tests", "tool")
            self.assertEqual(request.document["selections"], [["demo", [
                "-p", "tool", "--features", "facade/network"]]])

    def test_shared_request_deduplicates_identical_package_features_and_keeps_distinct_variants(self) -> None:
        import test_job_rust
        documents = {
            "Cargo.toml": {"workspace": {"members": ["crates/shared-plain"]}},
            "crates/shared-plain/Cargo.toml": {"package": {"name": "shared-plain"}},
            "crates/apps/shared-feat/Cargo.toml": {
                "package": {"name": "shared-feat"},
                "features": {
                    "default": ["base"],
                    "base": [],
                    "extra": ["helper"],
                    "helper": [],
                    "test-support": [],
                },
            },
            "apps/alpha/Cargo.toml": {
                "package": {"name": "alpha"},
                "features": {"unrelated": []},
                "dependencies": {
                    "shared-plain": {"registry": "seeddesk-app-api", "version": "*"},
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*"},
                },
            },
            "apps/beta/Cargo.toml": {
                "package": {"name": "beta"},
                "dependencies": {
                    "shared-plain": {"registry": "seeddesk-app-api", "version": "*"},
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*"},
                },
            },
            "apps/gamma/Cargo.toml": {
                "package": {"name": "gamma"},
                "dependencies": {
                    "shared-plain": {"registry": "seeddesk-app-api", "version": "*"},
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*"},
                },
                "dev-dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*", "features": ["test-support"]},
                },
            },
            "apps/delta/Cargo.toml": {
                "package": {"name": "delta"},
                "dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*"},
                },
                "dev-dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*", "features": ["test-support"]},
                },
            },
            "apps/epsilon/Cargo.toml": {
                "package": {"name": "epsilon"},
                "dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*", "features": ["extra"]},
                },
            },
            "apps/zeta/Cargo.toml": {
                "package": {"name": "zeta"},
                "dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*", "features": ["extra", "helper"]},
                },
            },
            "apps/eta/Cargo.toml": {
                "package": {"name": "eta"},
                "features": {"extra-on": ["shared-feat/test-support", "shared-feat/extra"]},
                "dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*"},
                },
            },
            "apps/theta/Cargo.toml": {
                "package": {"name": "theta"},
                "dependencies": {
                    "shared-feat": {"registry": "seeddesk-app-api", "version": "*", "default-features": False},
                },
            },
        }
        root = temp_dir(self)
        init_git_repo(root, branch=None, user_name=None, user_email=None)
        files = {path: self.toml(doc) for path, doc in documents.items()}
        for app in ("alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"):
            files[f"apps/{app}/seeddesk-app.toml"] = ""
        # Unrelated app feature must not duplicate shared-plain; eta/extra-on
        # activates a distinct feature combination on shared-feat and must stay.
        files["apps/alpha/TestJobDefinitions.json"] = json.dumps({
            "standard_jobs": {"unit": ["--features unrelated"]},
        })
        files["apps/eta/TestJobDefinitions.json"] = json.dumps({
            "standard_jobs": {"unit": ["--features eta/extra-on"]},
        })
        write_files(root, files)
        with mock.patch("test_job_rust.host_repositories", return_value=()):
            plain = test_job_rust.shared_request(root, "plain-tests", "shared-plain")
            self.assertEqual(plain.document["apps"], [["alpha", "apps/alpha/Cargo.toml"]])
            self.assertEqual(plain.document["selections"], [["alpha", ["-p", "shared-plain"]]])

            featured = test_job_rust.shared_request(root, "feat-tests", "shared-feat")
            # 5 distinct effective feature sets: () -> theta (default-features = false); (base,
            # default) -> alpha (deduped with beta, eta default); (base, default, test-support) ->
            # delta (deduped with gamma; alphabetical);
            # (base, default, extra, helper) -> epsilon (deduped with zeta); (base, default, extra,
            # helper, test-support) -> eta (--features eta/extra-on).
            self.assertEqual(featured.document["selections"], [
                ["alpha", ["-p", "shared-feat"]],
                ["delta", ["-p", "shared-feat"]],
                ["epsilon", ["-p", "shared-feat"]],
                ["eta", ["-p", "shared-feat", "--features", "eta/extra-on"]],
                ["theta", ["-p", "shared-feat"]],
            ])
            self.assertEqual(featured.document["apps"], [
                ["alpha", "apps/alpha/Cargo.toml"],
                ["delta", "apps/delta/Cargo.toml"],
                ["epsilon", "apps/epsilon/Cargo.toml"],
                ["eta", "apps/eta/Cargo.toml"],
                ["theta", "apps/theta/Cargo.toml"],
            ])

    def test_shared_request_ignores_non_workspace_dev_deps_and_prefers_builtin_apps(self) -> None:
        import app_location
        import test_job_rust
        documents = {
            "Cargo.toml": {"workspace": {"members": ["crates/target-crate"]}},
            "crates/target-crate/Cargo.toml": {
                "package": {"name": "target-crate"},
                "features": {"test-support": [], "only-ext": []},
            },
            "crates/apps/facade/Cargo.toml": {
                "package": {"name": "facade"},
                "dependencies": {
                    "target-crate": {"path": "../../target-crate"},
                },
                "dev-dependencies": {
                    "target-crate": {"path": "../../target-crate", "features": ["test-support"]},
                },
            },
            "apps/beta/Cargo.toml": {
                "package": {"name": "beta"},
                "dependencies": {
                    "facade": {"registry": "seeddesk-app-api", "version": "*"},
                },
            },
            "apps/gamma/Cargo.toml": {
                "package": {"name": "gamma"},
                "dependencies": {
                    "facade": {"registry": "seeddesk-app-api", "version": "*"},
                },
                "dev-dependencies": {
                    "target-crate": {"registry": "seeddesk-app-api", "version": "*", "features": ["test-support"]},
                },
            },
        }
        base = temp_dir(self)
        root = base / "checkout"
        init_git_repo(root, branch=None, user_name=None, user_email=None)
        write_files(root, {
            **{path: self.toml(doc) for path, doc in documents.items()},
            "apps/beta/seeddesk-app.toml": "",
            "apps/gamma/seeddesk-app.toml": "",
        })
        ext_repo = base / "garden"
        init_git_repo(ext_repo, branch=None, user_name=None, user_email=None)
        write_files(ext_repo, {
            "aaa-ext/seeddesk-app.toml": "",
            "aaa-ext/Cargo.toml": self.toml({
                "package": {"name": "aaa-ext"},
                "dependencies": {"facade": {"registry": "seeddesk-app-api", "version": "*"}},
            }),
            "zzz-ext/seeddesk-app.toml": "",
            "zzz-ext/Cargo.toml": self.toml({
                "package": {"name": "zzz-ext"},
                "dependencies": {
                    "target-crate": {"registry": "seeddesk-app-api", "version": "*", "features": ["only-ext"]},
                },
            }),
        })
        (root / "app-repositories").mkdir()
        (root / "app-repositories/garden").symlink_to(ext_repo, target_is_directory=True)
        host_repos = (app_location.HostRepository("garden", ext_repo, None),)
        with mock.patch("test_job_model.host_repositories", return_value=host_repos), \
                mock.patch("test_job_rust.host_repositories", return_value=host_repos):
            request = test_job_rust.shared_request(root, "target-tests", "target-crate")
            # facade's dev-dependency on target-crate/test-support must not
            # leak into beta; built-in beta must beat external aaa-ext for ();
            # built-in gamma covers (test-support,); external zzz-ext is kept
            # because no built-in app activates (only-ext,).
            self.assertEqual(request.document["selections"], [
                ["beta", ["-p", "target-crate"]],
                ["gamma", ["-p", "target-crate"]],
                ["zzz-ext", ["-p", "target-crate"]],
            ])
            self.assertEqual(request.document["apps"], [
                ["beta", "apps/beta/Cargo.toml"],
                ["gamma", "apps/gamma/Cargo.toml"],
                ["zzz-ext", "app-repositories/garden/zzz-ext/Cargo.toml"],
            ])

    @staticmethod
    def toml(document: dict) -> str:
        lines = []
        for table, values in document.items():
            lines.append(f"[{table}]")
            for name, value in values.items():
                if isinstance(value, dict):
                    encoded = "{ " + ", ".join(f"{key} = {json.dumps(item)}" for key, item in value.items()) + " }"
                else:
                    encoded = json.dumps(value)
                lines.append(f"{name} = {encoded}")
        return "\n".join(lines) + "\n"
