"""The replaceable desktop generation has a one-way package boundary.

The broker, privileged controller and merge-manager daemon stay alive while a
preview replaces the desktop generation. Their packages therefore cannot
depend on the generation package. The Mutator, the core and the shared UI
package must not reach it either, or a desktop-only change would silently
change another lane's inputs. The desktop itself is built from
`crates/seeddesk-core`, the code every SeedDesk program shares, and reaches the
root package through no dependency table, `dev-dependencies` included: the root
package keeps the broker's compositor, DRM, session and Wayland backends, none
of which the desktop needs merely to compute policy and scene state, and a
desktop built from it would rebuild for every change only the broker needs.
"""

from gate_script_fixture import copy_gate_scripts

import json
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
import atomic_file
import rust_formatting

try:
    from test_mutator_package import (
        CORE_PACKAGE,
        package_dependents,
        packages_reached_from,
        root_package_routes,
    )
except ModuleNotFoundError:  # Direct module execution from the repository root.
    from tests.vm.test_mutator_package import (
        CORE_PACKAGE,
        package_dependents,
        packages_reached_from,
        root_package_routes,
    )


ROOT = Path(__file__).resolve().parents[2]
DESKTOP_PACKAGE = "crates/seeddesk-desktop"
OTHER_WORKSPACE_MANIFESTS = (
    "Cargo.toml",
    "crates/seeddesk-mutator/Cargo.toml",
    "crates/seeddesk-merge-manager/Cargo.toml",
    "crates/seeddesk-workflow/Cargo.toml",
    "crates/seeddesk-core/Cargo.toml",
    "crates/seeddesk-ui/Cargo.toml",
)


FAMILY_PATH = "crates/seeddesk-desktop/family.json"


def desktop_family_problems(root: Path) -> list[str]:
    document = json.loads((root / FAMILY_PATH).read_text(encoding="utf-8"))
    roles = document["packages"]
    directions = document["dependencies"]
    if document.get("schema") != 1 or set(roles) != set(directions):
        return ["Desktop family needs one explicit dependency role per package"]
    problems = []
    directories = {name: (root / "crates" / name).resolve() for name in roles}
    by_directory = {directory: name for name, directory in directories.items()}
    workspace = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["members"]
    declared = set()
    for member in workspace:
        manifest = root / member / "Cargo.toml"
        package = tomllib.loads(manifest.read_text()).get("package", {})
        role = package.get("metadata", {}).get("seeddesk", {}).get("desktop-role")
        if role is not None:
            name = package.get("name")
            declared.add(name)
            if roles.get(name) != role or directories.get(name) != manifest.parent.resolve():
                problems.append(f"{member}: Desktop role is absent or inconsistent in family.json")
    if declared != set(roles):
        problems.append("Desktop family and workspace package roles differ")
    for name in roles:
        allowed = set()
        pending = list(directions[name])
        while pending:
            child = pending.pop()
            if child not in roles:
                problems.append(f"{name}: unknown Desktop dependency role {child}")
                continue
            if child in allowed:
                continue
            allowed.add(child)
            pending.extend(directions[child])
        if name in allowed:
            problems.append(f"{name}: declared Desktop directions contain a cycle")
        reached = packages_reached_from(directories[name] / "Cargo.toml")
        for directory in reached:
            other = by_directory.get(directory)
            if other is not None and other not in allowed:
                problems.append(f"{name} reaches prohibited Desktop owner {other}")
            if directory == root.resolve() or directory in {
                    (root / "crates" / forbidden).resolve() for forbidden in (
                        *rust_formatting.MUTATOR_PACKAGES, "seeddesk-merge-manager", "seeddesk-workflow")}                     or (root / "crates/apps").resolve() in directory.parents                     or (root / "root").resolve() in directory.parents:
                problems.append(f"{name} reaches a broker, workflow, privileged or app-only owner")
    # Membership alone is permitted; every other root package's actual graph
    # must remain independent of replaceable generation/helper implementations.
    for member in [".", *workspace]:
        manifest = root / member / "Cargo.toml"
        if manifest.parent.resolve() in by_directory:
            continue
        if packages_reached_from(manifest) & set(by_directory):
            problems.append(f"{member} reaches replaceable Desktop family code")
    return problems


class DesktopPackageTests(unittest.TestCase):
    def test_every_extracted_library_preserves_the_directed_family_boundary(self) -> None:
        self.assertEqual(desktop_family_problems(ROOT), [])

    def test_no_other_root_workspace_package_depends_on_the_desktop(self) -> None:
        desktop = (ROOT / DESKTOP_PACKAGE).resolve()
        for relative in OTHER_WORKSPACE_MANIFESTS:
            manifest = ROOT / relative
            with self.subTest(manifest=relative):
                reached = packages_reached_from(manifest)
                self.assertFalse(
                    any(path == desktop or desktop in path.parents for path in reached),
                    f"{relative} depends on the replaceable desktop generation",
                )

    def test_the_root_package_does_not_reach_the_desktop(self) -> None:
        self.assertEqual(package_dependents(ROOT, DESKTOP_PACKAGE), set())

    def test_no_source_reaches_across_the_desktop_boundary_by_path(self) -> None:
        """
        Checks `cross_package_path_check` for `#[path]` / `include!` edges across the desktop
        boundary, which bypass manifest dependencies.
        Guards against regressions like broker VM probes directly including the desktop's D-Bus
        module.
        """
        import cross_package_path_check as check

        manifests = {path: b"[package]\n" for path in ("Cargo.toml", f"{DESKTOP_PACKAGE}/Cargo.toml")}
        for path, source in (
                ("tests/vm/probe.rs", '#[path = "../../crates/seeddesk-desktop/src/dbus.rs"]\nmod dbus;\n'),
                (f"{DESKTOP_PACKAGE}/src/main.rs", '#[path = "../../../src/compositor/mod.rs"]\nmod broker;\n'),
                (f"{DESKTOP_PACKAGE}/src/main.rs", 'include!("../../../src/lib.rs");\n')):
            with self.subTest(path=path, source=source):
                found = check.tree_findings({**manifests, path: source.encode()})
                self.assertEqual(len(found), 1, found)
        desktop = DESKTOP_PACKAGE.rstrip("/") + "/"
        crossing = [finding for path, finding, _rule in check.working_tree_findings(ROOT)
                    if path.startswith(desktop) or desktop in finding]
        self.assertEqual(crossing, [])

    def test_the_desktop_is_built_from_the_core_and_not_the_mutator(self) -> None:
        """The edge that does exist, so an empty answer below cannot mean the
        desktop simply stopped knowing about the code it shares."""

        reached = packages_reached_from(ROOT / DESKTOP_PACKAGE / "Cargo.toml")
        self.assertIn((ROOT / CORE_PACKAGE).resolve(), reached)
        self.assertNotIn(
            (ROOT / "crates/seeddesk-mutator").resolve(),
            reached,
            "the two independently replaceable packages must not reach each other",
        )

    def test_the_desktop_reaches_no_root_package(self) -> None:
        routes = root_package_routes(ROOT, DESKTOP_PACKAGE)
        self.assertEqual(
            routes,
            set(),
            "the desktop worker is built from the core, never from the root"
            " package that holds the broker's hardware-owning stack, in any"
            " dependency table: " + ", ".join(sorted(routes)),
        )

    def test_the_desktop_production_selection_requests_no_core_feature(self) -> None:
        manifest = ROOT / DESKTOP_PACKAGE / "Cargo.toml"
        document = tomllib.loads(
            manifest.read_text(encoding="utf-8")
        )
        core = tomllib.loads(
            (ROOT / CORE_PACKAGE / "Cargo.toml").read_text(encoding="utf-8")
        )
        dependency = document["dependencies"]["seeddesk-core"]
        requested = list(dependency.get("features", []))
        if dependency.get("default-features", True):
            requested += core.get("features", {}).get("default", [])
        self.assertEqual(
            requested,
            [],
            "every core feature is test-only, and the release build refuses a"
            " production executable carrying one",
        )
        self.assertEqual(
            document["features"].get("default"),
            [],
            "a desktop default feature could forward a core test-only feature"
            " into the production desktop",
        )
        self.assertNotIn(
            "native",
            core.get("features", {}),
            "the core has one production configuration; a native one would let"
            " the desktop worker link the broker's hardware-owning stack",
        )

    def test_the_desktop_owns_the_generation_and_its_launch_helper(self) -> None:
        manifest = tomllib.loads(
            (ROOT / DESKTOP_PACKAGE / "Cargo.toml").read_text(encoding="utf-8")
        )
        targets = manifest.get("bin", [])
        self.assertEqual(
            targets,
            [
                {"name": "seeddesk-desktop", "path": "src/main.rs"},
                {
                    "name": "seeddesk-session-bus-holder",
                    "path": "src/session_bus_holder.rs",
                    "test": False,
                },
            ],
        )
        self.assertTrue((ROOT / DESKTOP_PACKAGE / "src/main.rs").is_file())
        self.assertTrue(
            (ROOT / DESKTOP_PACKAGE / "src/session_bus_holder.rs").is_file()
        )

    def test_desktop_cargo_commands_have_no_whole_lane_deadline(self) -> None:
        lane = (ROOT / "scripts/desktop-lane.sh").read_text(encoding="utf-8")
        self.assertNotIn("/usr/bin/timeout", lane)
        self.assertNotIn("DESKTOP_TEST_TIMEOUT", lane)

    def test_the_desktop_test_phase_preserves_its_actual_failure(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            scripts = root / "scripts"
            scripts.mkdir()
            copy_gate_scripts(root, "desktop-lane.sh", stand_ins=("cargo.sh",))
            lists = root / "crates/seeddesk-desktop/test-lists"
            lists.mkdir(parents=True)
            atomic_file.write_text(lists / "features.toml", "")
            lane = scripts / "desktop-lane.sh"
            cargo = scripts / "cargo.sh"
            atomic_file.write_text(cargo,
                "#!/bin/sh\n"
                'for argument in "$@"; do\n'
                '    [ "$argument" != test ] || { echo "fixture compiler failed" >&2; exit 19; }\n'
                "done\n"
                "exit 0\n",
                encoding="utf-8",
            )
            cargo.chmod(0o755)
            result = subprocess.run(
                [
                    str(lane),
                    "--check-only",
                    "--target-dir",
                    str(root / "target"),
                ],
                cwd=root,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
        self.assertEqual(result.returncode, 19, result.stdout + result.stderr)
        self.assertIn("fixture compiler failed", result.stdout + result.stderr)


class DesktopFamilyBoundaryTests(unittest.TestCase):
    def fixture(self, root: Path, edge: str = "") -> None:
        names = ["seeddesk-desktop", "seeddesk-shell-paint", "seeddesk-core"]
        atomic_file.write_text(root / "Cargo.toml", '[package]\nname = "seeddesk"\nversion = "0.1.0"\n'
                               '[workspace]\nmembers = ' + json.dumps(["crates/" + n for n in names]) + '\n')
        roles = {"seeddesk-desktop": "runtime", "seeddesk-shell-paint": "domain"}
        for name in names:
            directory = root / "crates" / name
            directory.mkdir(parents=True)
            body = '[package]\nname = ' + json.dumps(name) + '\nversion = "0.1.0"\n'
            if name in roles:
                body += '[package.metadata.seeddesk]\ndesktop-role = ' + json.dumps(roles[name]) + '\n'
            if name == "seeddesk-desktop":
                body += '[dependencies]\nseeddesk-shell-paint = { path = "../seeddesk-shell-paint" }\n'
            if name == "seeddesk-shell-paint":
                body += edge or '[dependencies]\nseeddesk-core = { path = "../seeddesk-core" }\n'
            atomic_file.write_text(directory / "Cargo.toml", body)
        atomic_file.write_text(root / FAMILY_PATH, json.dumps({"schema": 1, "packages": roles,
                               "dependencies": {"seeddesk-desktop": ["seeddesk-shell-paint"],
                                                "seeddesk-shell-paint": []}}))

    def test_shared_lower_dependency_and_workspace_membership_remain_permitted(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.fixture(root)
            self.assertEqual(desktop_family_problems(root), [])

    def test_alias_build_dev_and_target_routes_cannot_import_the_host(self) -> None:
        for table in ('dependencies', 'build-dependencies', 'dev-dependencies',
                      'target.\'cfg(unix)\'.dev-dependencies'):
            with self.subTest(table=table), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                self.fixture(root, '[' + table + ']\nalias = { package = "seeddesk-desktop", '
                             'path = "../seeddesk-desktop" }\n')
                self.assertTrue(any("prohibited Desktop owner" in problem
                                    for problem in desktop_family_problems(root)))
