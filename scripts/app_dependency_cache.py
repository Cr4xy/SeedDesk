#!/usr/bin/env python3
"""Seed isolated app targets with completed ordinary registry library units.

This is deliberately a smaller contract than a general rustc cache: no local
packages, build scripts, procedural macros, native links, tests or executables,
and none of their dependent packages. Cargo still runs the exact requested
command and checks every fingerprint. No test or security receipt lives here.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tarfile
import tomllib
from contextlib import contextmanager

from app_test_plan import PlanError, _graph_fingerprint, _locked_packages
from lock_context import (
    LockMode, LockPurpose, LockProvenance, acquire_flock, describe_lock,
    publish_exclusive_context,
)
import atomic_file
import rust_toolchain

SCHEMA = 1
MAX_FILE_BYTES = 128 * 1024 * 1024
MAX_UNIT_BYTES = 512 * 1024 * 1024
#: The exact release `scripts/cargo.sh` names in `rustup run <release> cargo`,
#: as `rust-toolchain.toml` pins it.
RELEASE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+\Z")
SAFE_NAME = re.compile(r"[A-Za-z0-9_-]+\Z")
UNIT_NAME = re.compile(r"[A-Za-z0-9_-]+-[0-9a-f]{16}\Z")


def digest(value: object) -> str:
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def file_hash(path: Path) -> str:
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_FILE_BYTES:
        raise ValueError("cache input is not a bounded regular file")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def source_identity(directory: Path, checksum: str) -> str:
    """Hash actual registry bytes as well as their locked archive identity.

    Cargo treats extracted registry sources as immutable. Verify every file
    against its locked crate archive and reject added inputs too; this cache does
    not silently extend that assumption to a modified source cache.
    """
    archive = directory.parents[2] / "cache" / directory.parent.name / f"{directory.name}.crate"
    if file_hash(archive.resolve(strict=True)) != checksum:
        raise ValueError("registry archive identity differs from the lock")
    expected = {}
    total = 0
    with tarfile.open(archive, "r:gz") as stream:
        for member in stream:
            if member.isdir():
                continue
            total += member.size
            relative = Path(member.name).relative_to(directory.name).as_posix()
            if (not member.isfile() or ".." in Path(relative).parts or relative in expected
                    or total > MAX_UNIT_BYTES or len(expected) >= 10000):
                raise ValueError("registry archive has unsupported entries")
            content = stream.extractfile(member)
            if content is None:
                raise ValueError("registry archive file is unavailable")
            with content:
                expected[relative] = hashlib.file_digest(content, "sha256").hexdigest()
    found = {}
    generated = {}
    for path in directory.rglob("*"):
        if path.is_symlink():
            raise ValueError("registry source contains a symbolic link")
        if path.is_dir():
            continue
        relative = path.relative_to(directory).as_posix()
        if relative in {".cargo-checksum.json", ".cargo-ok"} and relative not in expected:
            generated[relative] = file_hash(path)
            continue
        actual_hash = file_hash(path)
        source = path.read_bytes() if path.suffix == ".rs" else b""
        # A full // line cannot contain active Rust, even if it starts inside
        # a multiline literal/comment, provided it cannot close either one.
        source = b"\n".join(line for line in source.splitlines()
                            if not (line.lstrip().startswith(b"//") and b'"' not in line
                                    and b"'" not in line and b"*/" not in line))
        if re.search(rb"\b(?:link|include|asm|global_asm)\b", source):
            # A deliberately conservative token check (ambiguous comments count too).
            # Cargo's `links` field alone cannot rule out #[link], exported
            # declarative macros emitting it, generated Rust or assembler
            # directives which read native inputs outside rustc dep-info.
            raise ValueError("registry source has unsupported native or generated-code inputs")
        found[relative] = actual_hash
    if found != expected:
        raise ValueError("registry source bytes differ from their checksums")
    return digest({"archive": checksum, "files": found, "generated": generated})


def eligible_graphs(root: Path, manifest: Path, metadata: dict, context: object) -> dict[str, dict]:
    """Use the existing exact closure identity, then narrow it to pure libraries."""
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    locked = _locked_packages(manifest)
    profiles = tomllib.loads(manifest.read_text()).get("profile", {})
    sources: dict[str, str] = {}
    eligible: dict[str, dict] = {}
    for package_id, package in packages.items():
        pending = [package_id]
        reached = set()
        while pending:
            current = pending.pop()
            if current in reached:
                continue
            reached.add(current)
            item = packages[current]
            if (
                item["source"] != "registry+https://github.com/rust-lang/crates.io-index"
                or item.get("links") is not None
                or any("custom-build" in target["kind"] or "proc-macro" in target["kind"]
                       for target in item["targets"])
            ):
                break
            pending.extend(edge["pkg"] for edge in nodes[current]["deps"])
        else:
            libraries = [target for target in package["targets"] if target["kind"] == ["lib"]]
            if len(libraries) != 1 or libraries[0]["crate_types"] != ["lib"]:
                continue
            name = package["name"]
            if not SAFE_NAME.fullmatch(name) or not SAFE_NAME.fullmatch(libraries[0]["name"]):
                continue
            try:
                for current in reached:
                    if current not in sources:
                        item = packages[current]
                        record = locked[(item["name"], item["version"], item["source"])]
                        sources[current] = source_identity(Path(item["manifest_path"]).parent, record["checksum"])
                key = digest({
                    "schema": SCHEMA, "context": context,
                    "graph": _graph_fingerprint(package_id, nodes, packages, locked, root, profiles),
                    "sources": {current: sources[current] for current in sorted(reached)},
                })
                eligible[package_id] = {"key": key, "package": name, "library": libraries[0]["name"],
                                        "source_directories": [packages[current]["manifest_path"].rsplit("/", 1)[0]
                                                               for current in reached]}
            except (OSError, ValueError, KeyError, tarfile.TarError):
                continue
    return {name: entry for name, entry in eligible.items() if entry}


def cargo_command(toolchain: str) -> list[str]:
    """`rustup run <toolchain> cargo`, the start of every command this caches."""

    return rust_toolchain.rustup_command("run", toolchain, "cargo")


def unobserved(command: list[str]) -> list[str]:
    """The Cargo command itself, seen through the observational wrapper."""

    observer = ["/usr/bin/python3", "-B", str(Path(__file__).with_name("build_cache.py"))]
    if (command[:3] == observer and len(command) > 8
            and command[3] == "--root" and command[5] == "--target" and command[7] == "--"):
        # The observational wrapper leaves the compilation selection intact.
        # Keep the optional app copying cache's original eligibility decision.
        return command[8:]
    return command


def cargo_invocation(command: list[str]) -> tuple[str, list[str]] | None:
    """The exact release and the Cargo arguments of a `rustup run <release>
    cargo` command through the protected selector, or `None` for any other
    command."""

    command = unobserved(command)
    try:
        start = rust_toolchain.rustup_command("run")
    except rust_toolchain.SelectorUnavailable:
        return None
    toolchain = len(start)
    if len(command) < toolchain + 2 or command[:toolchain] != start or command[toolchain + 1] != "cargo":
        return None
    if not RELEASE.match(command[toolchain]):
        return None
    return command[toolchain], command[toolchain + 2:]


def cargo_toolchain(command: list[str]) -> str | None:
    """The exact release a Cargo command runs under, or `None` for any other
    command."""

    invocation = cargo_invocation(command)
    return None if invocation is None else invocation[0]


def supported_command(command: list[str]) -> bool:
    # Optional optimization only. New features, profiles, targets, config or
    # rustc flags fall back until their metadata selection is modeled here.
    invocation = cargo_invocation(command)
    if invocation is None:
        return False
    args = list(invocation[1])
    if not args or args[0] not in {"build", "test", "clippy"}:
        return False
    args = args[1:]
    while args:
        argument = args.pop(0)
        if argument in {"--locked", "--release", "--all-targets", "--no-run", "--timings", "--workspace"}:
            continue
        if argument in {"--manifest-path", "-p"} and args:
            args.pop(0)
            continue
        if argument == "--" and args == ["-D", "warnings"]:
            return True
        return False
    return True


def inherited_jobserver_descriptors() -> tuple[int, ...]:
    """Keep Cargo's real token pipe across this intermediate Python supervisor."""
    match = re.search(r"(?:^| )--jobserver-auth=([0-9]+),([0-9]+)(?: |$)", os.environ.get("CARGO_MAKEFLAGS", ""))
    if match is None:
        return ()
    descriptors = tuple(map(int, match.groups()))
    for descriptor in descriptors:
        if not stat.S_ISFIFO(os.fstat(descriptor).st_mode):
            raise ValueError("the inherited Cargo jobserver is not a token pipe")
    return descriptors


def context_identity(root: Path, toolchain: str) -> dict:
    descriptors = inherited_jobserver_descriptors()
    def probe(*args: str) -> str:
        return subprocess.check_output(rust_toolchain.rustup_command("run", toolchain, *args),
                                       text=True, timeout=15, pass_fds=descriptors).strip()
    rustc = subprocess.check_output(rust_toolchain.rustup_command("which", "--toolchain", toolchain, "rustc"),
                                    text=True, timeout=15).strip()
    # There are no build scripts/native inputs in an eligible closure. Cargo's
    # fingerprint adds actual rustflags/profile/config/target and dependency
    # unit hashes. Keep the wrapper policy, compiler and sanitized environment
    # here too. Package environment values are bound by the source manifest;
    # other env! uses are refused when publishing below.
    return {
        "rustc": probe("rustc", "-vV"), "cargo": probe("cargo", "-vV"),
        "compiler": file_hash(Path(rustc)),
        "toolchain_distribution": file_hash(Path(rustc).parents[1] / "lib/rustlib/multirust-channel-manifest.toml"),
        "wrapper": file_hash(root / "scripts/cargo.sh"),
        "cache_view": file_hash(root / "scripts/cargo_cache_view.py"),
        "graph_helper": file_hash(root / "scripts/app_test_plan.py"),
        "helper": file_hash(Path(__file__)),
        "environment": {name: os.environ.get(name) for name in
                        ("CARGO_INCREMENTAL", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTUP_TOOLCHAIN", "LANG", "LC_ALL")},
        "registry_view": os.environ.get("CARGO_HOME"),
    }


def unit_files(target: Path, profile: str, unit: Path, entry: dict) -> list[Path]:
    """Require a successful library fingerprint and only relocatable inputs."""
    library = entry["library"]
    stem = f"lib-{library}"
    if unit.name == "fingerprint" and len(unit.parents) >= 3 and unit.parents[2].name == "build":
        suffix = unit.parent.name
        artifacts_dir = unit.parent / "out"
    else:
        suffix = unit.name.rsplit("-", 1)[1]
        artifacts_dir = target / profile / "deps"
    allowed = {stem, f"{stem}.json", f"dep-{stem}", "invoked.timestamp"}
    files = list(unit.iterdir())
    if {path.name for path in files} != allowed:
        # In particular, never copy diagnostics with target-specific paths.
        raise ValueError("unit is incomplete or has unsupported outputs")
    fingerprint = json.loads((unit / f"{stem}.json").read_text())
    if fingerprint["rustflags"] != [] or not (unit / stem).read_text().strip():
        raise ValueError("unit has non-default compiler inputs")
    depinfo = artifacts_dir / f"{library}-{suffix}.d"
    lines = depinfo.read_text().splitlines()
    if not any(": " in line and line.split(": ", 1)[1].strip() for line in lines):
        raise ValueError("unit has no source dependency evidence")
    for line in lines:
        if line.startswith("# env-dep:"):
            if not line.removeprefix("# env-dep:").startswith("CARGO_PKG_"):
                raise ValueError("unit embeds a non-package environment input")
        elif ": " in line:
            # Registry source paths are ASCII/no-space Cargo cache paths on
            # supported hosts. Refuse richer dep-info syntax rather than guess.
            for source in line.split(": ", 1)[1].split():
                if "\\" in source or ".." in Path(source).parts or not any(source.startswith(directory + "/")
                                               for directory in entry["source_directories"]):
                    raise ValueError("unit reads outside its verified registry closure")
    outputs = [artifacts_dir / f"lib{library}-{suffix}{extension}"
               for extension in (".rlib", ".rmeta")]
    outputs = [path for path in outputs if path.is_file()]
    if not outputs:
        raise ValueError("unit has no library artifact")
    return files + outputs


def invocation_stamps(target: Path) -> dict[str, tuple[int, int, int]]:
    result = {}
    for profile in ("debug", "release"):
        for path in (
            *(target / profile / ".fingerprint").glob("*/invoked.timestamp"),
            *(target / profile / "build").glob("*/*/fingerprint/invoked.timestamp"),
        ):
            info = path.stat()
            result[path.parent.relative_to(target).as_posix()] = (info.st_ino, info.st_mtime_ns, info.st_ctime_ns)
    return result


def publish(cache: Path, target: Path, eligible: dict[str, dict],
            before: dict[str, tuple[int, int, int]]) -> int:
    published = 0
    for identity, entry in eligible.items():
        name = entry.get("package", identity)
        for profile in ("debug", "release"):
            units = [
                (unit, unit.name)
                for unit in sorted((target / profile / ".fingerprint").glob(f"{name}-*"))
                if UNIT_NAME.fullmatch(unit.name)
            ]
            units.extend(
                (unit, f"{name}-{unit.parent.name}")
                for unit in sorted((target / profile / "build" / name).glob("*/fingerprint"))
                if UNIT_NAME.fullmatch(f"{name}-{unit.parent.name}")
            )
            for unit, unit_name in units:
                destination = cache / entry["key"] / profile / unit_name
                if destination.exists():
                    continue
                temporary = None
                try:
                    stamp = (unit / "invoked.timestamp").stat()
                    if before.get(unit.relative_to(target).as_posix()) == (stamp.st_ino, stamp.st_mtime_ns, stamp.st_ctime_ns):
                        # Existing targets can contain units from older graphs,
                        # profiles or compilers. Only this call's compilations
                        # can establish new cache provenance for these inputs.
                        continue
                    files = unit_files(target, profile, unit, entry)
                    if sum(path.stat().st_size for path in files) > MAX_UNIT_BYTES:
                        continue
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    temporary = Path(tempfile.mkdtemp(prefix=".populate-", dir=destination.parent))
                    records = {}
                    for path in files:
                        relative = path.relative_to(target).as_posix()
                        copied = temporary / relative
                        copied.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(path, copied)
                        records[relative] = file_hash(copied)
                        copied.chmod(0o444)
                    atomic_file.write_text(temporary / "unit.json", json.dumps(records, sort_keys=True))
                    (temporary / "unit.json").chmod(0o444)
                    # Unique private staging; only a complete directory is visible.
                    # Concurrent producers race this rename, never mutate a winner.
                    temporary.rename(destination)
                    temporary = None
                    published += 1
                except (OSError, ValueError, KeyError):
                    continue
                finally:
                    if temporary is not None:
                        shutil.rmtree(temporary)
    return published


def hydrate(cache: Path, target: Path, eligible: dict[str, dict]) -> int:
    installed = 0
    for entry in eligible.values():
        for profile in ("debug", "release"):
            for source in sorted((cache / entry["key"] / profile).glob("*")):
                if not UNIT_NAME.fullmatch(source.name) or source.is_symlink():
                    continue
                temporary = None
                try:
                    records = json.loads((source / "unit.json").read_text())
                    if not isinstance(records, dict) or len(records) > 6:
                        raise ValueError("cache manifest is malformed")
                    library = entry["library"]
                    package_name, suffix = source.name.rsplit("-", 1)
                    fingerprint_names = {f"lib-{library}", f"lib-{library}.json", f"dep-lib-{library}", "invoked.timestamp"}
                    layouts = (
                        (
                            target / profile / ".fingerprint" / source.name,
                            f"{profile}/.fingerprint/{source.name}/",
                            {f"{profile}/deps/lib{library}-{suffix}{ext}" for ext in (".rlib", ".rmeta")},
                        ),
                        (
                            target / profile / "build" / package_name / suffix / "fingerprint",
                            f"{profile}/build/{package_name}/{suffix}/fingerprint/",
                            {f"{profile}/build/{package_name}/{suffix}/out/lib{library}-{suffix}{ext}" for ext in (".rlib", ".rmeta")},
                        ),
                    )
                    matched = None
                    for candidate_fp, expected_fp, expected_lib in layouts:
                        expected = {expected_fp + name for name in fingerprint_names}
                        if (expected <= records.keys() and records.keys() <= expected | expected_lib
                                and records.keys() & expected_lib):
                            matched = (candidate_fp, expected_fp)
                            break
                    if matched is None:
                        raise ValueError("cache manifest does not describe one library unit")
                    fingerprint, expected_fingerprint = matched
                    if fingerprint.exists():
                        continue
                    if sum((source / relative).stat().st_size for relative in records) > MAX_UNIT_BYTES:
                        raise ValueError("cache unit exceeds the size limit")
                    # Validate the complete immutable snapshot before changing a target.
                    for relative, checksum in records.items():
                        if file_hash(source / relative) != checksum:
                            raise ValueError("cache artifact checksum mismatch")
                    fingerprint.parent.mkdir(parents=True, exist_ok=True)
                    temporary = Path(tempfile.mkdtemp(prefix=".hydrate-", dir=fingerprint.parent))
                    for relative in records:
                        if relative.startswith(expected_fingerprint):
                            shutil.copy2(source / relative, temporary / Path(relative).name)
                        else:
                            output = target / relative
                            output.parent.mkdir(parents=True, exist_ok=True)
                            staged = temporary / output.name
                            shutil.copy2(source / relative, staged)
                            staged.chmod(0o644)
                            staged.replace(output)
                    for path in temporary.iterdir():
                        path.chmod(0o644)
                    temporary.rename(fingerprint)
                    temporary = None
                    installed += 1
                except (OSError, ValueError, KeyError, TypeError):
                    continue
                finally:
                    if temporary is not None:
                        shutil.rmtree(temporary)
    return installed


@contextmanager
def target_lease(target: Path, root: Path | None = None):
    # Keep the lock outside the Cargo target so `cargo clean` cannot unlink it.
    # With a repository root it lives below `.artifacts/`, which every Mutator
    # broker already knows is generated: a sidecar beside the target instead
    # stood at the worktree root, where the broker's clean-snapshot inspection
    # counted it as an unexpected ignored input and refused the next gate.
    if root is None:
        target.parent.mkdir(parents=True, exist_ok=True)
        path = target.parent / f".{target.name}.seeddesk-app-cargo.lock"
    else:
        locks = root / ".artifacts" / "app-cargo-locks"
        locks.mkdir(parents=True, exist_ok=True)
        path = locks / (hashlib.sha256(os.fsencode(target.resolve())).hexdigest() + ".lock")
    if root is not None and os.environ.get('SEEDDESK_TARGET_LEASE_FD'):
        from build_cache import target_use
        with target_use(root, target) as inherited:
            yield inherited
        return
    descriptor = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        if not acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                             purpose=LockPurpose.ACCEPTANCE_BUILD_LANE):
            print("Waiting for this application's compilation target. Requested purpose=acceptance_build_lane. "
                  f"Published acquisition: {describe_lock(path)}", file=sys.stderr)
            acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=True,
                          purpose=LockPurpose.ACCEPTANCE_BUILD_LANE)
        publish_exclusive_context(descriptor, LockPurpose.ACCEPTANCE_BUILD_LANE,
                                  provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
        yield descriptor
    finally:
        # A compiler/test descendant may still hold this open-file description.
        # Closing our member preserves that lifetime; LOCK_UN would release
        # every inherited member and let maintenance enter a live target.
        os.close(descriptor)


def run(root: Path, manifest: Path, target: Path, cache: Path | None, command: list[str]) -> int:
    with target_lease(target, root) as lease:
        descriptors = tuple(dict.fromkeys((9, lease, *inherited_jobserver_descriptors())))
        eligible = {}
        seeded = 0
        toolchain = cargo_toolchain(command)
        if cache is not None and supported_command(command) and os.environ.get("CARGO_HOME") == "/proc/self/fd/9":
            try:
                result = subprocess.run(cargo_command(toolchain) + ["metadata", "--locked", "--offline", "--format-version", "1", "--manifest-path", str(manifest)],
                                        capture_output=True, text=True, timeout=30, pass_fds=descriptors)
                if result.returncode == 0:
                    eligible = eligible_graphs(root, manifest, json.loads(result.stdout), context_identity(root, toolchain))
                    seeded = hydrate(cache, target, eligible)
            except (OSError, ValueError, KeyError, TypeError, PlanError, subprocess.SubprocessError):
                # Optional cache evidence cannot decide whether or what Cargo runs.
                eligible = {}
        before = {}
        if eligible:
            try:
                before = invocation_stamps(target)
            except OSError:
                eligible = {}
        result = subprocess.run(command, pass_fds=descriptors,
                                env=dict(os.environ, SEEDDESK_TARGET_LEASE_FD=str(lease)))
        published = 0
        if cache is not None and result.returncode == 0:
            try:
                published = publish(cache, target, eligible, before)
            except (OSError, ValueError, KeyError, TypeError):
                pass
        if eligible:
            print(f"App dependency cache: {len(eligible)} compatible registry closures, {seeded} seeded units, {published} published units.", file=sys.stderr)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--target", type=Path, required=True)
    parser.add_argument("--cache", type=Path, help="diagnostic cache location; never acceptance evidence")
    parser.add_argument("--disabled", action="store_true", help="diagnostic baseline; still run the same Cargo command")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    override = os.environ.get("SEEDDESK_APP_DEPENDENCY_CACHE", "")
    if override and override != "disabled":
        Path(override).resolve().relative_to((args.root / ".artifacts").resolve())
    cache = None if args.disabled or override == "disabled" else (
        args.cache or (Path(override) if override else args.root / "target/seeddesk-app-dependency-cache")
    )
    return run(args.root, args.manifest, args.target.resolve(), cache, command)


if __name__ == "__main__":
    raise SystemExit(main())
