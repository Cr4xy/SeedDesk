#!/usr/bin/env python3
"""The one answer to which Rust sources SeedDesk formats.

`make fmt` writes them, and the gate's formatting jobs check them: every
package in this set has one, which `make tree-check` holds the job inventory to.
A `make fmt` which misses a package the gate checks is worse than no command at
all, because it will be trusted; `tests/vm/test_rust_formatting.py` holds the
written set against every Cargo package in the checkout and against the
packages the formatting jobs and `make test-fast` check.

The sets are structural. The root workspace names its own members, and every
package below `apps/` and `crates/apps/` is discovered by `app_catalog`'s walk,
so a package added to either tree is formatted without editing this file.

Cargo traps this module exists to survive, all of which have cost gates:

- `cargo fmt` picks the current crate rather than the workspace's default
  members, so `./scripts/cargo.sh fmt` from the repository root formats only
  the root package and silently leaves every other member untouched. Every
  root-workspace unit below therefore names its packages explicitly.
- `scripts/cargo.sh` assigns the root manifest before it reads an argument, so
  running it from inside `apps/<id>/` formats the root package and exits 0
  having touched nothing of the app. An application is always named by
  `--manifest-path`.
- `cargo fmt` follows ordinary modules but omits `include!` source files.
  The wrapper calls this module with its pinned tool command to add those
  files to every write and check, within the selected package boundaries.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, replace
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import tomllib


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402
from dependency_security_attempt import (  # noqa: E402
    ATTEMPT_REQUIRED_ENVIRONMENT,
    AttemptError,
    inherited_attempt_descriptors,
)


class FormattingError(RuntimeError):
    """A formatting unit could not be derived, or did not pass."""


_GENERATED_HEADER = re.compile(
    r"(?m)^\s*(?://|/\*|\*)[^\n]*"
    r"(?:@generated|(?i:automatically generated|generated[^\n]*do not edit))"
)
# External module declarations always end with `;` (never `{` inline blocks or prose comments).
_EXTERNAL_MOD = re.compile(r"\bmod\s+(?:r#)?[A-Za-z_]\w*\s*;")
_FMT_MEMO_SCHEMA = 1


def _repo_inventory(directory: Path, cache: dict[Path, tuple[Path, frozenset[Path]]] | None = None) -> tuple[Path, frozenset[Path]]:
    """Return `(repo_root, frozenset_of_paths)` via git, cached per repo when `cache` is provided."""
    resolved = directory.resolve()
    if cache is not None:
        for repo_root, entry in cache.items():
            if resolved == repo_root or resolved.is_relative_to(repo_root):
                return entry
    repository = Path(subprocess.check_output(
        ["git", "-C", str(resolved), "rev-parse", "--show-toplevel"], text=True,
    ).strip()).resolve()
    if cache is not None and repository in cache:
        return cache[repository]
    inventory = subprocess.check_output(
        ["git", "-C", str(repository), "ls-files", "-z", "--cached", "--others",
         "--exclude-standard"],
    ).decode().split("\0")
    sources = frozenset(repository / name for name in inventory if name)
    result = (repository, sources)
    if cache is not None:
        cache[repository] = result
    return result


def _nearest_rustfmt_config(path: Path, stop_at: Path) -> Path | None:
    """Find the nearest rustfmt.toml / .rustfmt.toml from `path.parent` up to `stop_at`."""
    current = path.parent
    while True:
        for name in ("rustfmt.toml", ".rustfmt.toml"):
            candidate = current / name
            if candidate.is_file():
                return candidate
        if current == stop_at or current.parent == current:
            return None
        current = current.parent


def included_sources(
    package: dict,
    *,
    repo_cache: dict[Path, tuple[Path, frozenset[Path]]] | None = None,
) -> tuple[Path, ...]:
    """Walk Cargo's targets and ordinary modules, adding literal include! edges.

    Git's source inventory avoids build outputs and unrelated files. Nearest
    manifests preserve package ownership, including a root package's targets
    outside src/. No macro expansion or build-script execution is attempted.
    """
    from clippy_early import Unreadable, module_children, tokenize
    from root_boundary import rust_string, source_expression

    manifest = Path(package["manifest_path"]).resolve()
    repository, sources = _repo_inventory(manifest.parent, repo_cache)
    roots = {Path(target["src_path"]).absolute() for target in package["targets"]}
    pending = [(path, True, False) for path in sorted(roots)]
    # Standalone built-in theme WASM module crate roots (`themes/<name>/wasm-src/lib.rs`)
    # live inside `seeddesk-appearance` for `seeddesk-theme-wasm`'s build script and are
    # not Cargo targets of that package; walk them and their `mod` children too so
    # `make fmt` and the package's formatting job keep every theme module formatted.
    themes_dir = manifest.parent / "themes"
    for path in sorted(sources):
        if path.name == "lib.rs" and path.parent.name == "wasm-src" and path.parent.parent.parent == themes_dir:
            pending.append((path, True, True))
    seen = set()
    included = set()
    generated = set()

    def allowed(path: Path) -> bool:
        if not path.is_relative_to(repository) or path.resolve() != path:
            return False
        relative = path.relative_to(repository)
        if any(part in {"third-party", "vendor", "target", ".artifacts"} for part in relative.parts):
            return False
        if path not in sources or not path.is_file():
            return False
        owner = next((parent / "Cargo.toml" for parent in path.parents
                      if (parent / "Cargo.toml").is_file()), None)
        return owner == manifest

    while pending:
        path, module_root, through_include = pending.pop()
        identity = (path, module_root, through_include)
        if identity in seen or not allowed(path):
            continue
        seen.add(identity)
        source = path.read_text(encoding="utf-8")
        if _GENERATED_HEADER.search(source[:1024]):
            print(f"SeedDesk formatting: skipping generated source {path}", file=sys.stderr)
            generated.add(path)
            continue
        if through_include:
            included.add(path)
        if "include" not in source and not _EXTERNAL_MOD.search(source):
            continue
        try:
            tokens = tokenize(source)
        except Unreadable as error:
            raise FormattingError(f"cannot read Rust source {path}: {error}") from error
        for child, attributes in module_children(str(path), tokens, module_root):
            explicit = any(tokens.at(attribute + 1) == "path" for attribute in attributes)
            pending.append((Path(child), explicit, through_include))
        for index, token in enumerate(tokens.text):
            if token.removeprefix("r#") != "include" or tokens.at(index + 1) != "!":
                continue
            opening = index + 2
            closing = tokens.partner.get(opening)
            location = f"{path}:{tokens.line[index]}"
            if tokens.at(opening) not in {"(", "[", "{"} or closing is None:
                raise FormattingError(f"{location}: unsupported include! syntax")
            arguments = tokens.text[opening + 1:closing]
            argument_end = closing
            if arguments and arguments[-1] == ",":
                arguments = arguments[:-1]
                argument_end -= 1
            if (len(arguments) != 1 or tokens.kind[opening + 1] != "s"
                    or not arguments[0].startswith(('"', 'r'))):
                # OUT_DIR is explicitly generated. Every other expression is
                # refused so a successful check cannot silently omit sources.
                try:
                    expression = source_expression(tokens, opening + 1, argument_end, "", {})
                except (ValueError, IndexError):
                    expression = ""
                if expression == "@generated" or expression.startswith("@generated/"):
                    print(f"SeedDesk formatting: {location}: skipping generated OUT_DIR include!", file=sys.stderr)
                    continue
                raise FormattingError(f"{location}: unsupported dynamic include!; use a literal source path")
            target = Path(os.path.abspath(path.parent / rust_string(arguments[0])))
            if not allowed(target):
                if not target.exists():
                    raise FormattingError(f"{location}: included source does not exist: {target}")
                print(f"SeedDesk formatting: {location}: skipping include! outside owned "
                      f"package sources: {target}", file=sys.stderr)
                continue
            # Included files behave like mod.rs for their own child modules.
            pending.append((target, True, True))
    return tuple(sorted(included - generated))


def format_with_includes(tool: list[str], arguments: list[str]) -> int:
    """Run inside cargo.sh's sanitized environment with its pinned tool prefix.

    Keeping this below the wrapper covers every package formatting job and
    lane, including callers that do not use run_units. Metadata is local and
    --no-deps, exactly as cargo fmt's target discovery; nothing is compiled.
    """
    if "--" in arguments:
        boundary = arguments.index("--")
        cargo_arguments, rustfmt_arguments = arguments[:boundary], arguments[boundary + 1:]
    else:
        cargo_arguments, rustfmt_arguments = arguments, []
    if any(argument in {"--help", "-h", "--version", "-V"} for argument in cargo_arguments):
        return subprocess.call([*tool, "cargo", "fmt", *arguments], close_fds=False)
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--manifest-path", type=Path, required=True)
    parser.add_argument("-p", "--package", action="extend", nargs="+", default=[])
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("-v", "--verbose", action="store_true")
    parser.add_argument("-q", "--quiet", action="store_true")
    parser.add_argument("--message-format")
    selection = parser.parse_args(cargo_arguments)
    metadata = json.loads(subprocess.check_output(
        [*tool, "cargo", "metadata", "--no-deps", "--format-version", "1",
         "--manifest-path", str(selection.manifest_path)], text=True, close_fds=False,
    ))
    packages = [package for package in metadata["packages"]
                if package["id"] in metadata["workspace_members"]]
    if selection.package:
        packages = [package for package in packages if package["name"] in selection.package]
        missing = set(selection.package) - {package["name"] for package in packages}
        if missing:
            raise FormattingError(f"unknown formatting packages: {', '.join(sorted(missing))}")
    elif not selection.all:
        packages = [package for package in packages
                    if Path(package["manifest_path"]).resolve() == selection.manifest_path.resolve()]
        # A virtual manifest defaults to every workspace member.
        if not packages:
            packages = [package for package in metadata["packages"]
                        if package["id"] in metadata["workspace_members"]]
    repo_cache: dict[Path, tuple[Path, frozenset[Path]]] = {}
    extra = [(package, included_sources(package, repo_cache=repo_cache)) for package in packages]
    # cargo.sh's private Cargo home and security attempt are inherited open
    # descriptors. Preserve them through every child, as the shell did.
    status = subprocess.call([*tool, "cargo", "fmt", *arguments], close_fds=False)
    if status:
        return status
    explicit_config = any(
        arg == "--config-path" or arg.startswith("--config-path=") for arg in rustfmt_arguments
    )
    batches: dict[tuple[str, Path | None], list[Path]] = {}
    for package, paths in extra:
        if not paths:
            continue
        repo_root, _ = _repo_inventory(Path(package["manifest_path"]).parent, repo_cache)
        edition = package["edition"]
        for path in paths:
            cfg = None if explicit_config else _nearest_rustfmt_config(path, repo_root)
            batches.setdefault((edition, cfg), []).append(path)
    for (edition, cfg), paths in batches.items():
        base_command = [*tool, "rustfmt", "--edition", edition,
                        *rustfmt_arguments, "--config", "skip_children=true"]
        if cfg is not None:
            base_command.extend(("--config-path", str(cfg)))
        if selection.check and "--check" not in rustfmt_arguments:
            base_command.append("--check")
        for start in range(0, len(paths), 200):
            chunk = [str(p) for p in paths[start:start + 200]]
            status = subprocess.call([*base_command, *chunk], close_fds=False)
            if status:
                return status
    return 0


# The stable root package, the merge-manager daemon's package, which stands
# beside it, and the workspace crates they are built beside.
# `seeddesk-locale` and `seeddesk-printing` are members every repository app
# also compiles through a path dependency, so a hand-run `make -C apps/<id>
# test` formats them through its own `cargo fmt --all`; naming them here is
# what keeps that hand-run check and this gate asking the same question.
# Mutator and a repository app are all built from it, and it is formatted,
# linted and tested beside the root package. `seeddesk-test-seal` seals the
# headless tests off from the host; the root package and the Mutator reach it
# only as a dev-dependency. `seeddesk-atomic-file` is how every package, app
# and shared app crate writes a file, and is checked beside the root package;
# `seeddesk-wait` is how each of them waits for an event instead of sleeping,
# and is checked beside it too. `seeddesk-lock-card` is the lock-screen card
# format the desktop reads and applications publish. `seeddesk-asset-repositories`
# is the Asset Repositories configuration and clone store the Mutator and Settings share,
# checked beside the root package as well; `seeddesk-asset-approvals` is the
# approvals record it re-exports and the broker reads, with its own
# formatting job beside these crates. `seeddesk-workflow` is what only the
# Mutator and the merge-manager daemon use, checked beside the daemon.
# `seeddesk-core` is the code every SeedDesk program shares, which the root
# package, both replaceable processes and the daemon are built from.
# `seeddesk-client-input` owns contact and tablet input shared by application
# clients and the Mutator, and has its own formatting job beside these crates.
# `seeddesk-service-wire`, `seeddesk-host-paths` and `seeddesk-stall-client` are
# the wire formats, host paths and frame-stall reporter the core, the
# replaceable processes and the shared app crates build on;
# `seeddesk-contract-source` is the desktop contract walk the key producer's
# build script and the Mutator share; `seeddesk-performance-support` and
# `seeddesk-proptest` are test-only support. `seeddesk-ui-contract` is the plain
# data the toolkit and the core share and the rule by which text from elsewhere
# is shown on one line, `seeddesk-accessibility-bus` the core's
# D-Bus connection as the accessibility engine's transport, and
# `seeddesk-desktop-contract` the desktop contract key a build carries. Each has
# its own formatting job beside these crates.
# `seeddesk-agent-git` is the one way the Mutator and the Merge Manager run Git
# on a folder an agent can write.
# `seeddesk-scene` and `seeddesk-render` are the unified render engine's scene
# vocabulary and tiered renderer; no runtime package links them yet, so they
# are formatted, linted and tested beside the root package.
# `seeddesk-theme-sdk` and `seeddesk-theme-kit` are what themes' WebAssembly
# modules and generators are written with; no runtime package links them, and
# they are built and tested in checked targets of their own.
# `seeddesk-theme-wasm` compiles those modules, for the renderer to carry.
ROOT_WORKSPACE_PACKAGES = (
    "seeddesk",
    "seeddesk-merge-manager",
    "seeddesk-workflow",
    "seeddesk-locale",
    "seeddesk-printing",
    "seeddesk-filesystem",
    "seeddesk-ui",
    "seeddesk-appearance",
    "seeddesk-text",
    "seeddesk-interaction",
    "seeddesk-accessibility",
    "seeddesk-gpu",
    "seeddesk-scene",
    "seeddesk-render",
    "seeddesk-renderer",
    "seeddesk-theme-sdk",
    "seeddesk-theme-kit",
    "seeddesk-theme-wasm",
    "seeddesk-test-seal",
    "seeddesk-atomic-file",
    "seeddesk-private-text",
    "seeddesk-tool-sandbox",
    "seeddesk-agent-git",
    "seeddesk-wait",
    "seeddesk-sound",
    "seeddesk-pipewire",
    "seeddesk-lock-card",
    "seeddesk-asset-repositories",
    "seeddesk-asset-approvals",
    "seeddesk-protocol-clients",
    "seeddesk-client-input",
    "seeddesk-service-wire",
    "seeddesk-host-paths",
    "seeddesk-contract-source",
    "seeddesk-stall-client",
    "seeddesk-performance-support",
    "seeddesk-proptest",
    "seeddesk-ui-contract",
    "seeddesk-accessibility-bus",
    "seeddesk-desktop-contract",
    "seeddesk-core",
)

# The two replaceable processes, each its own workspace package.
DESKTOP_PACKAGES = (
    "seeddesk-desktop",
    "seeddesk-portal-service",
    "seeddesk-shell-paint",
    "seeddesk-shell-workspace",
    "seeddesk-window-policy",
    "seeddesk-shell-status",
    "seeddesk-session-policy",
    "seeddesk-shell-accessibility",
    "seeddesk-shell-notifications",
    "seeddesk-shell-capture",
    "seeddesk-storage-services",
    "seeddesk-private-bus",
    "seeddesk-desktop-applications",
    "seeddesk-portal-policy",
    "seeddesk-desktop-input",
    "seeddesk-portal-contract",
)
MUTATOR_PACKAGES = (
    "seeddesk-mutator",
    "seeddesk-mutator-backend",
    "seeddesk-mutator-locale",
    "seeddesk-mutator-paint",
    "seeddesk-mutator-test-jobs",
)

ROOT_WORKSPACE_LABEL = "the root workspace"
DESKTOP_LABEL = "the desktop generation package"
MUTATOR_LABEL = "the Mutator package"


@dataclass(frozen=True)
class FormattingUnit:
    """One `cargo fmt` invocation over one manifest's named packages.

    An empty `packages` formats exactly the manifest's own package, which is
    what a shared application crate rooting its own workspace needs: naming no
    package and passing no `--all` never reaches a sibling crate or the root
    `seeddesk-ui` it may depend on.
    """

    label: str
    manifest: Path
    packages: tuple[str, ...]
    target_directory: Path


def cargo_format_command(
    wrapper: Path, unit: FormattingUnit, *, check: bool
) -> list[str]:
    """The trusted Cargo command that writes, or checks, one unit."""

    command = [
        os.fspath(wrapper),
        "--manifest-path",
        os.fspath(unit.manifest),
        "--target-dir",
        os.fspath(unit.target_directory),
        "fmt",
    ]
    for package in unit.packages:
        command.extend(("-p", package))
    if check:
        command.extend(("--", "--check"))
    return command


def _fmt_tool_stamp(root: Path, wrapper: Path) -> str | None:
    """Stable stamp covering the pinned rustfmt binary, this script, and wrapper."""
    try:
        import rust_toolchain
        toolchain = rust_toolchain.checkout_toolchain(root)
        version = subprocess.check_output(
            [*rust_toolchain.rustup_command("run", toolchain, "rustfmt", "--version")],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=15,
        ).strip()
        hasher = hashlib.sha256()
        hasher.update(version.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(Path(__file__).resolve().read_bytes())
        hasher.update(b"\0")
        hasher.update(wrapper.resolve().read_bytes())
        toolchain_file = root / "rust-toolchain.toml"
        if toolchain_file.is_file():
            hasher.update(b"\0")
            hasher.update(toolchain_file.read_bytes())
        return hasher.hexdigest()
    except Exception:  # noqa: BLE001 - memoization is a pure optimization; fail open to uncached fmt
        return None


class _WriteMemoIndex:
    """Sound per-unit write memoization state for `make fmt` (never used for --check)."""

    def __init__(self, root: Path, target_directory: Path, wrapper: Path) -> None:
        self.tool_stamp = _fmt_tool_stamp(root, wrapper)
        self.memo_dir = target_directory / "seeddesk-fmt-memo" / "v1"
        self._repo_cache: dict[Path, tuple[Path, frozenset[Path]]] = {}
        self._pkg_manifests_by_repo: dict[Path, dict[str, Path]] = {}
        self._files_by_manifest: dict[Path, dict[Path, list[Path]]] = {}
        self._lock = threading.Lock()

    def _index_repo(self, directory: Path) -> tuple[Path, dict[str, Path], dict[Path, list[Path]]]:
        with self._lock:
            repo_root, sources = _repo_inventory(directory, self._repo_cache)
            if repo_root not in self._pkg_manifests_by_repo:
                pkg_map: dict[str, Path] = {}
                manifests: set[Path] = set()
                for path in sources:
                    if path.name != "Cargo.toml":
                        continue
                    rel = path.relative_to(repo_root)
                    if any(part in {"third-party", "vendor", "target", ".artifacts"} for part in rel.parts):
                        continue
                    if not path.is_file():
                        continue
                    manifests.add(path)
                    try:
                        doc = tomllib.loads(path.read_text(encoding="utf-8"))
                    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
                        continue
                    pkg = doc.get("package")
                    if isinstance(pkg, dict) and isinstance(pkg.get("name"), str):
                        pkg_map[pkg["name"]] = path
                by_manifest: dict[Path, list[Path]] = {}
                for path in sources:
                    if path.suffix != ".rs" and path.name not in {"Cargo.toml", "rustfmt.toml", ".rustfmt.toml"}:
                        continue
                    rel = path.relative_to(repo_root)
                    if any(part in {"third-party", "vendor", "target", ".artifacts"} for part in rel.parts):
                        continue
                    if not path.is_file():
                        continue
                    cur = path.parent
                    owner = None
                    while True:
                        candidate = cur / "Cargo.toml"
                        if candidate in manifests:
                            owner = candidate
                            break
                        if cur == repo_root or cur.parent == cur:
                            break
                        cur = cur.parent
                    if owner is not None:
                        by_manifest.setdefault(owner, []).append(path)
                for paths in by_manifest.values():
                    paths.sort()
                self._pkg_manifests_by_repo[repo_root] = pkg_map
                self._files_by_manifest[repo_root] = by_manifest
            return repo_root, self._pkg_manifests_by_repo[repo_root], self._files_by_manifest[repo_root]

    def unit_files(self, unit: FormattingUnit) -> list[Path] | None:
        if self.tool_stamp is None:
            return None
        try:
            manifest = unit.manifest.resolve()
            repo_root, pkg_map, by_manifest = self._index_repo(manifest.parent)
        except (OSError, subprocess.SubprocessError):
            return None
        owned_manifests: set[Path] = {manifest}
        for pkg in unit.packages:
            pkg_manifest = pkg_map.get(pkg)
            if pkg_manifest is None:
                return None
            owned_manifests.add(pkg_manifest)
        collected: set[Path] = set()
        for owned in owned_manifests:
            collected.update(by_manifest.get(owned, ()))
            if owned.is_file():
                collected.add(owned)
            cur = owned.parent
            while True:
                for cfg_name in ("rustfmt.toml", ".rustfmt.toml"):
                    cfg = cur / cfg_name
                    if cfg.is_file():
                        collected.add(cfg)
                if cur == repo_root or cur.parent == cur:
                    break
                cur = cur.parent
        return sorted(collected)

    def digest(self, unit: FormattingUnit, files: list[Path]) -> str | None:
        if self.tool_stamp is None:
            return None
        hasher = hashlib.sha256()
        hasher.update(self.tool_stamp.encode("ascii"))
        hasher.update(b"\0")
        hasher.update(os.fspath(unit.manifest.resolve()).encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(",".join(unit.packages).encode("utf-8"))
        for path in files:
            try:
                data = path.read_bytes()
            except OSError:
                return None
            hasher.update(b"\0")
            hasher.update(os.fspath(path).encode("utf-8"))
            hasher.update(b"\0")
            hasher.update(hashlib.sha256(data).digest())
        return hasher.hexdigest()

    def memo_path(self, unit: FormattingUnit) -> Path:
        unit_id = hashlib.sha256(
            f"{unit.manifest.resolve()}|{','.join(unit.packages)}".encode("utf-8")
        ).hexdigest()[:32]
        return self.memo_dir / f"{unit_id}.json"

    def is_hit(self, unit: FormattingUnit, digest: str) -> bool:
        path = self.memo_path(unit)
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return False
        return isinstance(doc, dict) and doc.get("schema") == _FMT_MEMO_SCHEMA and doc.get("digest") == digest

    def record(self, unit: FormattingUnit, digest: str) -> None:
        try:
            self.memo_dir.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(
                self.memo_path(unit),
                json.dumps({"schema": _FMT_MEMO_SCHEMA, "digest": digest}) + "\n",
                encoding="utf-8",
            )
        except OSError:
            pass


def run_units(
    units: tuple[FormattingUnit, ...],
    wrapper: Path,
    *,
    check: bool,
    announce=None,
    workers: int = 1,
    memo_root: Path | None = None,
    memo_target: Path | None = None,
) -> None:
    """Write, or check, every unit through SeedDesk's trusted Cargo.

    `announce` is called with each unit immediately before that unit's Cargo
    starts, so a fleet of them says where it is while it runs rather than
    afterwards. Naming them all up front reads as a plan and leaves a stalled
    or slow selection indistinguishable from every other one.

    When `workers > 1` (used by `make fmt` write mode over disjoint manifests),
    units execute concurrently with synchronized announcements. When
    `memo_root` and `memo_target` are set in write mode (`not check`), units
    whose exact toolchain/config/source digest matches the last clean write
    are skipped safely.
    """

    required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required_value not in {None, "1"}:
        raise FormattingError("the dependency-security attempt requirement is malformed")
    try:
        pass_fds = inherited_attempt_descriptors(required=required_value == "1")
    except AttemptError as error:
        raise FormattingError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error

    memo = (
        _WriteMemoIndex(memo_root, memo_target, wrapper)
        if not check and memo_root is not None and memo_target is not None
        else None
    )
    announce_lock = threading.Lock()

    def run_one(unit: FormattingUnit) -> None:
        if memo is not None and len(unit.packages) > 1:
            dirty_entries: list[tuple[str, FormattingUnit, list[Path] | None]] = []
            for pkg in unit.packages:
                sub_unit = replace(unit, label=f"{unit.label} ({pkg})", packages=(pkg,))
                sub_files = memo.unit_files(sub_unit)
                if sub_files is None:
                    dirty_entries.append((pkg, sub_unit, None))
                    continue
                pre = memo.digest(sub_unit, sub_files)
                if pre is None or not memo.is_hit(sub_unit, pre):
                    dirty_entries.append((pkg, sub_unit, sub_files))
            if not dirty_entries:
                return
            if announce is not None:
                with announce_lock:
                    announce(unit)
            narrowed = replace(unit, packages=tuple(pkg for pkg, _, _ in dirty_entries))
            command = cargo_format_command(wrapper, narrowed, check=check)
            try:
                subprocess.run(
                    command, cwd=unit.manifest.parent, check=True, pass_fds=pass_fds
                )
            except subprocess.CalledProcessError as error:
                raise FormattingError(
                    f"{unit.label} formatting failed with status {error.returncode}"
                ) from error
            for _pkg, sub_unit, sub_files in dirty_entries:
                if sub_files is not None:
                    post = memo.digest(sub_unit, sub_files)
                    if post is not None:
                        memo.record(sub_unit, post)
            return
        files = memo.unit_files(unit) if memo is not None else None
        if memo is not None and files is not None:
            pre_digest = memo.digest(unit, files)
            if pre_digest is not None and memo.is_hit(unit, pre_digest):
                return
        if announce is not None:
            with announce_lock:
                announce(unit)
        command = cargo_format_command(wrapper, unit, check=check)
        try:
            subprocess.run(
                command, cwd=unit.manifest.parent, check=True, pass_fds=pass_fds
            )
        except subprocess.CalledProcessError as error:
            raise FormattingError(
                f"{unit.label} formatting failed with status {error.returncode}"
            ) from error
        if memo is not None and files is not None:
            post_digest = memo.digest(unit, files)
            if post_digest is not None:
                memo.record(unit, post_digest)

    max_workers = max(1, min(workers, len(units))) if not check else 1
    if max_workers <= 1 or len(units) <= 1:
        for unit in units:
            run_one(unit)
        return

    with ThreadPoolExecutor(max_workers=max_workers) as executor:
        futures = [executor.submit(run_one, unit) for unit in units]
        first_error: Exception | None = None
        for future in as_completed(futures):
            try:
                future.result()
            except Exception as error:  # noqa: BLE001
                if first_error is None:
                    first_error = error
        if first_error is not None:
            raise first_error


def _catalog():
    """The app catalog's structural package discovery, imported on demand.

    `app_catalog` imports this module for the command above, so importing it
    back at module scope would be a cycle. Nothing here needs the catalog until
    a caller asks about application packages.
    """

    import app_catalog

    return app_catalog


def _discovered(describe: str, discover):
    """Run one catalog discovery, reporting its refusal as a formatting one."""

    catalog = _catalog()
    try:
        return discover(catalog)
    except catalog.CatalogError as error:
        raise FormattingError(f"cannot decide what to format for {describe}: {error}") from error


def root_workspace_unit(root: Path, target_directory: Path) -> FormattingUnit:
    return FormattingUnit(
        label=ROOT_WORKSPACE_LABEL,
        manifest=root / "Cargo.toml",
        packages=ROOT_WORKSPACE_PACKAGES,
        target_directory=target_directory,
    )


def desktop_unit(root: Path, target_directory: Path) -> FormattingUnit:
    return FormattingUnit(
        label=DESKTOP_LABEL,
        manifest=root / "Cargo.toml",
        packages=DESKTOP_PACKAGES,
        target_directory=target_directory,
    )


def mutator_unit(root: Path, target_directory: Path) -> FormattingUnit:
    return FormattingUnit(
        label=MUTATOR_LABEL,
        manifest=root / "Cargo.toml",
        packages=MUTATOR_PACKAGES,
        target_directory=target_directory,
    )


def shared_app_units(root: Path, target_directory: Path) -> tuple[FormattingUnit, ...]:
    """Every shared application crate, one unit each."""

    catalog = _catalog()
    shared_target = catalog.shared_app_target_directory(target_directory)
    packages = _discovered(
        "the shared application crates", lambda catalog: catalog.shared_app_packages(root)
    )
    return tuple(
        FormattingUnit(
            label=f"shared app crate {package.name!r}",
            manifest=package.manifest,
            packages=(),
            target_directory=shared_target,
        )
        for package in packages
    )


def app_unit(target_directory: Path, app) -> FormattingUnit:
    """All and only the packages one application workspace owns."""

    catalog = _catalog()
    owned = _discovered(
        f"app {app.identifier!r}", lambda catalog: catalog.app_owned_packages(app)
    )
    return FormattingUnit(
        label=f"app {app.identifier!r}",
        manifest=app.cargo_manifest,
        packages=tuple(package.name for package in owned),
        target_directory=catalog.app_target_directory(target_directory, app),
    )


def application_units(root: Path, target_directory: Path) -> tuple[FormattingUnit, ...]:
    """Every shared application crate and every catalogued application, the
    apps of the asset repositories the host names among them
    (`scripts/app_location.py`), whose own checkouts it formats."""

    apps = _discovered(
        "every catalogued application", lambda catalog: catalog.load_every_app(root)
    )
    return (
        *shared_app_units(root, target_directory),
        *(app_unit(target_directory, app) for app in apps),
    )


def units_to_write(root: Path, target_directory: Path) -> tuple[FormattingUnit, ...]:
    """Every package the gate checks the formatting of."""

    import native_programs
    native = tuple(FormattingUnit(label=f"native program {program.id!r}",
        manifest=root / program.manifest, packages=native_programs.workspace_packages(root, program), target_directory=target_directory / "native" / program.id)
        for program in native_programs.load(root) if program.manifest != "Cargo.toml")
    return (
        root_workspace_unit(root, target_directory),
        desktop_unit(root, target_directory),
        mutator_unit(root, target_directory),
        *native,
        *application_units(root, target_directory),
    )


def merged_for_writing(
    units: tuple[FormattingUnit, ...],
) -> tuple[FormattingUnit, ...]:
    """Collapse units sharing one manifest and target into one invocation.

    The three root-workspace units are three selections of one workspace, so
    writing them is one `cargo fmt` naming six packages rather than three
    that each re-read the same manifest. Applications and shared crates own
    distinct manifests and are never merged.
    """

    merged: dict[tuple[str, str], FormattingUnit] = {}
    labels: dict[tuple[str, str], list[str]] = {}
    order: list[tuple[str, str]] = []
    for unit in units:
        identity = (os.fspath(unit.manifest), os.fspath(unit.target_directory))
        existing = merged.get(identity)
        if existing is None:
            merged[identity] = unit
            labels[identity] = [unit.label]
            order.append(identity)
            continue
        if not existing.packages or not unit.packages:
            # A unit naming no package formats its manifest's own package, so
            # it cannot be widened by adding names to it.
            raise FormattingError(
                f"{existing.label} and {unit.label} share a manifest but not a selection"
            )
        labels[identity].append(unit.label)
        merged[identity] = replace(
            existing,
            packages=tuple(sorted(set(existing.packages) | set(unit.packages))),
        )
    return tuple(
        replace(merged[identity], label=_joined(labels[identity])) for identity in order
    )


def _joined(labels: list[str]) -> str:
    if len(labels) == 1:
        return labels[0]
    return ", ".join(labels[:-1]) + f" and {labels[-1]}"


def _describe(units: tuple[FormattingUnit, ...], root: Path) -> str:
    return json.dumps(
        [
            {
                "label": unit.label,
                "manifest": os.path.relpath(unit.manifest, root),
                "packages": list(unit.packages),
                "target_directory": os.path.relpath(unit.target_directory, root),
            }
            for unit in units
        ],
        indent=2,
    )


def main() -> int:
    if sys.argv[1:2] == ["cargo-fmt"]:
        # cargo.sh passes its trusted tool prefix, a delimiter, then Cargo's
        # original arguments. Its optional argv[0] launcher stays intact.
        try:
            boundary = sys.argv.index("--", 2)
            return format_with_includes(sys.argv[2:boundary], sys.argv[boundary + 1:])
        except (FormattingError, OSError, ValueError, subprocess.CalledProcessError) as error:
            print(f"SeedDesk formatting: {error}", file=sys.stderr)
            return 1
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("write", "check", "describe"))
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--target-directory", type=Path)
    parser.add_argument("--wrapper", type=Path)
    parser.add_argument("--no-cache", action="store_true",
                        help="bypass per-unit write memoization and run rustfmt on every selection")
    arguments = parser.parse_args()

    root = arguments.root.resolve()
    target_directory = (
        arguments.target_directory.resolve()
        if arguments.target_directory is not None
        else root / "target"
    )
    wrapper = (
        arguments.wrapper.resolve()
        if arguments.wrapper is not None
        else root / "scripts" / "cargo.sh"
    )

    try:
        units = units_to_write(root, target_directory)
        if arguments.operation == "describe":
            print(_describe(units, root))
            return 0
        if arguments.operation == "write":
            units = merged_for_writing(units)
            if not units:
                print("Nothing selected to format.")
                return 0
            write_workers = min(8, os.cpu_count() or 1)
            run_units(
                units,
                wrapper,
                check=False,
                announce=lambda unit: print(f"Formatting {unit.label}.", flush=True),
                workers=write_workers,
                memo_root=None if arguments.no_cache else root,
                memo_target=None if arguments.no_cache else target_directory,
            )
            print("Every Rust package the authoritative gate checks is formatted.")
            return 0
        print(f"Checking the formatting of {len(units)} Cargo selections.")
        run_units(units, wrapper, check=True)
        print("Formatting is correct for every package the gate checks.")
        return 0
    except FormattingError as error:
        print(f"SeedDesk formatting: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
