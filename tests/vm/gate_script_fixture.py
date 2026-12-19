"""Copy real gate entry points and dependencies into fixture checkouts via source walk, never
importing the target scripts (see docs/agents/reference/TESTING.md, "Copying gate scripts into a
fixture checkout").
"""
from __future__ import annotations

import ast
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file


class GateFixtureError(RuntimeError):
    """A fixture could not assemble its declared script inputs."""


# Data inputs cannot be inferred from Python imports. Keep them beside the
# owning source, using a `# fixture-dependency: repository/relative/path`
# declaration. Direct script references are walked as well, including shell
# wrappers and Python subprocess targets that are not ordinary imports.
_DECLARATION = re.compile(r"(?m)^\s*# fixture-dependency: (\S+)\s*$")
_SCRIPT_REFERENCE = re.compile(r"(?:\bscripts/)([A-Za-z0-9_./-]+\.(?:py|sh))\b")


def _relative(value: str) -> str:
    path = PurePosixPath(value)
    if path.is_absolute() or ".." in path.parts or not path.parts:
        raise ValueError(f"dependency must be relative to the checkout: {value!r}")
    return path.as_posix()


def _script(value: str) -> str:
    value = _relative(value)
    return value if value.startswith("scripts/") else f"scripts/{value}"


# Pure content-keyed analysis caches: keyed strictly by `(relative, sha256(bytes))`,
# so any edit to any file immediately misses while repeated calls across tests skip
# redundant `ast.parse()` passes and regex scans.
_PYTHON_ANALYSIS_CACHE: dict[
    tuple[str, str],
    tuple[frozenset[str], tuple[tuple[str, ...], ...], frozenset[str], str, str, str],
] = {}
_SHELL_ANALYSIS_CACHE: dict[tuple[str, str], tuple[frozenset[str], frozenset[str]]] = {}


def _analyze_python(
    relative: str, text: str
) -> tuple[frozenset[str], tuple[tuple[str, ...], ...], frozenset[str], str, str, str]:
    stamp = hashlib.sha256(text.encode("utf-8")).hexdigest()
    key = (relative, stamp)
    cached = _PYTHON_ANALYSIS_CACHE.get(key)
    if cached is not None:
        return cached
    assets = frozenset(_relative(value) for value in _DECLARATION.findall(text))
    tree = ast.parse(text, filename=relative)
    package = tuple(PurePosixPath(relative).parent.parts[1:])
    import_parts: list[tuple[str, ...]] = []
    literal_candidates: set[str] = set()

    def record(parts: tuple[str, ...]) -> None:
        if parts[:1] == ("scripts",):
            parts = parts[1:]
        if parts:
            import_parts.append(parts)

    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for name in node.names:
                record(tuple(name.name.split(".")))
        elif isinstance(node, ast.ImportFrom):
            prefix = package[:len(package) - node.level + 1] if node.level else ()
            parts = prefix + (tuple(node.module.split(".")) if node.module else ())
            record(parts)
            for name in node.names:
                if name.name != "*":
                    record(parts + (name.name,))
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            value = node.value
            if "\n" not in value and " " not in value and value.endswith((".py", ".sh")):
                if not PurePosixPath(value).is_absolute() and ".." not in PurePosixPath(value).parts:
                    literal_candidates.add(_script(value))

    end = 0
    for node in tree.body:
        if (isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)
                and isinstance(node.value.value, str)) or (
                isinstance(node, ast.ImportFrom) and node.module == "__future__"):
            end = node.end_lineno
        else:
            break
    lines = text.splitlines(keepends=True)
    if end == 0:
        while end < len(lines) and (lines[end].startswith("#") or not lines[end].strip()):
            end += 1
    header_prefix = "".join(lines[:end]).rstrip("\n") + "\n"
    header_suffix = "".join(lines[end:])
    entry = (assets, tuple(dict.fromkeys(import_parts)), frozenset(literal_candidates),
             header_prefix, header_suffix, stamp)
    _PYTHON_ANALYSIS_CACHE[key] = entry
    return entry


def _analyze_shell(relative: str, text: str) -> tuple[frozenset[str], frozenset[str]]:
    stamp = hashlib.sha256(text.encode("utf-8")).hexdigest()
    key = (relative, stamp)
    cached = _SHELL_ANALYSIS_CACHE.get(key)
    if cached is not None:
        return cached
    assets = frozenset(_relative(value) for value in _DECLARATION.findall(text))
    commands = "\n".join(line for line in text.splitlines()
                         if not line.lstrip().startswith("#"))
    candidates = frozenset(_script(value) for value in _SCRIPT_REFERENCE.findall(commands))
    entry = (assets, candidates)
    _SHELL_ANALYSIS_CACHE[key] = entry
    return entry


def _dependencies(
    relative: str, text: str, source: Path, *, is_file: dict[str, bool] | None = None
) -> tuple[set[str], set[str]]:
    def exists(candidate: str) -> bool:
        if is_file is None:
            return (source / candidate).is_file()
        cached = is_file.get(candidate)
        if cached is None:
            cached = (source / candidate).is_file()
            is_file[candidate] = cached
        return cached

    if relative.endswith(".py"):
        assets, import_parts, literal_candidates, _prefix, _suffix, _stamp = _analyze_python(relative, text)
        found = set(assets)
        for parts in import_parts:
            prefix = "scripts"
            for part in parts:
                prefix += "/" + part
                initializer = prefix + "/__init__.py"
                if exists(initializer):
                    found.add(initializer)
            module = prefix + ".py"
            if exists(module):
                found.add(module)
        for candidate in literal_candidates:
            if exists(candidate):
                found.add(candidate)
        return found, set(assets)
    assets, candidates = _analyze_shell(relative, text)
    found = set(assets)
    found.update(candidate for candidate in candidates if exists(candidate))
    return found, set(assets)


def _with_diagnostics(text: str, relative: str, fixture: str) -> str:
    """Place the sys-only fixture hook after shebang, docstring, and __future__ imports so python3
    -I entry points work without early execution while preserving tracebacks and exit status.
    """
    _assets, _imports_parts, _literals, header_prefix, header_suffix, stamp = _analyze_python(relative, text)
    hook = (
        f'\n# gate-fixture-source-sha256: {stamp}\n'
        '\nif __name__ == "__main__":\n'
        '    import sys as __fixture_sys\n'
        '    __fixture_original_hook = __fixture_sys.excepthook\n'
        '    def __fixture_import_failure(kind, error, traceback):\n'
        '        if isinstance(error, ModuleNotFoundError):\n'
        f'            print({f"Gate fixture {fixture}: {relative} cannot import module "!r} '
        '+ repr(error.name), file=__fixture_sys.stderr, flush=True)\n'
        '        __fixture_original_hook(kind, error, traceback)\n'
        '    __fixture_sys.excepthook = __fixture_import_failure\n\n'
    )
    return header_prefix + hook + header_suffix


def copy_gate_scripts(
    destination: Path, *entry_points: str, source_root: Path | None = None,
    stand_ins: tuple[str, ...] = (), fixture: str | None = None,
) -> tuple[str, ...]:
    """Copy entry points, their closure, and declared data assets (sorted repo-relative paths) into
    a checkout root while preserving existing fixture data; stand_ins skips copying real branches
    for test-supplied scripts, and source_root allows extending a throwaway source tree.
    """
    if fixture is None:
        caller = sys._getframe(1)
        fixture = f"{Path(caller.f_code.co_filename).name}:{caller.f_code.co_qualname}"
        del caller
    source = Path(source_root) if source_root is not None else ROOT
    destination = Path(destination)
    try:
        replacements = {_script(name) for name in stand_ins}
        pending = [_script(name) for name in entry_points]
        visited: set[str] = set()
        assets: set[str] = set()
        texts: dict[str, str] = {}
        is_file_cache: dict[str, bool] = {}
        while pending:
            relative = pending.pop()
            if relative in visited or relative in replacements:
                continue
            visited.add(relative)
            origin = source / relative
            if origin.is_dir():
                children = {path.relative_to(source).as_posix()
                            for path in origin.rglob("*") if path.is_file()
                            and "__pycache__" not in path.parts}
                pending.extend(children)
                if relative in assets:
                    assets.update(children)
                continue
            if not origin.is_file():
                raise FileNotFoundError(f"missing dependency {relative}")
            is_file_cache[relative] = True
            if relative.startswith("scripts/") and relative.endswith((".py", ".sh", ".mk")):
                text = origin.read_text(encoding="utf-8")
                texts[relative] = text
                dependencies, declared = _dependencies(relative, text, source, is_file=is_file_cache)
                pending.extend(dependencies)
                assets.update(declared)

        copied = []
        for relative in sorted(visited):
            origin = source / relative
            if origin.is_dir():
                continue
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            if target.exists():
                # A fixture may already have written a table or recorder.
                # Script replacement must be explicit, not copy-order dependent.
                origin_bytes = texts[relative].encode("utf-8") if relative in texts else origin.read_bytes()
                stamp = hashlib.sha256(origin_bytes).hexdigest()
                target_bytes = target.read_bytes()
                if (relative.startswith("scripts/") and relative not in assets
                        and target_bytes != origin_bytes
                        and f"# gate-fixture-source-sha256: {stamp}\n".encode() not in target_bytes):
                    raise ValueError(f"{relative} already exists; declare its recording stand-in")
                continue
            if relative.startswith("scripts/") and relative.endswith(".py") and relative not in assets:
                text = texts.get(relative)
                if text is None:
                    text = origin.read_text(encoding="utf-8")
                atomic_file.write_text(target, _with_diagnostics(text, relative, fixture))
                shutil.copymode(origin, target)
            else:
                shutil.copy2(origin, target)
            copied.append(relative)
        return tuple(copied)
    except (OSError, SyntaxError, ValueError) as error:
        raise GateFixtureError(f"Gate fixture {fixture} could not copy {entry_points!r}: {error}") from error
