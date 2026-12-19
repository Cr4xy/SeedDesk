"""
Tree-check (`make tree-check`) replacing rustc's `unused_crate_dependencies` (off by default,
false-positives across multi-target crates): checks comment/literal-stripped Rust code
(`#[path]`/`include!`, separating `build-dependencies`) for crate references.
Skips asset repos with `dependency_policy = false` or unchanged commit/tree vs base;
`[package.metadata.seeddesk.unused-dependencies]` exemptions require a reason and fail if stale.
"""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path, PurePosixPath
import re
import sys
import tomllib
from typing import Callable, Iterable, Mapping

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import app_location  # noqa: E402
from sleep_check import rust_tokens  # noqa: E402

EXEMPTIONS = "unused-dependencies"
EXEMPTION_TABLE = f"[package.metadata.seeddesk.{EXEMPTIONS}]"
RULE = ("a dependency no code names costs every build, check and reader of its manifest: remove it, or, when "
        f"the package keeps it only for what it switches on, say why under {EXEMPTION_TABLE}")
EXEMPTION_RULE = (f"every entry of {EXEMPTION_TABLE} names a declared dependency no code names, with the reason "
                  "the package keeps it")

NORMAL, DEVELOPMENT, BUILD = "dependencies", "dev-dependencies", "build-dependencies"
# Cargo still reads the underscore spellings of the last two.
TABLE_KINDS = {
    "dependencies": NORMAL,
    "dev-dependencies": DEVELOPMENT,
    "dev_dependencies": DEVELOPMENT,
    "build-dependencies": BUILD,
    "build_dependencies": BUILD,
}

_PATH_ATTRIBUTE = re.compile(r'#\s*\[\s*path\s*=\s*"((?:[^"\\]|\\.)*)"\s*\]')
_INCLUDE = re.compile(r'(?<![\w])include\s*!\s*\(\s*"((?:[^"\\]|\\.)*)"\s*,?\s*\)')
_MODULE = re.compile(r"(?<![\w])mod\s+(?:r#)?([A-Za-z_]\w*)\s*;")
# Each pattern, with a word every match of it contains.
_NAMED_FILES = ((_PATH_ATTRIBUTE, "path"), (_INCLUDE, "include"))
# A file whose `mod name;` looks for `name.rs` beside itself rather than in a
# directory named after it.
_MODULE_ROOTS = {"mod.rs", "lib.rs", "main.rs"}


@dataclass(frozen=True)
class Declaration:

    name: str
    # The table as the manifest spells it: `[dependencies]`,
    # `[target.'cfg(unix)'.dev-dependencies]`.
    table: str
    kind: str
    # The name the package's code knows the crate by.
    crate: str


def _directory(path: str) -> str:
    parent = PurePosixPath(path).parent.as_posix()
    return "" if parent == "." else parent


def _joined(directory: str, relative: str) -> str | None:

    if relative.startswith("/"):
        return None
    path = os.path.normpath(os.path.join(directory or ".", relative)).replace(os.sep, "/")
    return None if path == ".." or path.startswith("../") else path


def declarations(manifest: str, document: dict, library_of: Callable[[str], str | None]) -> list[Declaration]:
    """Every dependency `manifest` declares, in every table and target.
    `library_of` answers a path dependency's own `[lib] name` from its directory."""

    tables: list[tuple[str, str, object]] = []
    for key, kind in TABLE_KINDS.items():
        tables.append((f"[{key}]", kind, document.get(key)))
    targets = document.get("target")
    if isinstance(targets, dict):
        for target, specification in targets.items():
            if isinstance(specification, dict):
                for key, kind in TABLE_KINDS.items():
                    tables.append((f"[target.'{target}'.{key}]", kind, specification.get(key)))
    found: list[Declaration] = []
    for label, kind, table in tables:
        if not isinstance(table, dict):
            continue
        for name, specification in table.items():
            crate = name
            if (isinstance(specification, dict) and "package" not in specification
                    and isinstance(specification.get("path"), str)):
                directory = _joined(_directory(manifest), specification["path"])
                crate = (library_of(directory) if directory is not None else None) or name
            found.append(Declaration(name, label, kind, crate.replace("-", "_")))
    return found


def owned_sources(files: Iterable[str]) -> dict[str, list[str]]:
    """Every package directory's own Rust sources: each `.rs` file belongs to
    the nearest directory that holds a `Cargo.toml`, as in
    `test_job_coverage.rust_packages`."""

    listed = list(files)
    manifests = {_directory(path) for path in listed if PurePosixPath(path).name == "Cargo.toml"}
    owned: dict[str, list[str]] = {}
    for path in sorted(listed):
        if not path.endswith(".rs"):
            continue
        directory = _directory(path)
        while directory not in manifests and directory:
            directory = _directory(directory)
        if directory in manifests:
            owned.setdefault(directory, []).append(path)
    return owned


def reached(entries: Iterable[str], files: Mapping[str, object], source_of: Callable[[str], str],
            follow_modules: Callable[[str], bool], crate_roots: frozenset[str] = frozenset()) -> list[str]:

    order = [path for path in dict.fromkeys(entries) if path in files]
    seen = set(order)
    index = 0
    while index < len(order):
        path = order[index]
        index += 1
        source = source_of(path)
        directory = _directory(path)
        # Most files name no other file: a substring test, far cheaper than
        # either pattern, says so.
        targets = [_joined(directory, match.group(1)) for pattern, mark in _NAMED_FILES if mark in source
                   for match in pattern.finditer(source)]
        if follow_modules(path):
            name = PurePosixPath(path)
            bases = [directory] if path in crate_roots or name.name in _MODULE_ROOTS else [
                directory, f"{directory}/{name.stem}" if directory else name.stem]
            for match in _MODULE.finditer(source):
                for base in bases:
                    prefix = f"{base}/" if base else ""
                    targets.extend((f"{prefix}{match.group(1)}.rs", f"{prefix}{match.group(1)}/mod.rs"))
        for target in targets:
            if target is not None and target in files and target not in seen:
                seen.add(target)
                order.append(target)
    return order


def _use_pattern(crate: str) -> re.Pattern[str]:
    name = re.escape(crate)
    return re.compile(rf"(?<![\w:.$])(?:::\s*)?{name}\s*::|(?<![\w])use\s+(?:::\s*)?{name}(?![\w])"
                      rf"|(?<![\w])extern\s+crate\s+{name}(?![\w])")


class _Sources:

    def __init__(self, read_many: Callable[[Iterable[str]], Mapping[str, bytes]]):
        self._read_many = read_many
        self._text: dict[str, str] = {}
        self._code: dict[str, str] = {}

    def load(self, paths: Iterable[str]) -> None:
        wanted = [path for path in dict.fromkeys(paths) if path not in self._text]
        for path, data in self._read_many(wanted).items():
            self._text[path] = data.decode("utf-8", "replace")

    def text(self, path: str) -> str:
        if path not in self._text:
            self.load((path,))
        return self._text[path]

    def code(self, path: str) -> str:
        if path not in self._code:
            self._code[path] = rust_tokens(self.text(path))[0]
        return self._code[path]

    def names(self, crate: str, paths: Iterable[str]) -> bool:

        word = re.compile(rf"(?<![\w]){re.escape(crate)}(?![\w])")
        pattern = _use_pattern(crate)
        return any(crate in self.text(path) and word.search(self.text(path)) and pattern.search(self.code(path))
                   for path in paths)


def _keeps_own_dependencies(manifest: str, files: Mapping[str, object], sources: _Sources) -> bool:

    found = app_location.repository_of(manifest)
    if found is None:
        return False
    settings = app_location.repository_path(found[0], app_location.REPOSITORY_SETTINGS)
    if settings not in files:
        return False
    try:
        return not app_location.parse_settings(sources.text(settings).encode("utf-8"), settings).dependency_policy
    except app_location.HostInputError:
        # The repository's own checks report a settings file they cannot read;
        # until it reads, SeedDesk's policy holds.
        return False


def _build_script(manifest: str, document: dict, files: Mapping[str, object]) -> str | None:
    package = document.get("package", {})
    build = package.get("build") if isinstance(package, dict) else None
    if build is False:
        return None
    path = _joined(_directory(manifest), build if isinstance(build, str) else "build.rs")
    return path if path in files else None


def _target_paths(manifest: str, document: dict) -> list[str]:

    targets: list[object] = [document.get("lib")]
    for key in ("bin", "test", "bench", "example"):
        listed = document.get(key)
        if isinstance(listed, list):
            targets.extend(listed)
    paths = []
    for target in targets:
        if isinstance(target, dict) and isinstance(target.get("path"), str):
            path = _joined(_directory(manifest), target["path"])
            if path is not None:
                paths.append(path)
    return paths


def package_findings(manifest: str, document: dict, files: Mapping[str, object], owned: list[str],
                     sources: _Sources, library_of: Callable[[str], str | None]) -> list[tuple[str, str]]:

    package = document.get("package", {})
    label = package.get("name") if isinstance(package, dict) else None
    label = label if isinstance(label, str) else _directory(manifest) or "the root package"
    build = _build_script(manifest, document, files)
    inside = frozenset(owned)
    sources.load(owned)
    code = [path for path in reached([*owned, *_target_paths(manifest, document)], files, sources.text,
                                     lambda path: path not in inside)
            if path != build]
    build_code = [] if build is None else reached([build], files, sources.text, lambda _path: True,
                                                  frozenset({build}))

    metadata = package.get("metadata", {}) if isinstance(package, dict) else {}
    seeddesk = metadata.get("seeddesk", {}) if isinstance(metadata, dict) else {}
    exemptions = seeddesk.get(EXEMPTIONS, {}) if isinstance(seeddesk, dict) else {}
    found: list[tuple[str, str]] = []
    if not isinstance(exemptions, dict):
        found.append((f"{manifest}: {EXEMPTION_TABLE} is not a table of dependency names and reasons",
                      EXEMPTION_RULE))
        exemptions = {}

    unused: set[str] = set()
    declared: set[str] = set()
    for declaration in declarations(manifest, document, library_of):
        declared.add(declaration.name)
        paths = build_code if declaration.kind == BUILD else code
        if sources.names(declaration.crate, paths):
            continue
        unused.add(declaration.name)
        if declaration.name not in exemptions:
            found.append((f"{manifest}: {declaration.name} in {declaration.table} is named by no code of "
                          f"package {label}", RULE))
    for name, reason in exemptions.items():
        if not isinstance(reason, str) or not reason.strip():
            found.append((f"{manifest}: {EXEMPTION_TABLE} gives {name} no reason", EXEMPTION_RULE))
        elif name not in declared:
            found.append((f"{manifest}: {EXEMPTION_TABLE} names {name}, which the manifest does not declare",
                          EXEMPTION_RULE))
        elif name not in unused:
            found.append((f"{manifest}: {EXEMPTION_TABLE} names {name}, which the code of package {label} "
                          "does name: remove the entry", EXEMPTION_RULE))
    return found


def tree_findings(files: Mapping[str, object], read_many: Callable[[Iterable[str]], Mapping[str, bytes]],
                  manifests: Iterable[str], unchanged: Iterable[str] = ()) -> list[tuple[str, str, str]]:

    sources = _Sources(read_many)
    owned = owned_sources(files)
    documents: dict[str, dict | None] = {}

    def document_of(manifest: str) -> dict | None:
        if manifest not in documents:
            try:
                documents[manifest] = tomllib.loads(sources.text(manifest)) if manifest in files else None
            except tomllib.TOMLDecodeError:
                # `make tree-check` already refuses a manifest it cannot read.
                documents[manifest] = None
        return documents[manifest]

    def library_of(directory: str) -> str | None:
        document = document_of(f"{directory}/Cargo.toml" if directory else "Cargo.toml")
        library = document.get("lib") if document else None
        name = library.get("name") if isinstance(library, dict) else None
        return name if isinstance(name, str) else None

    left_out = frozenset(unchanged)
    found: list[tuple[str, str, str]] = []
    for manifest in sorted(dict.fromkeys(manifests)):
        repository = app_location.repository_of(manifest)
        if repository is not None and repository[0] in left_out:
            continue
        document = document_of(manifest)
        if not isinstance(document, dict) or not isinstance(document.get("package"), dict):
            continue
        if _keeps_own_dependencies(manifest, files, sources):
            continue
        found.extend((manifest, finding, rule) for finding, rule in
                     package_findings(manifest, document, files, owned.get(_directory(manifest), []), sources,
                                      library_of))
    return found


def unchanged_repositories(tree: object) -> frozenset[str]:
    """
    Returns asset repositories in a `CompositeTree` that are clean and whose HEAD tree matches the
    host's base tree.
    Repositories for which Git cannot answer default to changed.
    """

    from test_job_model import CompositeTree, ModelError, git, repository_is_clean

    if not isinstance(tree, CompositeTree):
        return frozenset()
    unchanged: set[str] = set()
    for name, (repository, _part) in tree.parts.items():
        if repository.base is None:
            continue
        try:
            trees = git(repository.checkout, "rev-parse", "HEAD^{tree}", f"{repository.base}^{{tree}}").split()
            clean = repository_is_clean(repository.checkout)
        except ModelError:
            continue
        if clean and len(trees) == 2 and trees[0] == trees[1]:
            unchanged.add(name)
    return frozenset(unchanged)


def gated_findings(tree: object, manifests: Iterable[str],
                   unchanged: frozenset[str] | None = None) -> list[tuple[str, str, str]]:

    return tree_findings(tree.files(), tree.read_many, manifests,
                         unchanged_repositories(tree) if unchanged is None else unchanged)


def working_tree_findings(root: Path) -> list[tuple[str, str, str]]:

    from test_job_coverage import rust_packages
    from test_job_model import WorkingTree, with_repositories

    tree = with_repositories(root, WorkingTree(root), side="working")
    packages, _problems = rust_packages(tree)
    return gated_findings(tree, [package.manifest for package in packages])


if __name__ == "__main__":
    found = working_tree_findings(SCRIPTS.parent)
    for _path, finding, rule in found:
        print(f"{finding} — {rule}")
    sys.exit(1 if found else 0)
