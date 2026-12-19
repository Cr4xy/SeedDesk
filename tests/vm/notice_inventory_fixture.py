"""Simulates a checked app build compiling in seeddesk-app-toolkit's third-party notice inventory
(exported under target/ by scripts/app_api.py and tracked via rustc dep-info) without Cargo or
network: app uses a zero-crate lockfile, compiled_inputs records inputs via
checked_test_reuse.collect_inputs, and sealed_copy creates a read-only checkout matching immutable
gate source capture.
"""

from __future__ import annotations

from collections.abc import Callable
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import stat
import sys

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))
import app_api  # noqa: E402
import atomic_file  # noqa: E402
import checked_test_reuse as reuse  # noqa: E402

LICENCE = "Font licence of the fixture app\n"


def app(directory: Path, name: str = "notes", *, licence: str = LICENCE) -> Path:
    """An app below `directory/name`: its manifest, lockfile, source, and a
    font with the licence its notice inventory is read from."""

    app_directory = directory / name
    files = {
        "Cargo.toml": f'[package]\nname = "{name}"\nversion = "0.1.0"\n',
        "Cargo.lock": f'version = 4\n\n[[package]]\nname = "{name}"\nversion = "0.1.0"\n',
        "seeddesk-app.toml": f'id = "{name}"\n',
        "src/main.rs": "fn main() {}\n",
        "fonts/LICENSE": licence,
    }
    for relative, text in files.items():
        (app_directory / relative).parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(app_directory / relative, text)
    atomic_file.write_bytes(app_directory / "fonts/font.ttf", b"font fixture")
    return app_directory


def compiled_inputs(root: Path, relative: str, *, extra: tuple[str, ...] = (),
                    after_export: Callable[[], None] | None = None,
                    began: Callable[[], int] | None = None) -> list[list[str]]:
    """Returns checked_test_reuse.collect_inputs paths for root/relative (manifest, lockfile,
    source, exported notice inventory, and extra dep-info paths) using Cargo-style relocatable
    checkout names; after_export runs between export and recording, and began supplies build start
    time right before recording.
    """

    manifest = root / relative / "Cargo.toml"
    name = manifest.parent.name
    # Exported where and as every Cargo invocation of the app exports it.
    inventory = app_api.export_notices(root, manifest)
    assert inventory == root / app_api.NOTICE_EXPORTS / name / "inventory.json", inventory
    if after_export is not None:
        after_export()
    relocation = reuse.relocation_for(root)
    assert relocation is not None, root
    relocation.ensure()
    target = root / "target/seeddesk-checked-tests" / f"app-{name}"
    cargo_target = os.fspath(relocation.cargo_path(target))
    unit = f"{cargo_target}/release/deps/{name}-0123456789abcdef"
    read = [f"{relocation.alias}/{relative}/src/main.rs",
            f"{relocation.alias}/{app_api.NOTICE_EXPORTS}/{name}/inventory.json",
            *(f"{relocation.alias}/{path}" for path in extra)]
    depinfo = target / "release/deps" / f"{name}-0123456789abcdef.d"
    depinfo.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(depinfo, f"{unit}: {' '.join(read)}\n")
    artifact = reuse.Artifact(f"path+file://{relocation.alias}/{relative}#{name}@0.1.0",
                              f"{relocation.alias}/{relative}/Cargo.toml", ("bin",), (unit,), unit, True)
    build = reuse.Build(0, [reuse.Compiled(f"{relocation.alias}/{relative}", [artifact])], {})
    request = reuse.Request(f"app-{name}", target, (manifest,), {"kind": "invocations", "app": name})
    return reuse.collect_inputs(relocation, request, build,
                                began=None if began is None else began()).document()


def sealed_copy(source: Path, destination: Path) -> Path:
    """`source`'s own files at `destination`, read-only, without `target/`,
    `.git` or the links to repository clones a checkout's jobs make."""

    def ignored(directory: str, names: list[str]) -> set[str]:
        here = Path(directory)
        return {name for name in names
                if (here == source and name in ("target", ".git", "app-repositories"))}

    shutil.copytree(source, destination, ignore=ignored, symlinks=True)
    for directory, _directories, files in os.walk(destination):
        for name in files:
            (Path(directory) / name).chmod(stat.S_IRUSR | stat.S_IRGRP | stat.S_IROTH)
        Path(directory).chmod(stat.S_IRUSR | stat.S_IXUSR | stat.S_IRGRP | stat.S_IXGRP)
    return destination


@contextmanager
def removable(directory: Path):
    """Give a temporary directory's read-only copies back their write bit, so
    it can be removed however the test ended."""

    try:
        yield directory
    finally:
        for path, directories, _files in os.walk(directory):
            Path(path).chmod(stat.S_IRWXU)
            for name in directories:
                child = Path(path) / name
                if not child.is_symlink():
                    child.chmod(stat.S_IRWXU)
