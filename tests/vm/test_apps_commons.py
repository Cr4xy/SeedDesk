"""Nothing the complete gate builds may reach app-exclusive shared code.

`crates/apps/` is where crates that exist only for repository apps live, and a
change below it runs every app's own `make test-all` and nothing else. That is
only honest while no root-workspace package depends on such a crate: one that
did would be compiled, linted, and tested by a route which never builds the
root workspace at all, and a change to the crate could break the desktop
without the gate ever noticing.

This check is guaranteed to run whenever the invariant could be broken. Adding
that dependency means editing the root `Cargo.toml` and `Cargo.lock`, and both
are outside `apps/<id>/` and `crates/apps/`, so the change selects the complete
gate — which runs this file.

An app reaching the same crate is exactly what it is for. Apps declare their own
empty `[workspace]` and are not members of the root workspace, so they are never
part of the graph walked here.

Packages that draw nothing, and the GPU probe that draws one window, build on
the fine-grained crates below the toolkit rather than on the compatibility
facade: `LEAN_PACKAGES` names what each of them must never compile, read from
its own lockfile, which is the graph Cargo actually resolved for it, tests
included. Their lockfiles name this file's job, so a dependency change that
brings any of it back fails here.

The built-in apps that open a window build on those crates too, and only File
Explorer builds on the file browser: `WINDOW_APPS` names what each of the
others must never compile. Printing is an optional part of the documents crate,
so a lockfile holds it whenever documents is there; `PRINTING_APPS` are the
only apps whose manifests may switch it on or name it for their build.
"""

from pathlib import Path
import tempfile
import tomllib
import unittest
import atomic_file


ROOT = Path(__file__).resolve().parents[2]
APPS_COMMONS = "crates/apps"
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")

FACADE = frozenset({"seeddesk-app-commons", "seeddesk-app-toolkit"})
DRAWING = FACADE | frozenset({
    "seeddesk-app-window", "seeddesk-app-widgets", "seeddesk-app-drawing", "seeddesk-app-ui",
    "seeddesk-app-documents", "seeddesk-ui", "seeddesk-text", "seeddesk-printing",
    "x11rb", "smithay-client-toolkit", "wayland-client", "fontdue", "harfrust", "skrifa",
})
#: What the GPU probe's one window needs none of: the file browser, documents,
#: printing and sound.
BROWSER = FACADE | frozenset({
    "seeddesk-app-file-browser", "seeddesk-app-file-listing", "seeddesk-app-file-ops",
    "seeddesk-app-documents", "seeddesk-printing", "seeddesk-sound",
})
#: The one file browser and chooser, and the listings and file operations only
#: it builds on: File Explorer's alone.
FILE_BROWSER = frozenset({
    "seeddesk-app-file-browser", "seeddesk-app-file-listing", "seeddesk-app-file-ops",
})
#: What a window app that keeps no documents, prints nothing and plays no
#: sound must never compile.
PLAIN_WINDOW = FACADE | FILE_BROWSER | frozenset({
    "seeddesk-app-documents", "seeddesk-printing", "seeddesk-sound",
})
#: Each built-in window app but File Explorer, and what its graph must never
#: hold. Settings reaches the toolkit for its account page's UID-bound
#: profile client alone, which only the facade carries.
WINDOW_APPS = {
    "apps/calculator": FACADE | FILE_BROWSER | {"seeddesk-sound"},
    "apps/camera": PLAIN_WINDOW,
    "apps/hardware-inspector": PLAIN_WINDOW,
    "apps/notepad": FACADE | FILE_BROWSER | {"seeddesk-sound"},
    "apps/paint": FACADE | FILE_BROWSER | {"seeddesk-sound"},
    "apps/seedterm": PLAIN_WINDOW,
    "apps/settings": FILE_BROWSER | {"seeddesk-app-commons"},
    "apps/stopwatch": FACADE | FILE_BROWSER,
    "apps/task-manager": FACADE | FILE_BROWSER | {"seeddesk-sound"},
}
#: The apps that print, and so the only ones that switch on documents'
#: printing or name the print client for their build.
PRINTING_APPS = frozenset({"apps/notepad", "apps/paint", "apps/settings"})
#: Each lean package's directory and what its graph must never hold.
LEAN_PACKAGES = {
    "crates/apps/seeddesk-app-bluetooth": DRAWING,
    "crates/apps/seeddesk-app-network-manager": DRAWING,
    "crates/apps/seeddesk-app-obex": DRAWING,
    "crates/apps/seeddesk-app-services": DRAWING,
    "crates/apps/seeddesk-app-storage": DRAWING,
    "apps/dictation": DRAWING,
    "apps/text-from-picture": DRAWING,
    "apps/gpu-canary": BROWSER,
}


def _local_dependency_directories(directory: Path, table: object) -> set[Path]:

    if not isinstance(table, dict):
        return set()
    return {
        (directory / specification["path"]).resolve()
        for specification in table.values()
        if isinstance(specification, dict)
        and isinstance(specification.get("path"), str)
    }


def _declared_local_packages(manifest: Path) -> set[Path]:

    document = tomllib.loads(manifest.read_text(encoding="utf-8"))
    directory = manifest.parent
    packages: set[Path] = set()
    for name in DEPENDENCY_TABLES:
        packages |= _local_dependency_directories(directory, document.get(name))
    targets = document.get("target")
    if isinstance(targets, dict):
        for target in targets.values():
            if not isinstance(target, dict):
                continue
            for name in DEPENDENCY_TABLES:
                packages |= _local_dependency_directories(directory, target.get(name))
    # A patched dependency is built by this workspace like any other.
    patches = document.get("patch")
    if isinstance(patches, dict):
        for registry in patches.values():
            packages |= _local_dependency_directories(directory, registry)
    workspace = document.get("workspace")
    if isinstance(workspace, dict):
        for key in ("members", "default-members"):
            listed = workspace.get(key)
            if not isinstance(listed, list):
                continue
            for member in listed:
                if not isinstance(member, str):
                    continue
                packages |= {
                    member_manifest.parent.resolve()
                    for member_manifest in directory.glob(f"{member}/Cargo.toml")
                }
        # A member inherits these with `workspace = true`, so the workspace
        # table naming a path is the workspace reaching it.
        packages |= _local_dependency_directories(
            directory, workspace.get("dependencies")
        )
    return packages


def root_workspace_packages(root: Path) -> set[Path]:
    """Find every package built by the root workspace via transitive path dependencies, matching how
    Cargo infers members when none are listed.
    """

    frontier = [root.resolve() / "Cargo.toml"]
    packages: set[Path] = set()
    while frontier:
        manifest = frontier.pop()
        if manifest.parent in packages or not manifest.is_file():
            continue
        packages.add(manifest.parent)
        frontier.extend(
            package / "Cargo.toml" for package in _declared_local_packages(manifest)
        )
    return packages


def apps_commons_dependents(root: Path) -> set[Path]:

    commons = (root.resolve() / APPS_COMMONS).resolve()
    return {
        package
        for package in root_workspace_packages(root)
        if package == commons or commons in package.parents
    }


def _reached(edges: dict[str, set[str]], roots: set[str]) -> set[str]:

    reached, pending = set(), list(roots)
    while pending:
        name = pending.pop()
        if name not in reached:
            reached.add(name)
            pending.extend(edges.get(name, ()))
    return reached


def unwanted_packages(directory: Path, forbidden: frozenset[str]) -> set[str]:
    """
    Return forbidden packages in Cargo.lock, excluding ones reached only via dev-dependencies
    (unshipped test tools).
    Packages reached by builds or orphaned from any manifest dependency still count.
    """

    lock = tomllib.loads((directory / "Cargo.lock").read_text(encoding="utf-8"))
    packages = [package for package in lock.get("package", []) if isinstance(package, dict)]
    held = {package["name"] for package in packages}
    edges: dict[str, set[str]] = {}
    for package in packages:
        edges.setdefault(package["name"], set()).update(
            dependency.split(" ")[0] for dependency in package.get("dependencies", []))
    manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
    tables = [manifest] + list((manifest.get("target") or {}).values())
    built = {
        name
        for document in tables
        for table in ("dependencies", "build-dependencies")
        for name in (document.get(table) or {})
    }
    for_tests = {
        name for document in tables for name in (document.get("dev-dependencies") or {})
    } - built
    tested_only = _reached(edges, for_tests) - _reached(edges, built)
    return (held & forbidden) - tested_only


def builds_printing(directory: Path) -> bool:
    """Return whether any Cargo.toml under directory compiles printing into a build: naming the
    print client, enabling documents' printing feature, or depending on the facade (which always
    prints).
    """

    for manifest in sorted(directory.glob("**/Cargo.toml")):
        if "target" in manifest.relative_to(directory).parts:
            continue
        document = tomllib.loads(manifest.read_text(encoding="utf-8"))
        for table in ("dependencies", "build-dependencies"):
            for name, specification in (document.get(table) or {}).items():
                if name in {"seeddesk-printing", *FACADE}:
                    return True
                features = specification.get("features", []) if isinstance(specification, dict) else []
                if name == "seeddesk-app-documents" and "printing" in features:
                    return True
    return False


class LeanPackagesTests(unittest.TestCase):
    def test_lean_packages_build_on_none_of_what_they_do_without(self) -> None:
        for relative, forbidden in LEAN_PACKAGES.items():
            with self.subTest(package=relative):
                self.assertEqual(
                    unwanted_packages(ROOT / relative, forbidden),
                    set(),
                    f"{relative} builds on the fine-grained shared crates it uses; name those"
                    " directly instead of the facade, the toolkit or a crate that draws",
                )

    def test_window_apps_build_on_the_fine_crates_and_not_the_file_browser(self) -> None:
        for relative, forbidden in WINDOW_APPS.items():
            with self.subTest(app=relative):
                self.assertEqual(
                    unwanted_packages(ROOT / relative, forbidden),
                    set(),
                    f"{relative} names the fine-grained shared crates it uses; only File"
                    " Explorer builds on the file browser, its listings and its file operations",
                )

    def test_only_the_apps_that_print_build_the_print_client(self) -> None:
        for relative in WINDOW_APPS:
            with self.subTest(app=relative):
                self.assertEqual(
                    builds_printing(ROOT / relative),
                    relative in PRINTING_APPS,
                    f"{relative}: only {', '.join(sorted(PRINTING_APPS))} switch on"
                    " seeddesk-app-documents' printing feature or name seeddesk-printing",
                )

    PROBE_HEADER = '[package]\nname = "probe"\nversion = "0.1.0"\n'

    def test_printing_is_found_through_documents_its_name_or_the_facade(self) -> None:
        cases = {
            '[dependencies]\nseeddesk-app-documents = { version = "*" }\n': False,
            '[dependencies]\nseeddesk-app-documents = { version = "*", features = ["printing"] }\n': True,
            '[dependencies]\nseeddesk-printing = { version = "*" }\n': True,
            '[dependencies]\nseeddesk-app-toolkit = { version = "*" }\n': True,
            '[dev-dependencies]\nseeddesk-printing = { version = "*" }\n': False,
        }
        for table, prints in cases.items():
            with self.subTest(table=table), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                atomic_file.write_text(
                    directory / "Cargo.toml", self.PROBE_HEADER + table, encoding="utf-8",
                )
                self.assertEqual(builds_printing(directory), prints)

    def write_package(
        self, directory: Path, manifest: str, packages: list[str],
        dependencies: dict[str, list[str]] | None = None,
    ) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(directory / "Cargo.toml", manifest, encoding="utf-8")
        edges = dependencies or {}

        def entry(name: str) -> str:
            named = "".join(f'  "{dependency} 0.1.0",\n' for dependency in edges.get(name, []))
            return (f'[[package]]\nname = "{name}"\nversion = "0.1.0"\n'
                    + (f"dependencies = [\n{named}]\n" if named else ""))

        atomic_file.write_text(
            directory / "Cargo.lock",
            "version = 4\n" + "".join(entry(name) for name in packages),
            encoding="utf-8",
        )

    def _unwanted_in_probe(
        self, manifest_extra: str, packages: list[str], dependencies: dict[str, list[str]] | None = None,
    ) -> set[str]:
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.write_package(directory, self.PROBE_HEADER + manifest_extra, packages, dependencies)
            return unwanted_packages(directory, DRAWING)

    def test_a_facade_anywhere_in_the_resolved_graph_is_caught(self) -> None:
        self.assertEqual(
            self._unwanted_in_probe(
                '[dependencies]\nseeddesk-app-services = { version = "*", registry = "seeddesk-app-api" }\n',
                ["probe", "seeddesk-app-services", "seeddesk-app-toolkit", "x11rb"],
            ),
            {"seeddesk-app-toolkit", "x11rb"},
        )

    def test_a_tool_only_its_own_tests_name_is_allowed(self) -> None:
        self.assertEqual(
            self._unwanted_in_probe('[dev-dependencies]\nfontdue = "=0.9.4"\n', ["probe", "fontdue"]),
            set(),
        )

    def test_what_only_a_test_tool_is_built_on_is_allowed(self) -> None:
        self.assertEqual(
            self._unwanted_in_probe(
                '[dependencies]\nseeddesk-app-services = "*"\n[dev-dependencies]\nseeddesk-text = "*"\n',
                ["probe", "seeddesk-app-services", "seeddesk-text", "harfrust", "skrifa"],
                {"probe": ["seeddesk-app-services", "seeddesk-text"], "seeddesk-text": ["harfrust", "skrifa"]},
            ),
            set(),
        )

    def test_what_a_build_reaches_through_a_test_tool_too_is_caught(self) -> None:
        self.assertEqual(
            self._unwanted_in_probe(
                '[dependencies]\nseeddesk-app-services = "*"\n[dev-dependencies]\nseeddesk-text = "*"\n',
                ["probe", "seeddesk-app-services", "seeddesk-text", "harfrust", "skrifa"],
                {
                    "probe": ["seeddesk-app-services", "seeddesk-text"],
                    "seeddesk-app-services": ["harfrust"],
                    "seeddesk-text": ["harfrust", "skrifa"],
                },
            ),
            {"harfrust"},
        )

    def test_a_tool_its_build_names_too_is_caught(self) -> None:
        self.assertEqual(
            self._unwanted_in_probe(
                '[dependencies]\nfontdue = "=0.9.4"\n[dev-dependencies]\nfontdue = "=0.9.4"\n',
                ["probe", "fontdue"],
            ),
            {"fontdue"},
        )


class AppsCommonsTests(unittest.TestCase):
    def test_toolkit_has_no_path_back_to_network_facade_or_runtime_owners(self) -> None:
        toolkit = ROOT / "crates/apps/seeddesk-app-toolkit"
        frontier = [toolkit]
        reached = set()
        while frontier:
            directory = frontier.pop().resolve()
            if directory in reached:
                continue
            reached.add(directory)
            frontier.extend(_declared_local_packages(directory / "Cargo.toml") - reached)
        forbidden = {ROOT, *(ROOT / "crates" / name for name in (
            "seeddesk-desktop", "seeddesk-mutator")),
            *(ROOT / "crates/apps" / name for name in (
                "seeddesk-app-network", "seeddesk-app-commons"))}
        self.assertEqual(reached & {path.resolve() for path in forbidden}, set())

    def test_no_root_workspace_package_reaches_app_exclusive_shared_code(self) -> None:
        reached = apps_commons_dependents(ROOT)
        self.assertEqual(
            reached,
            set(),
            "no root-workspace package may build anything below crates/apps/, or a"
            " change there would make only the app jobs pending and leave it untested: "
            + ", ".join(sorted(str(package) for package in reached)),
        )

    def fixture(self, root_extra: str) -> Path:

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "crates/seeddesk-ui/src").mkdir(parents=True)
        (root / "crates/apps/seeddesk-app-files/src").mkdir(parents=True)
        (root / "apps/notepad/src").mkdir(parents=True)
        atomic_file.write_text(
            root / "Cargo.toml", '[package]\nname = "seeddesk"\nversion = "0.1.0"\n' + root_extra, encoding="utf-8",
        )
        atomic_file.write_text(
            root / "crates/seeddesk-ui/Cargo.toml", '[package]\nname = "seeddesk-ui"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )
        atomic_file.write_text(
            root / "crates/apps/seeddesk-app-files/Cargo.toml",
            '[package]\nname = "seeddesk-app-files"\nversion = "0.1.0"\n', encoding="utf-8",
        )
        atomic_file.write_text(
            root / "apps/notepad/Cargo.toml",
            '[package]\nname = "notepad"\nversion = "0.1.0"\n[workspace]\n[dependencies]\n'
            'seeddesk-app-files = { version = "*", registry = "seeddesk-app-api" }\n',
            encoding="utf-8",
        )
        return root

    def assert_files_reached(self, root: Path) -> None:
        self.assertEqual(apps_commons_dependents(root), {(root / "crates/apps/seeddesk-app-files").resolve()})

    def test_an_app_consuming_shared_app_code_is_the_arrangement_this_allows(self) -> None:
        root = self.fixture('[dependencies]\nseeddesk-ui = { path = "crates/seeddesk-ui" }\n')
        self.assertEqual(apps_commons_dependents(root), set())

    def test_a_root_package_reaching_it_directly_is_caught(self) -> None:
        root = self.fixture('[dependencies]\nseeddesk-app-files = { path = "crates/apps/seeddesk-app-files" }\n')
        self.assert_files_reached(root)

    def test_a_root_package_reaching_it_through_another_crate_is_caught(self) -> None:
        root = self.fixture('[dependencies]\nseeddesk-ui = { path = "crates/seeddesk-ui" }\n')
        atomic_file.write_text(
            root / "crates/seeddesk-ui/Cargo.toml",
            '[package]\nname = "seeddesk-ui"\nversion = "0.1.0"\n[dependencies]\n'
            'seeddesk-app-files = { path = "../apps/seeddesk-app-files" }\n',
            encoding="utf-8",
        )
        self.assert_files_reached(root)

    def test_a_workspace_member_entry_reaching_it_is_caught(self) -> None:
        root = self.fixture('[workspace]\nmembers = [".", "crates/apps/*"]\n')
        self.assert_files_reached(root)

    def test_a_patched_dependency_reaching_it_is_caught(self) -> None:
        root = self.fixture('[patch.crates-io]\nfiles = { path = "crates/apps/seeddesk-app-files" }\n')
        self.assert_files_reached(root)

    def test_a_dev_or_build_dependency_reaching_it_is_caught(self) -> None:
        for table in ["dev-dependencies", "build-dependencies"]:
            with self.subTest(table=table):
                root = self.fixture(
                    f'[{table}]\nseeddesk-app-files = {{ path = "crates/apps/seeddesk-app-files" }}\n',
                )
                self.assert_files_reached(root)
