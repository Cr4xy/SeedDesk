"""Static AST admission check for ordinary scenario source before granting input capability (no
modules imported/executed). Cooperative boundary check—not a Python sandbox—relying on runner-owned
context, fixture bindings, and runtime transport checks; trusted implementations are reachable only
via _PUBLIC_EXPORTS, never module objects.
"""
from __future__ import annotations

import ast
from dataclasses import dataclass
import hashlib
from pathlib import Path
from types import FunctionType


_PACKAGE = "vm_acceptance"
_MAX_MODULES = 256
_MAX_SOURCE_BYTES = 1024 * 1024

# These are API exports, not exemptions for scenario bodies. In particular the
# executor, observer implementations, grants and fixture binders are absent.
# Adding an export changes the ordinary capability surface and requires review.
_PUBLIC_EXPORTS = {
    "account_settings_fixtures": frozenset({
        "AccountSettingsExperiment", "ChangeAccountPassword", "AccountSettingsFiles", "AccountSettingsFixtures",
    }),
    "operation": frozenset({"Deadline", "OperationExpired", "StaleObservation"}),
    "continuity_fixtures": frozenset({"ContinuityKind", "OwnedFixtureRef"}),
    "operation_executor": frozenset({
        "Press", "TouchPress", "KeyChord", "EnterText", "SubmitLine", "GiveKeyboard", "UiAction", "Observed",
        "UiOperations", "ScenarioContext", "IncompleteOperation",
    }),
    "semantic_operations": frozenset({"Selector", "AmbiguousControl", "ChangedProvider"}),
    "resource_identity": frozenset({"ResourceKey"}),
    "resource_observations": frozenset({"ResourceControl"}),
    "ui_outcomes": frozenset({
        "ControlRef", "WindowRef", "ShellRef", "ControlIntent", "ReceiverRef",
        "ReceiverKind", "ControlFlags", "ControlPresent", "VisibleText", "TextContent", "ControlLabel",
        "ModalPresent", "FieldValue", "FieldSnapshot", "TextSelection", "ExclusiveSelection",
        "LocationState", "ContentState", "ResourceIdentity", "ModalState", "NewWorkCompleted", "PendingWorkCompleted", "WorkResult",
        "WorkRef", "ObservedWorkCompleted",
        "WindowState", "WindowGone", "WindowsOrdered", "NewApplication",
        "ReceiverState", "AllOf", "OutcomeSpec", "UnsupportedOutcome",
    }),
    "network_configuration_fixtures": frozenset({
        "NetworkProfile", "NetworkProfiles", "NetworkBaseline", "NetworkConfigurationFixtures",
    }),
    "printing_fixtures": frozenset({
        "PrintingApp", "PrintRequest", "PrintStatus",
        "PrintingFiles", "PrintClient", "PrintDialog", "PrintJob", "DiscoveredPrinter",
        "PrintingFixtures",
    }),
    "gpu_scene_fixtures": frozenset({"GpuSceneExperiment", "GpuSceneStep", "GpuSceneFixtures"}),
    "appearance_fixtures": frozenset({
        "AppearanceApp", "AppearanceExperiment", "AppearanceFrame", "AppearancePhase",
        "AppearanceFiles", "AppearanceSnapshot", "AppearanceReload", "AppearanceFixtures",
        "Toolkit", "ToolkitReader", "ToolkitSnapshot", "ScreenChoice", "LockAppearance",
        "ReloadAppearance",
    }),
    "shortcut_fixtures": frozenset({
        "EntryName", "ShortcutArtifact", "PortalRequest",
        "ShortcutClient", "ShortcutState", "ShortcutEntry",
        "SettingsView", "ShortcutFixtures", "shortcut_control_id",
    }),
    "mutator_selection_fixtures": frozenset({
        "MutatorSelectionExperiment", "MutatorSelectionSession", "SelectionChat",
        "SelectionTarget", "LaunchSession", "PrepareChat", "SelectionSweep",
        "CopySelection", "SelectionSweepResult", "MutatorSelectionFixtures",
    }),
}

# Named imports prevent e.g. typing's or dataclasses' incidental imported modules
# from becoming available to a scenario. Timing, process, filesystem, networking,
# reflection and dynamic loading remain with the driver and finite fixtures.
_DATA_EXPORTS = {
    "__future__": frozenset({"annotations"}),
    "dataclasses": frozenset({"dataclass", "field", "replace"}),
    "enum": frozenset({"Enum", "IntEnum", "StrEnum", "auto"}),
    "typing": frozenset({
        "Any", "ClassVar", "Final", "Iterable", "Iterator", "Literal", "Mapping",
        "NamedTuple", "Optional", "Protocol", "Sequence", "TypeAlias", "TypeVar",
        "Union", "cast",
    }),
    "collections.abc": frozenset({"Iterable", "Iterator", "Mapping", "Sequence"}),
    "math": frozenset({"ceil", "floor", "isclose", "isfinite", "sqrt"}),
    "json": frozenset({"dumps", "loads", "JSONDecodeError"}),
}
_REFLECTIVE_NAMES = frozenset({
    "__import__", "eval", "exec", "compile", "open", "globals", "locals", "vars",
    "getattr", "setattr", "delattr", "hasattr", "dir", "breakpoint", "help", "input",
})


class ScenarioBoundaryError(RuntimeError):
    """A scenario source closure can reach an unowned capability."""


@dataclass(frozen=True)
class ScenarioSource:
    module: str
    path: str
    sha256: str
    kind: str


@dataclass(frozen=True)
class ScenarioBoundaryReport:
    entrypoint: str
    sources: tuple[ScenarioSource, ...]
    public_imports: tuple[str, ...]


def validate_ordinary_module(
    module: str, *, package_directory: Path | None = None,
) -> ScenarioBoundaryReport:
    """Inspect the ordinary import closure via AST without importing modules or caching results.
    Provides source provenance only; never replaces runtime dispatch or fixture ownership checks.
    """
    graph = _BoundaryGraph(package_directory)
    graph.path(module)
    graph.visit(module, ())
    return graph.report(module)


def require_ordinary_scenario(
    function: object, *, package_directory: Path | None = None,
) -> ScenarioBoundaryReport:
    """Check the actual Python function beneath transparent observation wrappers.

    A callable object, partial, wrapper cycle, external function or source-name
    mismatch is refused. The trusted registry must not substitute dynamically
    patched globals after this check; this is not an adversarial-code attestation.
    """
    seen = set()
    while True:
        if type(function) is not FunctionType or id(function) in seen or len(seen) >= 32:
            raise ScenarioBoundaryError("ordinary cases require a finite chain of Python functions")
        seen.add(id(function))
        wrapped = function.__dict__.get("__wrapped__")
        if wrapped is None:
            break
        function = wrapped
    graph = _BoundaryGraph(package_directory)
    module = function.__module__
    expected = graph.path(module)
    actual = Path(function.__code__.co_filename).resolve()
    if actual != expected:
        raise ScenarioBoundaryError(
            f"ordinary case {module}.{function.__qualname__} names source {actual}, "
            f"but its package module is {expected}")
    if module == _PACKAGE or module.removeprefix(_PACKAGE + ".") in _PUBLIC_EXPORTS:
        raise ScenarioBoundaryError("a public implementation export is not an ordinary case body")
    graph.visit(module, ())
    return graph.report(f"{module}.{function.__qualname__}")


class _BoundaryGraph:
    def __init__(self, package_directory: Path | None):
        self.directory = (Path(package_directory) if package_directory is not None
                          else Path(__file__).parent).resolve(strict=True)
        if not self.directory.is_dir():
            raise ScenarioBoundaryError("ordinary scenario source needs its package directory")
        self.sources: dict[str, ScenarioSource] = {}
        self.trees: dict[str, ast.Module] = {}
        self.visiting: set[str] = set()
        self.checked: set[str] = set()
        self.public_imports: set[str] = set()

    def path(self, module: str) -> Path:
        if (type(module) is not str or not module.startswith(_PACKAGE + ".")
                or any(not part.isidentifier() for part in module.split("."))):
            raise ScenarioBoundaryError(f"ordinary source must name a module below {_PACKAGE}: {module!r}")
        relative = module.split(".")[1:]
        base = self.directory.joinpath(*relative)
        path = base / "__init__.py" if (base / "__init__.py").exists() else base.with_suffix(".py")
        # A symlink can make an apparent ordinary helper an alias for an owner
        # module outside this source graph. Require the declared regular source.
        for part in (path, *path.parents):
            if part == self.directory:
                break
            if part.is_symlink():
                raise ScenarioBoundaryError(f"ordinary module source is a symbolic link: {path}")
        if not path.is_file():
            raise ScenarioBoundaryError(f"ordinary module source is missing: {module} ({path})")
        return path

    def fail(self, module, node, chain, reason):
        location = f"{self.path(module)}:{getattr(node, 'lineno', 1)}"
        route = " -> ".join((*chain, module))
        raise ScenarioBoundaryError(f"ordinary scenario boundary: {reason}\n  at {location}\n  imports: {route}")

    def read(self, module, kind):
        if module in self.trees:
            return self.trees[module]
        if len(self.sources) >= _MAX_MODULES:
            raise ScenarioBoundaryError("ordinary import closure exceeds its bounded module count")
        path = self.path(module)
        with path.open("rb") as source:
            content = source.read(_MAX_SOURCE_BYTES + 1)
        if len(content) > _MAX_SOURCE_BYTES:
            raise ScenarioBoundaryError(f"ordinary module is too large to inspect: {path}")
        try:
            tree = ast.parse(content, filename=str(path))
        except (SyntaxError, ValueError) as error:
            raise ScenarioBoundaryError(f"ordinary module cannot be parsed: {path}: {error}") from error
        self.sources[module] = ScenarioSource(module, str(path), hashlib.sha256(content).hexdigest(), kind)
        self.trees[module] = tree
        return tree

    def report(self, entrypoint):
        return ScenarioBoundaryReport(
            entrypoint, tuple(self.sources[key] for key in sorted(self.sources)),
            tuple(sorted(self.public_imports)))

    @staticmethod
    def bindings(tree):
        """Names a module can export, including conditional imports and aliases."""
        names = set()
        pending = list(tree.body)
        while pending:
            node = pending.pop()
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                names.add(node.name)
                continue
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                names.update(alias.asname or (alias.name.split(".")[0]
                             if isinstance(node, ast.Import) else alias.name)
                             for alias in node.names)
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
                names.add(node.id)
            pending.extend(ast.iter_child_nodes(node))
        return names

    def import_module(self, module, node, chain, target, names):
        exports = _DATA_EXPORTS.get(target)
        short = target.removeprefix(_PACKAGE + ".")
        if target.startswith(_PACKAGE + "."):
            exports = _PUBLIC_EXPORTS.get(short)
        if exports is not None:
            if names is None:
                self.fail(module, node, chain,
                          f"module object {target} exposes private implementation; import exact public names")
            for name in names:
                if name not in exports:
                    self.fail(module, node, chain, f"{target}.{name} is not an ordinary public export")
                self.public_imports.add(f"{target}.{name}")
            if target.startswith(_PACKAGE + "."):
                tree = self.read(target, "public_api")
                declared = set()
                for item in tree.body:
                    if isinstance(item, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
                        declared.add(item.name)
                    elif isinstance(item, (ast.Assign, ast.AnnAssign)):
                        targets = item.targets if isinstance(item, ast.Assign) else (item.target,)
                        declared.update(value.id for value in targets if isinstance(value, ast.Name))
                if not set(names) <= declared:
                    self.fail(module, node, chain, f"public export is absent from its defining source: {target}")
            return
        if target == _PACKAGE or not target.startswith(_PACKAGE + "."):
            self.fail(module, node, chain, f"{target} is not an admitted data API or ordinary helper module")
        self.visit(target, (*chain, module))
        if names is not None:
            declared = self.bindings(self.trees[target])
            for name in names:
                is_package = self.path(target).name == "__init__.py"
                child = self.path(target).parent / name
                has_child = is_package and (
                    child.with_suffix(".py").exists() or (child / "__init__.py").exists())
                if has_child:
                    # A conditional binding can be absent at import time, in
                    # which case Python loads this child instead. Inspect both
                    # possibilities rather than assuming the binding executed.
                    self.import_module(module, node, chain, f"{target}.{name}", None)
                elif name not in declared:
                    self.fail(module, node, chain, f"ordinary export cannot be resolved: {target}.{name}")

    def absolute_import(self, module, node):
        if node.level == 0:
            return node.module or ""
        package = module.split(".")
        if self.path(module).name != "__init__.py":
            package.pop()
        if node.level > len(package):
            raise ScenarioBoundaryError(f"relative import leaves the ordinary package: {module}:{node.lineno}")
        parent = package[:len(package) - node.level + 1]
        return ".".join((*parent, *((node.module or "").split(".") if node.module else ())))

    def visit(self, module, chain):
        if module in self.checked or module in self.visiting:
            return
        if module.removeprefix(_PACKAGE + ".") in _PUBLIC_EXPORTS:
            raise ScenarioBoundaryError("a public implementation module cannot be admitted as an ordinary helper")
        tree = self.read(module, "ordinary")
        self.visiting.add(module)
        # Importing a nested package executes its initializers, even when the
        # caller names only a leaf. The root package is the runner bootstrap.
        parts = module.split(".")
        for end in range(2, len(parts)):
            self.visit(".".join(parts[:end]), (*chain, module))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    self.import_module(module, node, chain, alias.name, None)
                    if alias.asname is None and alias.name.startswith(_PACKAGE + "."):
                        self.fail(module, node, chain,
                                  "an ordinary helper module import needs an alias; do not expose the root package")
            elif isinstance(node, ast.ImportFrom):
                if any(alias.name == "*" or alias.name.startswith("__") for alias in node.names):
                    self.fail(module, node, chain, "wildcard and private runtime imports are not ordinary capabilities")
                target = self.absolute_import(module, node)
                if node.module is None:
                    for alias in node.names:
                        self.import_module(module, node, chain, f"{target}.{alias.name}", None)
                else:
                    self.import_module(module, node, chain, target, tuple(alias.name for alias in node.names))
            elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load):
                if node.id in _REFLECTIVE_NAMES or node.id.startswith("__"):
                    self.fail(module, node, chain, f"{node.id} can recover capabilities outside the ordinary API")
            elif isinstance(node, ast.Attribute) and node.attr.startswith("_"):
                self.fail(module, node, chain, f"private attribute {node.attr} belongs to an implementation owner")
        self.visiting.remove(module)
        self.checked.add(module)
