"""
Standing programs (broker, controller, merge-manager) must never depend on Mutator—even via
dev-dependencies, which Cargo allows across a cycle—and Mutator must never reach the root package
(which would link compositor/Smithay/DRM backends).
Both share only crates/seeddesk-core (`root_package_routes` and `test_desktop_package.py` check the
reverse); root workspace membership is deliberate and unwalked.
"""

from collections.abc import Iterator
from pathlib import Path
import subprocess
import sys
import tomllib
import unittest
import rust_formatting

_TESTS_VM = str(Path(__file__).resolve().parent)
if _TESTS_VM not in sys.path:
    sys.path.insert(0, _TESTS_VM)
from gate_script_fixture import copy_gate_scripts  # noqa: E402
from repo_test_support import read_jsonl, temp_dir, write_file, write_files, write_script  # noqa: E402


ROOT = Path(__file__).resolve().parents[2]
MUTATOR_PACKAGE = "crates/seeddesk-mutator"
CORE_PACKAGE = "crates/seeddesk-core"
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
# All allowed source roots for the three preview-surviving programs; moving one elsewhere must fail
# this proof instead of quietly narrowing coverage.
STANDING_SOURCES = (
    ("src/bin/seeddesk.rs",),
    ("src/bin/seeddeskctl.rs",),
    ("crates/seeddesk-merge-manager/src/main.rs",),
)


def _inherited_dependencies(manifest: Path, document: dict) -> tuple[Path, dict]:
    """Find the workspace directory and `[workspace.dependencies]` for `manifest` as Cargo does:
    `package.workspace` if named, else the nearest ancestor manifest declaring a workspace.
    """

    package = document.get("package")
    named = package.get("workspace") if isinstance(package, dict) else None
    directory = manifest.parent.resolve()
    candidates = (
        [(directory / named).resolve()]
        if isinstance(named, str)
        else [directory, *directory.parents]
    )
    for candidate in candidates:
        if not (candidate / "Cargo.toml").is_file():
            continue
        workspace = tomllib.loads(
            (candidate / "Cargo.toml").read_text(encoding="utf-8")
        ).get("workspace")
        if isinstance(workspace, dict):
            dependencies = workspace.get("dependencies")
            return candidate, dependencies if isinstance(dependencies, dict) else {}
    return directory, {}


def _dependency_entries(manifest: Path) -> Iterator[tuple[str, str, Path, object]]:
    """Yield every dependency entry of `manifest` with `workspace = true` resolved; workspace
    membership is deliberately omitted because only build edges matter, not sibling members.
    """

    document = tomllib.loads(manifest.read_text(encoding="utf-8"))
    tables: list[tuple[str, object]] = [
        (name, document.get(name)) for name in DEPENDENCY_TABLES
    ]
    targets = document.get("target")
    if isinstance(targets, dict):
        for platform, target in targets.items():
            if isinstance(target, dict):
                tables.extend(
                    (f"target.{platform}.{name}", target.get(name))
                    for name in DEPENDENCY_TABLES
                )
    # A patch replaces a package everything in the workspace compiles, so it is
    # an edge out of this manifest like any other.
    patches = document.get("patch")
    if isinstance(patches, dict):
        tables.extend(
            (f"patch.{registry}", table) for registry, table in patches.items()
        )
    workspace = document.get("workspace")
    if isinstance(workspace, dict):
        # A member inherits these with `workspace = true`, so the workspace
        # table naming a path is every member reaching it.
        tables.append(("workspace.dependencies", workspace.get("dependencies")))
    inherited: tuple[Path, dict] | None = None
    for table_name, table in tables:
        if not isinstance(table, dict):
            continue
        for name, specification in table.items():
            if (
                isinstance(specification, dict)
                and specification.get("workspace") is True
            ):
                # The inherited entry's `path` and `package` are the workspace's,
                # relative to the workspace's own directory.
                if inherited is None:
                    inherited = _inherited_dependencies(manifest, document)
                workspace_directory, declared = inherited
                found = declared.get(name)
                entry = found if isinstance(found, dict) else {}
                yield table_name, name, workspace_directory, {**entry, **specification}
            else:
                yield table_name, name, manifest.parent, specification


def _dependencies_of(manifest: Path) -> set[Path]:

    return {
        (directory / specification["path"]).resolve()
        for _, _, directory, specification in _dependency_entries(manifest)
        if isinstance(specification, dict)
        and isinstance(specification.get("path"), str)
    }


def packages_reached_from(manifest: Path) -> set[Path]:

    frontier = [manifest.resolve()]
    reached: set[Path] = set()
    while frontier:
        current = frontier.pop()
        if not current.is_file():
            continue
        for package in _dependencies_of(current):
            if package in reached:
                continue
            reached.add(package)
            frontier.append(package / "Cargo.toml")
    return reached


def standing_source(root: Path, places: tuple[str, ...]) -> str:

    present = [place for place in places if (root / place).is_file()]
    if len(present) != 1:
        raise LookupError(
            f"expected the standing program at exactly one of {', '.join(places)};"
            f" found {', '.join(present) or 'none'}"
        )
    return present[0]


def _package_manifest(root: Path, source: str) -> Path:

    root = root.resolve()
    directory = (root / source).parent.resolve()
    while directory != root and root in directory.parents:
        if (directory / "Cargo.toml").is_file():
            return directory / "Cargo.toml"
        directory = directory.parent
    return root / "Cargo.toml"


def standing_manifests(root: Path) -> set[Path]:
    """Manifests of the root package and any standalone standing-program package; manifest-only
    fixtures lacking program binaries fall back to the root package.
    """

    manifests = {root.resolve() / "Cargo.toml"}
    for places in STANDING_SOURCES:
        for place in places:
            if (root / place).is_file():
                manifests.add(_package_manifest(root, place))
    return manifests


def package_dependents(root: Path, package: str) -> set[Path]:

    target = (root.resolve() / package).resolve()
    return {
        reached
        for manifest in standing_manifests(root)
        for reached in packages_reached_from(manifest)
        if reached == target or target in reached.parents
    }


def mutator_dependents(root: Path, package: str = MUTATOR_PACKAGE) -> set[Path]:

    return package_dependents(root, package)


def root_package_routes(root: Path, package: str) -> set[str]:
    """
    Return `<manifest> [<table>] <name>` routes where `package` or any transitive dep names the root
    package (by path, name, `package=`, or `workspace=true`, across all tables).
    Intentionally stricter than Cargo by also walking dependencies' `dev-dependencies`, matching the
    reverse proof's walk.
    """

    top = root.resolve()
    document = tomllib.loads((top / "Cargo.toml").read_text(encoding="utf-8"))
    declared = document.get("package")
    root_name = declared.get("name") if isinstance(declared, dict) else None
    manifest = (top / package / "Cargo.toml").resolve()
    manifests = [manifest] + sorted(
        reached / "Cargo.toml"
        for reached in packages_reached_from(manifest)
        # Reaching the root is reported where a manifest names it.
        if reached != top
    )
    routes: set[str] = set()
    for current in manifests:
        if not current.is_file():
            continue
        shown = current.relative_to(top) if top in current.parents else current
        for table, name, directory, specification in _dependency_entries(current):
            fields = specification if isinstance(specification, dict) else {}
            path = fields.get("path")
            if (
                isinstance(path, str) and (directory / path).resolve() == top
            ) or fields.get("package", name) == root_name:
                routes.add(f"{shown} [{table}] {name}")
    return routes


class MutatorPackageTests(unittest.TestCase):
    ROOT_HEADER = '[package]\nname = "seeddesk"\nversion = "0.1.0"\n'

    def test_cargo_lane_requests_bounded_workers_only_for_its_main_suite(self) -> None:
        root = temp_dir(self)
        scripts = root / "scripts"
        scripts.mkdir()
        copy_gate_scripts(root, "mutator-lane.sh", stand_ins=("cargo.sh",))
        write_script(
            scripts / "cargo.sh",
            "#!/usr/bin/python3\n"
            "import json, sys\n"
            "with open('commands.jsonl', 'a') as output:\n"
            "    output.write(json.dumps(sys.argv[1:]) + '\\n')\n",
        )
        for mode in ("checks", "release"):
            with self.subTest(mode=mode):
                log = root / "commands.jsonl"
                log.unlink(missing_ok=True)
                arguments = ["--target-dir", str(root / "target")]
                if mode == "checks":
                    arguments += ["--check-only"]
                else:
                    arguments += ["--build-id", "fixture", "--build-only"]
                subprocess.run(
                    ["/bin/sh", str(scripts / "mutator-lane.sh"), *arguments],
                    check=True, capture_output=True, timeout=30,
                )
                commands = read_jsonl(log)
                tests = [args for args in commands if "test" in args and "--all-features" in args]
                if mode == "release":
                    self.assertEqual(tests, [])
                else:
                    self.assertEqual(len(tests), 1)
                    # The request belongs to native test admission, never
                    # to compilation or the feature-off selection. It must
                    # not override libtest's leased thread count directly.
                    position = tests[0].index("--native-test-workers")
                    self.assertEqual(tests[0][position + 1], "4")
                    self.assertEqual(
                        [args for args in commands if "--native-test-workers" in args],
                        tests,
                    )
                    self.assertNotIn(
                        "--", tests[0], "the lane passes libtest its own arguments"
                    )
                    self.assertFalse(
                        [
                            argument
                            for argument in tests[0]
                            if argument.startswith("--test-threads")
                        ],
                        "the lane overrides the wrapper's worker budget",
                    )

    def test_nothing_a_preview_leaves_standing_depends_on_the_mutator(self) -> None:
        for name in rust_formatting.MUTATOR_PACKAGES:
            package = f"crates/{name}"
            with self.subTest(package=package):
                reached = mutator_dependents(ROOT, package)
                self.assertEqual(
                    reached,
                    set(),
                    "the broker, controller and merge manager are"
                    " built from packages which must not depend on the Mutator"
                    " a preview replaces: "
                    + ", ".join(sorted(str(item) for item in reached)),
                )

    def test_extracted_mutator_libraries_never_reach_the_mutator_binary_or_desktop(
        self,
    ) -> None:
        """Extracted Mutator library crates stay strictly below `seeddesk-mutator`
        and independent of the desktop generation across every dependency table,
        dev-dependencies included."""

        mutator = (ROOT / MUTATOR_PACKAGE).resolve()
        desktop = (ROOT / "crates/seeddesk-desktop").resolve()
        for name in rust_formatting.MUTATOR_PACKAGES:
            manifest = ROOT / "crates" / name / "Cargo.toml"
            with self.subTest(package=name):
                reached = packages_reached_from(manifest)
                self.assertNotIn(
                    desktop,
                    reached,
                    f"{name} must not reach the replaceable desktop generation",
                )
                if name != "seeddesk-mutator":
                    self.assertNotIn(
                        mutator,
                        reached,
                        f"Mutator library {name} must not depend back on seeddesk-mutator",
                    )

    def test_the_standing_programs_are_where_this_proof_looks(self) -> None:
        for places in STANDING_SOURCES:
            with self.subTest(places=places):
                source = standing_source(ROOT, places)
                self.assertIn(
                    _package_manifest(ROOT, source),
                    standing_manifests(ROOT),
                    f"{source} is built in a package this proof does not walk",
                )

    def test_the_mutator_is_built_from_the_core_the_standing_programs_share(
        self,
    ) -> None:
        """The edges that do exist, so an empty answer above or below cannot
        mean the Mutator simply stopped knowing about the standing side: it is
        built from the core every standing program is built from too."""

        core = (ROOT / CORE_PACKAGE).resolve()
        self.assertIn(
            core, packages_reached_from(ROOT / MUTATOR_PACKAGE / "Cargo.toml")
        )
        for manifest in standing_manifests(ROOT):
            with self.subTest(manifest=str(manifest.relative_to(ROOT.resolve()))):
                self.assertIn(core, packages_reached_from(manifest))

    def test_the_mutator_reaches_no_root_package(self) -> None:
        for name in rust_formatting.MUTATOR_PACKAGES:
            package = f"crates/{name}"
            with self.subTest(package=package):
                routes = root_package_routes(ROOT, package)
                self.assertEqual(
                    routes,
                    set(),
                    "the Mutator is built from the core, never from the root package"
                    " that holds the broker's native side, in any dependency table: "
                    + ", ".join(sorted(routes)),
                )

    def fixture(self, root_manifest: str, mutator_dependencies: str = "") -> Path:

        root = temp_dir(self)
        for crate in ("seeddesk-ui", "seeddesk-core", "seeddesk-mutator"):
            (root / "crates" / crate / "src").mkdir(parents=True)
        write_files(root, {
            "Cargo.toml": root_manifest,
            "crates/seeddesk-ui/Cargo.toml": '[package]\nname = "seeddesk-ui"\nversion = "0.1.0"\n',
            "crates/seeddesk-core/Cargo.toml": '[package]\nname = "seeddesk-core"\nversion = "0.1.0"\n',
            "crates/seeddesk-mutator/Cargo.toml": (
                '[package]\nname = "seeddesk-mutator"\nversion = "0.1.0"\n'
                "[dependencies]\n"
                'seeddesk-core = { path = "../seeddesk-core" }\n' + mutator_dependencies
            ),
        })
        return root

    def _assert_mutator_dependent(self, extra_manifest: str) -> None:
        root = self.fixture(self.ROOT_HEADER + extra_manifest)
        self.assertEqual(mutator_dependents(root), {(root / MUTATOR_PACKAGE).resolve()})

    def test_membership_alone_is_not_a_dependency(self) -> None:
        root = self.fixture(
            self.ROOT_HEADER
            + "[workspace]\n"
            + 'members = ["crates/seeddesk-mutator", "crates/seeddesk-ui"]\n'
            + "[dependencies]\n"
            + 'seeddesk-ui = { path = "crates/seeddesk-ui" }\n'
        )
        self.assertEqual(mutator_dependents(root), set())

    def test_a_direct_dependency_is_caught(self) -> None:
        self._assert_mutator_dependent(
            '[dependencies]\nseeddesk-mutator = { path = "crates/seeddesk-mutator" }\n'
        )

    def test_a_dependency_through_another_crate_is_caught(self) -> None:
        root = self.fixture(
            self.ROOT_HEADER
            + '[dependencies]\nseeddesk-ui = { path = "crates/seeddesk-ui" }\n'
        )
        write_file(
            root / "crates/seeddesk-ui/Cargo.toml",
            '[package]\nname = "seeddesk-ui"\nversion = "0.1.0"\n'
            "[dependencies]\n"
            'seeddesk-mutator = { path = "../seeddesk-mutator" }\n',
        )
        self.assertEqual(mutator_dependents(root), {(root / MUTATOR_PACKAGE).resolve()})

    def test_the_cycle_cargo_permits_is_caught(self) -> None:
        """A dev-dependency back onto the Mutator is the one edge the resolver
        accepts, which is the whole reason this proof exists."""

        for table in ["dev-dependencies", "build-dependencies"]:
            with self.subTest(table=table):
                self._assert_mutator_dependent(
                    f'[{table}]\nseeddesk-mutator = {{ path = "crates/seeddesk-mutator" }}\n'
                )

    def test_a_platform_specific_dependency_is_caught(self) -> None:
        self._assert_mutator_dependent(
            '[target."cfg(unix)".dependencies]\n'
            'seeddesk-mutator = { path = "crates/seeddesk-mutator" }\n'
        )

    def test_a_patched_dependency_is_caught(self) -> None:
        self._assert_mutator_dependent(
            '[patch.crates-io]\nmutator = { path = "crates/seeddesk-mutator" }\n'
        )

    def test_an_inherited_workspace_dependency_is_caught(self) -> None:
        self._assert_mutator_dependent(
            '[workspace.dependencies]\n'
            'seeddesk-mutator = { path = "crates/seeddesk-mutator" }\n'
        )

    def daemon_package(self, root: Path, dependencies: str) -> Path:

        daemon = STANDING_SOURCES[2][0]
        write_file(root / daemon, "fn main() {}\n")
        manifest = (root / daemon).parent.parent / "Cargo.toml"
        write_file(
            manifest,
            '[package]\nname = "seeddesk-merge-manager"\nversion = "0.1.0"\n'
            "[dependencies]\n"
            'seeddesk-core = { path = "../seeddesk-core" }\n' + dependencies,
        )
        return manifest

    def test_a_daemon_in_its_own_package_is_held_to_the_same_rule(self) -> None:
        root = self.fixture(self.ROOT_HEADER)
        manifest = self.daemon_package(root, "")
        self.assertIn(manifest.resolve(), standing_manifests(root))
        self.assertEqual(mutator_dependents(root), set())
        for table in ["dependencies", "dev-dependencies"]:
            with self.subTest(table=table):
                root = self.fixture(self.ROOT_HEADER)
                self.daemon_package(
                    root,
                    f"[{table}.seeddesk-mutator]\n"
                    'path = "../seeddesk-mutator"\n',
                )
                self.assertEqual(
                    mutator_dependents(root),
                    {(root / MUTATOR_PACKAGE).resolve()},
                )

    def test_a_standing_program_is_found_in_exactly_one_place(self) -> None:
        places = ("src/bin/elsewhere.rs", *STANDING_SOURCES[2])
        root = self.fixture(self.ROOT_HEADER)
        with self.assertRaisesRegex(LookupError, "found none"):
            standing_source(root, places)
        self.daemon_package(root, "")
        self.assertEqual(standing_source(root, places), places[1])
        write_file(root / places[0], "fn main() {}\n")
        with self.assertRaises(LookupError) as both:
            standing_source(root, places)
        self.assertIn(f"found {', '.join(places)}", str(both.exception))

    def test_a_mutator_built_from_the_core_names_no_root_package(self) -> None:
        """The control for the routes below: a root package that lists the
        Mutator as a member and is built from the same core is no route out of
        the Mutator."""

        root = self.fixture(
            self.ROOT_HEADER
            + "[workspace]\n"
            + 'members = ["crates/seeddesk-mutator", "crates/seeddesk-core"]\n'
            + "[dependencies]\n"
            + 'seeddesk-core = { path = "crates/seeddesk-core" }\n'
        )
        self.assertIn(
            (root / CORE_PACKAGE).resolve(),
            packages_reached_from(root / MUTATOR_PACKAGE / "Cargo.toml"),
        )
        self.assertEqual(root_package_routes(root, MUTATOR_PACKAGE), set())

    def test_a_route_to_the_root_package_is_caught(self) -> None:

        plain = self.ROOT_HEADER
        inheriting = (
            plain + "[workspace]\n"
            'members = ["crates/seeddesk-mutator"]\n'
            "[workspace.dependencies]\n"
            'broker = { package = "seeddesk", path = "." }\n'
        )
        cases = (
            (
                "a dependency only the tests are built with",
                plain,
                '[dev-dependencies]\nseeddesk = { path = "../.." }\n',
                "[dev-dependencies] seeddesk",
            ),
            (
                "an ordinary dependency",
                plain,
                '[dependencies.seeddesk]\npath = "../.."\n',
                "[dependencies] seeddesk",
            ),
            (
                "a build dependency",
                plain,
                '[build-dependencies]\nseeddesk = { path = "../.." }\n',
                "[build-dependencies] seeddesk",
            ),
            (
                "a platform-specific dependency",
                plain,
                '[target."cfg(unix)".dev-dependencies]\n'
                'seeddesk = { path = "../.." }\n',
                "[target.cfg(unix).dev-dependencies] seeddesk",
            ),
            (
                "a renamed dependency",
                plain,
                '[dev-dependencies]\nbroker = { package = "seeddesk", path = "../.." }\n',
                "[dev-dependencies] broker",
            ),
            (
                "the root directory under another name and spelling",
                plain,
                '[dev-dependencies]\nbroker = { path = "../../crates/.." }\n',
                "[dev-dependencies] broker",
            ),
            (
                "the root package by name alone",
                plain,
                '[dev-dependencies]\nseeddesk = "0.1"\n',
                "[dev-dependencies] seeddesk",
            ),
            (
                "a renamed dependency inherited from the workspace",
                inheriting,
                "[dev-dependencies]\nbroker = { workspace = true }\n",
                "[dev-dependencies] broker",
            ),
        )
        for description, root_manifest, dependencies, route in cases:
            with self.subTest(description):
                root = self.fixture(root_manifest, dependencies)
                self.assertEqual(
                    root_package_routes(root, MUTATOR_PACKAGE),
                    {f"{MUTATOR_PACKAGE}/Cargo.toml {route}"},
                )

    def test_a_route_through_a_crate_the_mutator_is_built_from_is_caught(
        self,
    ) -> None:

        reaching_ui = (
            '[package]\nname = "seeddesk-ui"\nversion = "0.1.0"\n'
            "[dependencies]\n"
            'seeddesk = { path = "../.." }\n'
        )
        cases = (
            (
                "the core",
                "",
                CORE_PACKAGE,
                '[package]\nname = "seeddesk-core"\nversion = "0.1.0"\n'
                "[dependencies]\n"
                'broker = { package = "seeddesk", path = "../.." }\n',
                "[dependencies] broker",
            ),
            (
                "an ordinary dependency",
                '[dependencies.seeddesk-ui]\npath = "../seeddesk-ui"\n',
                "crates/seeddesk-ui",
                reaching_ui,
                "[dependencies] seeddesk",
            ),
            (
                "a dependency only the tests are built with",
                '[dev-dependencies]\nseeddesk-ui = { path = "../seeddesk-ui" }\n',
                "crates/seeddesk-ui",
                reaching_ui,
                "[dependencies] seeddesk",
            ),
        )
        for description, dependencies, crate, manifest, route in cases:
            with self.subTest(description):
                root = self.fixture(self.ROOT_HEADER, dependencies)
                write_file(root / crate / "Cargo.toml", manifest)
                self.assertEqual(
                    root_package_routes(root, MUTATOR_PACKAGE),
                    {f"{crate}/Cargo.toml {route}"},
                )
