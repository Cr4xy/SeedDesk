"""The program declarations used by native setup, Cargo and source classification."""
from __future__ import annotations

# fixture-dependency: root/programs.json
from dataclasses import dataclass
import json
from pathlib import Path, PurePosixPath
import re
import stat
import tomllib

DECLARATION = "root/programs.json"


@dataclass(frozen=True)
class Program:
    id: str
    manifest: str
    source: str
    binary: str
    root: bool
    compiler_recipe: str | None = None


def _relative(value):
    if (not isinstance(value, str) or not value or PurePosixPath(value).is_absolute()
            or any(part in ("", ".", "..") for part in value.split("/")) or "\\" in value):
        raise ValueError("native program paths must stay inside the checkout")
    return value


def load(root: Path):
    source = root / DECLARATION
    if not source.exists():
        return ()  # Older revisions contain no standalone host program.
    if source.is_symlink() or source.stat().st_size > 65536:
        raise ValueError("unsafe native program declarations")
    document = json.loads(source.read_text())
    if (not isinstance(document, dict) or set(document) != {"version", "programs"}
            or type(document["version"]) is not int or document["version"] != 1
            or not isinstance(document["programs"], list) or not 0 < len(document["programs"]) <= 16):
        raise ValueError("invalid native program declarations")
    programs = []
    seen = set()
    for entry in document["programs"]:
        if (not isinstance(entry, dict) or not {"id", "manifest", "source", "binary", "root"} <= set(entry)
                or set(entry) - {"id", "manifest", "source", "binary", "root", "compiler_recipe"}
                or not isinstance(entry["id"], str) or re.fullmatch(r"[a-z][a-z0-9-]{0,47}", entry["id"]) is None
                or not isinstance(entry["binary"], str) or re.fullmatch(r"[a-z][a-z0-9-]{0,63}", entry["binary"]) is None
                or type(entry["root"]) is not bool or entry["id"] in seen):
            raise ValueError("invalid native program recipe")
        manifest, code = _relative(entry["manifest"]), _relative(entry["source"])
        if not entry["root"] or not manifest.startswith("root/") or not code.startswith("root/"):
            raise ValueError("privileged programs must stay inside root/")
        if not manifest.endswith("Cargo.toml") or not code.endswith(".rs"):
            raise ValueError("native program needs a Cargo manifest and Rust entry")
        for name in (manifest, code):
            path = root / name
            if not stat.S_ISREG(path.lstat().st_mode) or path.resolve() != path.absolute():
                raise ValueError("native program sources must be real checkout files")
        cargo = tomllib.loads((root / manifest).read_text())
        target = next((target for target in cargo.get("bin", []) if target.get("name") == entry["binary"]), None)
        if (target is None or "path" not in target
                or (Path(manifest).parent / _relative(target["path"])).as_posix() != code):
            raise ValueError("native program entry disagrees with its Cargo target")
        recipe = _relative(entry["compiler_recipe"]) if "compiler_recipe" in entry else None
        if recipe is not None and not recipe.startswith("root/"):
            raise ValueError("privileged compiler recipes must stay inside root/")
        if entry["root"] and recipe is None:
            raise ValueError("a root program needs its actual compiler recipe")
        if recipe is not None and (not recipe.endswith(".py") or not (root / recipe).is_file() or (root / recipe).is_symlink()):
            raise ValueError("the native compiler recipe must be a real Python file")
        seen.add(entry["id"])
        programs.append(Program(entry["id"], manifest, code, entry["binary"], entry["root"], recipe))
    return tuple(programs)


