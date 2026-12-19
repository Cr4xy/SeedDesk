"""Copy real gate entry points into fixture checkouts with their dependencies.

See docs/agents/reference/TESTING.md, "Copying gate scripts into a fixture checkout". This is a
source walk, never an import of the programs a fixture is about to exercise.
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
sys.path.insert(0, os.fspath(ROOT / "root/scripts"))
import atomic_file


class GateFixtureError(RuntimeError):
    """A fixture could not assemble its declared script inputs."""


# Data inputs cannot be inferred from Python imports. Keep them beside the
# owning source, using a `# fixture-dependency: repository/relative/path`
# declaration. Direct script references are walked as well, including shell
# wrappers and Python subprocess targets that are not ordinary imports.
_DECLARATION = re.compile(r"(?m)^\s*# fixture-dependency: (\S+)\s*$")
_SCRIPT_REFERENCE = re.compile(r"(?:\broot/scripts/)([A-Za-z0-9_./-]+\.(?:py|sh))\b")


def _relative(value: str) -> str:
    path = PurePosixPath(value)
    if path.is_absolute() or ".." in path.parts or not path.parts:
        raise ValueError(f"dependency must be relative to the checkout: {value!r}")
    return path.as_posix()


def _script(value: str) -> str:
    value = _relative(value)
    return value if value.startswith("root/scripts/") else f"root/scripts/{value}"


def _imports(tree: ast.AST, relative: str, source: Path) -> set[str]:
    """Resolve local modules and package initializers, including lazy imports."""
    found: set[str] = set()

    def resolve(parts: tuple[str, ...]) -> None:
        if parts[:1] == ("root/scripts",):
            parts = parts[1:]
        if not parts:
            return
        prefix = "root/scripts"
        for part in parts:
            prefix += "/" + part
            initializer = prefix + "/__init__.py"
            if (source / initializer).is_file():
                found.add(initializer)
        module = prefix + ".py"
        if (source / module).is_file():
            found.add(module)

    package = tuple(PurePosixPath(relative).parent.parts[2:])
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for name in node.names:
                resolve(tuple(name.name.split(".")))
        elif isinstance(node, ast.ImportFrom):
            prefix = package[:len(package) - node.level + 1] if node.level else ()
            parts = prefix + (tuple(node.module.split(".")) if node.module else ())
            resolve(parts)
            for name in node.names:
                if name.name != "*":
                    resolve(parts + (name.name,))
    return found


def _dependencies(relative: str, text: str, source: Path) -> tuple[set[str], set[str]]:
    assets = {_relative(value) for value in _DECLARATION.findall(text)}
    found = set(assets)
    if relative.endswith(".py"):
        tree = ast.parse(text, filename=relative)
        found.update(_imports(tree, relative, source))
        # Literal subprocess targets: root / "root/scripts" / "helper.py", or
        # "root/scripts/helper.py". Docstrings and prose are not command paths.
        for node in ast.walk(tree):
            if not isinstance(node, ast.Constant) or not isinstance(node.value, str):
                continue
            value = node.value
            if "\n" not in value and " " not in value and value.endswith((".py", ".sh")):
                if PurePosixPath(value).is_absolute() or ".." in PurePosixPath(value).parts:
                    continue
                candidate = _script(value)
                if (source / candidate).is_file():
                    found.add(candidate)
    else:
        commands = "\n".join(line for line in text.splitlines()
                             if not line.lstrip().startswith("#"))
        found.update(_script(value) for value in _SCRIPT_REFERENCE.findall(commands)
                     if (source / _script(value)).is_file())
    return found, assets


def _with_diagnostics(text: str, relative: str, fixture: str) -> str:
    """Keep the shebang, docstring and future imports before the fixture hook.

    The hook uses only sys, so it works for `python3 -I` entry points too. It
    preserves the traceback and exit status and never executes a script early.
    """
    tree = ast.parse(text, filename=relative)
    end = 0
    for node in tree.body:
        if (isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)
                and isinstance(node.value.value, str)) or (
                isinstance(node, ast.ImportFrom) and node.module == "__future__"):
            end = node.end_lineno
        else:
            break
    if end == 0:
        lines = text.splitlines(keepends=True)
        while end < len(lines) and (lines[end].startswith("#") or not lines[end].strip()):
            end += 1
    stamp = hashlib.sha256(text.encode("utf-8")).hexdigest()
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
    lines = text.splitlines(keepends=True)
    return "".join(lines[:end]).rstrip("\n") + "\n" + hook + "".join(lines[end:])


def copy_gate_scripts(
    destination: Path, *entry_points: str, source_root: Path | None = None,
    stand_ins: tuple[str, ...] = (), fixture: str | None = None,
) -> tuple[str, ...]:
    """Copy entry points and their closure into a checkout root.

    `stand_ins` names scripts the fixture writes itself; their real dependency
    branches are not copied. Existing fixture data is preserved. The returned
    paths are repository-relative, sorted, and include declared data assets.
    `source_root` permits tests to extend a throwaway source tree.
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
            if relative.startswith("root/scripts/") and relative.endswith((".py", ".sh", ".mk")):
                dependencies, declared = _dependencies(relative, origin.read_text(encoding="utf-8"), source)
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
                stamp = hashlib.sha256(origin.read_bytes()).hexdigest()
                if (relative.startswith("root/scripts/") and relative not in assets
                        and target.read_bytes() != origin.read_bytes()
                        and f"# gate-fixture-source-sha256: {stamp}\n".encode() not in target.read_bytes()):
                    raise ValueError(f"{relative} already exists; declare its recording stand-in")
                continue
            if relative.startswith("root/scripts/") and relative.endswith(".py") and relative not in assets:
                atomic_file.write_text(target, _with_diagnostics(origin.read_text(encoding="utf-8"), relative, fixture))
                shutil.copymode(origin, target)
            else:
                shutil.copy2(origin, target)
            copied.append(relative)
        return tuple(copied)
    except (OSError, SyntaxError, ValueError) as error:
        raise GateFixtureError(f"Gate fixture {fixture} could not copy {entry_points!r}: {error}") from error
