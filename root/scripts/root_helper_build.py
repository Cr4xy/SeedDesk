"""Protected inputs for account-built executables installed into the root package.

Only the explicit host installer uses this store. Guest fixtures compile into
separate disposable outputs and never populate it.

A built helper is bound by its receipt to the compiler and native toolchain
that produced it: a build reuses one only while its receipt names the
`rustc -vV` of the compiler it would use now and the installed versions of the
C toolchain that links it (`root/scripts/native_toolchain.py`), and compiles it
again otherwise. Root never runs the account's toolchain to ask what it is: it
takes only a binary whose receipt names its source and its bytes, which the
account's build, run just before package assembly, bound to its toolchain.
"""
from __future__ import annotations

# fixture-dependency: root/scripts/root_helper_build.py
# fixture-dependency: root/rust-toolchain.toml
import hashlib
import itertools
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import stat
import subprocess
import tempfile
import tomllib

import atomic_file
import lock_context
import rust_toolchain
import seeddesk_locations

# A build receipt binds sources, bytes and compiler/native toolchain identity.
RECEIPT = "built-v2.json"
GUEST_RECEIPT = "fixture-receipt.json"
PROBE_TIMEOUT_SECONDS = 60

# Each locked pass examines at most this many store entries and removes at most
# this many tree entries. Interrupted or partial cleanup is resumed next build.
RECLAIM_SCAN = 128
RECLAIM_ENTRIES = 8192
RETAINED = "retained-v1.json"


def existing_predecessor(protected: Path, digest: str, toolchain: str, *,
                         artifact: str = "seeddesk-spawner") -> dict | None:
    """Recover the last complete build when the retention record is missing."""
    previous = None
    newest = -1
    with os.scandir(protected) as entries:
        for entry in itertools.islice(entries, RECLAIM_SCAN):
            if entry.name == digest or not re.fullmatch(r"[0-9a-f]{64}", entry.name) or not entry.is_dir(follow_symlinks=False):
                continue
            directory = Path(entry.path)
            try:
                binary_metadata = (directory / artifact).lstat()
                receipt = directory / "built-v2.json"
                verify(directory, binary_metadata.st_uid)
                verify(directory / artifact, binary_metadata.st_uid, directory=False)
                verify(receipt, binary_metadata.st_uid, directory=False)
                document = json.loads(receipt.read_text())
                if (document.get("source") != entry.name or
                        document.get("binary") != hashlib.sha256((directory / artifact).read_bytes()).hexdigest()):
                    continue
                compiler = document.get("toolchain", {}).get("rustc", "")
                release = re.search(r"^rustc ([0-9]+\.[0-9]+\.[0-9]+)\b", compiler)
                host = re.search(r"^host: ((?:x86_64|aarch64)-unknown-linux-gnu)$", compiler, re.MULTILINE)
                if not (release and host):
                    continue
                if binary_metadata.st_mtime_ns > newest:
                    newest = binary_metadata.st_mtime_ns
                    previous = {"source": entry.name, "toolchain": release[1] + "-" + host[1]}
            except (OSError, ValueError, AttributeError, TypeError):
                continue
    return previous


def reclaim(protected: Path, digest: str, toolchain: str, *,
            store: Path | None = None, artifact: str = "seeddesk-spawner",
            prune_toolchains: bool = True) -> None:
    """Keep the current build and one complete predecessor under build.lock.

    Cleanup is account-only, bounded, descriptor-relative and never follows a
    link. Publication is already complete; a cleanup error cannot undo it.
    """
    build_store = protected if store is None else store
    current = {"source": digest, "toolchain": toolchain}
    try:
        retained = json.loads((build_store / RETAINED).read_text())
        previous = retained.get("previous") if retained.get("current") == current else retained.get("current")
    except (OSError, ValueError, AttributeError):
        previous = existing_predecessor(build_store, digest, toolchain, artifact=artifact)
    if not (isinstance(previous, dict) and re.fullmatch(r"[0-9a-f]{64}", str(previous.get("source")))
            and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-(?:x86_64|aarch64)-unknown-linux-gnu", str(previous.get("toolchain")))):
        previous = None
    atomic_file.write_text(build_store / RETAINED, json.dumps({"current": current, "previous": previous}))
    sources = {digest} | ({previous["source"]} if previous else set())
    compilers = {toolchain} | ({previous["toolchain"]} if previous else set())
    budget = [RECLAIM_ENTRIES]
    targets = [(build_store, sources, lambda name: re.fullmatch(r"[0-9a-f]{64}", name))]
    if prune_toolchains:
        targets.append((protected / "rustup/toolchains", compilers,
                        lambda name: re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-(?:x86_64|aarch64)-unknown-linux-gnu", name)))
    for directory, keep, eligible in targets:
        try:
            descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        except FileNotFoundError:
            continue
        try:
            with os.scandir(descriptor) as entries:
                for entry in itertools.islice(entries, RECLAIM_SCAN):
                    if budget[0] == 0:
                        break
                    try:
                        if entry.name.startswith(".reclaim-") and eligible(entry.name.removeprefix(".reclaim-")):
                            remove_tree(descriptor, entry.name, budget)
                        elif entry.name not in keep and eligible(entry.name):
                            # Remove the cache identity in one rename before a
                            # bounded deletion can leave only part of its tree.
                            # Neither a build nor rustup can reuse that partial
                            # entry after a crash or on the next cleanup pass.
                            garbage = ".reclaim-" + entry.name
                            if os.path.lexists(Path(directory) / garbage):
                                if not remove_tree(descriptor, garbage, budget):
                                    continue
                            os.rename(entry.name, garbage, src_dir_fd=descriptor, dst_dir_fd=descriptor)
                            remove_tree(descriptor, garbage, budget)
                    except FileNotFoundError:
                        # A listing may still carry an entry this pass moved.
                        continue
        finally:
            os.close(descriptor)


def remove_tree(parent: int, name: str, budget: list[int], depth: int = 0) -> bool:
    if budget[0] == 0 or depth > 32:
        return False
    budget[0] -= 1
    metadata = os.stat(name, dir_fd=parent, follow_symlinks=False)
    if not stat.S_ISDIR(metadata.st_mode):
        os.unlink(name, dir_fd=parent)
        return True
    child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
    try:
        os.fchmod(child, stat.S_IMODE(metadata.st_mode) | 0o700)
        with os.scandir(child) as entries:
            for entry in entries:
                if not remove_tree(child, entry.name, budget, depth + 1):
                    return False
    finally:
        os.close(child)
    os.rmdir(name, dir_fd=parent)
    return True


def reclaim_after_build(protected: Path, digest: str, toolchain: str, *,
                        store: Path | None = None, artifact: str = "seeddesk-spawner",
                        prune_toolchains: bool = True) -> None:
    try:
        reclaim(protected, digest, toolchain, store=store, artifact=artifact,
                prune_toolchains=prune_toolchains)
    except OSError as error:
        import sys
        print(f"SeedDesk kept the root-helper build; old build cleanup will retry: {error}", file=sys.stderr)


def verified_bytes(target: Path, receipt: Path, uid: int, digest: str) -> bytes:
    """Pin one binary, validate its descriptor, and hash the bytes we package.

    Never reopen its pathname after verification. Root does not execute the
    account's compiler; the account build records its toolchain in the receipt.
    """
    descriptor = os.open(target, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as binary:
        metadata = os.fstat(binary.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != uid
                or metadata.st_mode & 0o022 or metadata.st_nlink != 1
                or metadata.st_mode & 0o111 == 0):
            raise OSError("unsafe root-helper binary descriptor")
        content = binary.read()
    verify(receipt, uid, directory=False)
    try:
        recorded = json.loads(receipt.read_text())
    except (ValueError, UnicodeError) as error:
        raise OSError("invalid root-helper build receipt") from error
    if (not isinstance(recorded, dict) or recorded.get("source") != digest
            or recorded.get("binary") != hashlib.sha256(content).hexdigest()
            or not isinstance(recorded.get("toolchain"), dict)):
        raise OSError("root-helper binary does not match its source, bytes and toolchain receipt")
    return content


def package_bytes(root: Path, digest: str, recipe, source: str, libraries=(), *,
                  artifact: str = "seeddesk-spawner", subdirectory: str | None = None) -> bytes:
    return build_or_read(root, digest, recipe, source, package=True, libraries=libraries,
                         artifact=artifact, subdirectory=subdirectory)


def account():
    name = os.environ.get("SUDO_USER") if os.geteuid() == 0 else None
    return pwd.getpwnam(name) if name else pwd.getpwuid(os.geteuid())


def verify(path: Path, uid: int, *, directory: bool = True) -> None:
    metadata = path.lstat()
    if (stat.S_ISLNK(metadata.st_mode) or metadata.st_uid != uid
            or metadata.st_mode & 0o022 or (directory and not stat.S_ISDIR(metadata.st_mode))
            or (not directory and (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1))):
        raise OSError(f"unsafe root-helper build input: {path}")


def storage(owner) -> Path:
    home = Path(owner.pw_dir)
    layout = seeddesk_locations.RuntimeLocations.for_account(owner.pw_uid, home)
    # Check existing infrastructure too; mkdir must never follow a planted link.
    current = Path("/")
    protected = Path(layout.resolve("PRIVATE_ROOT"))
    for part in protected.parts[1:]:
        current /= part
        if not current.exists() and not current.is_symlink():
            if os.geteuid() != owner.pw_uid:
                raise OSError("prepare the root helper as the desktop account before package assembly")
            current.mkdir(mode=0o700)
            current.chmod(0o700)
        metadata = current.lstat()
        sticky_parent = current != home and not current.is_relative_to(home) and metadata.st_mode & stat.S_ISVTX
        if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid not in (0, owner.pw_uid)
                or (metadata.st_mode & 0o022 and not sticky_parent)):
            raise OSError(f"unsafe protected runtime ancestor: {current}")
    for name in ("root-helpers", "spawner"):
        protected /= name
        if not protected.exists() and not protected.is_symlink():
            if os.geteuid() != owner.pw_uid:
                raise OSError("prepare the root helper as the desktop account before package assembly")
            protected.mkdir(mode=0o700)
            protected.chmod(0o700)
        verify(protected, owner.pw_uid)
    return protected


def version(root: Path) -> str:
    release = tomllib.loads((root / "root/rust-toolchain.toml").read_text())["toolchain"]["channel"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", release):
        raise OSError("the root helper requires an exact Rust release")
    return release


def compile_binary(root: Path, target: Path, recipe, source: str, digest: str, environment: dict,
                   libraries=()) -> None:
    """Compile `source` into `target` with `recipe`. Each of `libraries`, a
    `(crate name, library root)` pair below `root`, is compiled first with the
    same recipe into a private directory beside `target` and handed to the
    executable's compilation by name; nothing else is linked."""
    descriptor, name = tempfile.mkstemp(prefix=".compile-", dir=target.parent)
    os.close(descriptor)
    temporary = Path(name)
    staging = Path(tempfile.mkdtemp(prefix=".libraries-", dir=target.parent))
    environment = {**environment, "SEEDDESK_SPAWNER_ID": digest}
    try:
        externs = []
        for crate, library in libraries:
            if not re.fullmatch(r"[a-z][a-z0-9_]*", crate):
                raise OSError(f"invalid root-helper library name {crate!r}")
            compiled = staging / f"lib{crate}.rlib"
            subprocess.run(rust_toolchain.rustup_command("run", version(root), "rustc", *recipe,
                                                         "--crate-type=rlib", f"--crate-name={crate}",
                                                         str(root / library), "-o", str(compiled)),
                           cwd="/", env=environment, check=True)
            externs.append(f"--extern={crate}={compiled}")
        subprocess.run(rust_toolchain.rustup_command("run", version(root), "rustc", *recipe, *externs,
                                                     "-Clinker=/usr/bin/cc", str(root / source), "-o", str(temporary)),
                       cwd="/", env=environment, check=True)
        temporary.chmod(0o755)
        os.replace(temporary, target)
    finally:
        temporary.unlink(missing_ok=True)
        shutil.rmtree(staging, ignore_errors=True)


def toolchain_identity(root: Path, environment: dict) -> dict:
    """What a build in `environment` is made with: the pinned release's
    `rustc -vV`, commit and LLVM included, and the installed packages of the
    C toolchain that links it. A toolchain that cannot say what it is stops
    the build rather than reuse a binary on a partial answer."""
    import native_toolchain

    try:
        completed = subprocess.run(rust_toolchain.rustup_command("run", version(root), "rustc", "-vV"), cwd="/",
                                   env=environment, capture_output=True, text=True,
                                   timeout=PROBE_TIMEOUT_SECONDS, check=False)
    except subprocess.TimeoutExpired as error:
        raise OSError(f"rustup could not report Rust {version(root)}: {error}") from error
    if completed.returncode != 0 or "commit-hash:" not in completed.stdout:
        raise OSError(f"rustup run {version(root)} rustc -vV failed: {completed.stderr.strip()[-1000:]}")
    try:
        native = native_toolchain.installed_identity(root, native_toolchain.C_TOOLCHAIN_NEEDS)
    except native_toolchain.host_requirements.RequirementsError as error:
        raise OSError(f"the native toolchain the root helper links with cannot be determined: {error}") from error
    return {"rustc": completed.stdout.strip(), **native}


def described(receipt: dict | None, digest: str, target: Path) -> bool:
    """Whether `receipt` names exactly the binary at `target`, built from
    `digest` with a recorded toolchain."""
    return (isinstance(receipt, dict) and set(receipt) == {"source", "binary", "toolchain"}
            and receipt["source"] == digest and isinstance(receipt["toolchain"], dict)
            and receipt["binary"] == hashlib.sha256(target.read_bytes()).hexdigest())


def binary(root: Path, digest: str, recipe, source: str, libraries=(), *,
           artifact: str = "seeddesk-spawner", subdirectory: str | None = None) -> Path:
    return build_or_read(root, digest, recipe, source, package=False, libraries=libraries,
                         artifact=artifact, subdirectory=subdirectory)


def build_or_read(root: Path, digest: str, recipe, source: str, *, package: bool, libraries=(),
                  artifact: str = "seeddesk-spawner", subdirectory: str | None = None) -> Path | bytes:
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise OSError("invalid root-helper source identity")
    if not re.fullmatch(r"[a-z][a-z0-9._-]*", artifact) or ".." in artifact:
        raise OSError("invalid root-helper artifact name")
    if subdirectory is not None and not re.fullmatch(r"[a-z][a-z0-9_-]*", subdirectory):
        raise OSError("invalid root-helper build subdirectory")
    owner = account()
    protected = storage(owner)
    account_build = os.geteuid() == owner.pw_uid
    if subdirectory is None:
        build_store = protected
    else:
        build_store = protected / subdirectory
        if not build_store.exists() and not build_store.is_symlink():
            if not account_build:
                raise OSError("prepare the root helper as the desktop account before package assembly")
            build_store.mkdir(mode=0o700)
            build_store.chmod(0o700)
        verify(build_store, owner.pw_uid)
    target_directory = build_store / digest
    target = target_directory / artifact
    receipt = target_directory / RECEIPT
    def recorded() -> dict | None:
        """The verified receipt of this source's binary, or None."""
        if not (target_directory.exists() or target_directory.is_symlink()):
            return None
        verify(target_directory, owner.pw_uid)
        if target.exists() and receipt.exists():
            verify(target, owner.pw_uid, directory=False)
            verify(receipt, owner.pw_uid, directory=False)
            try:
                document = json.loads(receipt.read_text())
            except (ValueError, UnicodeError):
                return None
            return document if described(document, digest, target) else None
        return None
    lock_path = protected / "build.lock"
    try:
        descriptor = os.open(lock_path, os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC |
                             (os.O_CREAT if account_build else 0), 0o600)
    except FileNotFoundError as error:
        raise OSError("prepare the root helper as the desktop account before package assembly") from error
    with os.fdopen(descriptor, "r+b") as lock, lock_context.held_flock(
            lock.fileno(), mode=lock_context.LockMode.EXCLUSIVE, blocking=True,
            purpose=lock_context.LockPurpose.DEPENDENCY_COMPILATION):
        verify(lock_path, owner.pw_uid, directory=False)
        if not account_build:
            # Root never runs the account compiler. Packaging pins and hashes
            # exactly one descriptor rather than checking a pathname first.
            if package:
                verify(target_directory, owner.pw_uid)
                return verified_bytes(target, receipt, owner.pw_uid, digest)
            if recorded() is not None:
                return target
            raise OSError("prepare the root helper as the desktop account before package assembly")
        # Neither agents' rustup store nor their Cargo configuration participates.
        environment = {"HOME": owner.pw_dir, "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8",
                       "RUSTUP_HOME": str(protected / "rustup"), "CARGO_HOME": str(protected / "cargo"),
                       "RUSTUP_AUTO_INSTALL": "0"}
        compiler = protected / "rustup/toolchains" / (version(root) + "-" + native_host()) / "bin/rustc"
        if not compiler.is_file():
            print(f"Downloading the pinned Rust {version(root)} compiler and standard library "
                  "(about 120 MB) to build SeedDesk's fixed root helpers.", flush=True)
            subprocess.run(rust_toolchain.rustup_command("--quiet", "toolchain", "install", version(root),
                                                         "--profile", "minimal", "--no-self-update"),
                           cwd="/", env=environment, check=True)
        toolchain = toolchain_identity(root, environment)
        # A build another process published while this one waited counts
        # only if it was made with the toolchain this host has now.
        found = recorded()
        if found is not None and found["toolchain"] == toolchain:
            reclaim_after_build(protected, digest, compiler.parent.parent.name,
                                store=build_store, artifact=artifact,
                                prune_toolchains=(subdirectory is None))
            return verified_bytes(target, receipt, owner.pw_uid, digest) if package else target
        target_directory.mkdir(mode=0o700, exist_ok=True)
        target_directory.chmod(0o700)
        verify(target_directory, owner.pw_uid)
        # A binary is never left beside a receipt that does not describe it.
        receipt.unlink(missing_ok=True)
        compile_binary(root, target, recipe, source, digest, environment, libraries)
        # The trusted receipt must stay private even with a group-write umask.
        # Set the staging descriptor before the receipt becomes visible.
        with atomic_file.replacing(receipt) as staged_receipt:
            os.fchmod(staged_receipt.fileno(), 0o600)
            staged_receipt.write(json.dumps({"source": digest, "toolchain": toolchain,
                "binary": hashlib.sha256(target.read_bytes()).hexdigest()}))
        reclaim_after_build(protected, digest, compiler.parent.parent.name,
                            store=build_store, artifact=artifact,
                            prune_toolchains=(subdirectory is None))
        return verified_bytes(target, receipt, owner.pw_uid, digest) if package else target


def native_host() -> str:
    # Supported host packages use the native Linux GNU toolchain.
    import platform
    machine = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine(), platform.machine())
    return machine + "-unknown-linux-gnu"


def guest_binary(root: Path, directory: Path, digest: str, recipe, source: str, libraries=(), *,
                 artifact: str = "seeddesk-spawner", subdirectory: str | None = None) -> Path:
    """Disposable VM package input, using the gate's ordinary read-only compiler.

    This never reads/writes the host install store. The installer does not call
    this API; a guest recipe supplies its result explicitly when assembling.
    The cache is shared, so its receipt binds the binary to the toolchain it
    was built with, as the protected build's does, and another toolchain
    builds it again.
    """
    import rust_toolchain

    bucket = "guest-" + (subdirectory or "spawner")
    cache = Path(os.environ.get("SEEDDESK_COMPILER_CACHE", root / ".artifacts/compiler-cache")) / bucket / digest
    cache.mkdir(parents=True, exist_ok=True)
    target = cache / ("fixture-" + artifact)
    receipt = cache / GUEST_RECEIPT
    # The gate's compiler store: a Merge Manager validation's protected
    # install, whose home holds no `.rustup`, or the account's otherwise.
    environment = {"HOME": pwd.getpwuid(os.geteuid()).pw_dir, "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8",
                   "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home()), "RUSTUP_AUTO_INSTALL": "0"}
    toolchain = toolchain_identity(root, environment)
    try:
        document = json.loads(receipt.read_text())
    except (OSError, ValueError, UnicodeError):
        document = None
    if target.is_file() and described(document, digest, target) and document["toolchain"] == toolchain:
        return target
    receipt.unlink(missing_ok=True)
    compile_binary(root, target, recipe, source, digest, environment, libraries)
    atomic_file.write_text(receipt, json.dumps({"source": digest, "toolchain": toolchain,
        "binary": hashlib.sha256(target.read_bytes()).hexdigest()}))
    return target
