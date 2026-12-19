"""Already-due setup builds the declared maintenance program with protected tools.

This recipe is deliberately absent from the host claim's due identity. Ordinary
runtime builds never call it. Its Cargo target and root role come from the same
native declaration used by source classification and validation.
"""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess

import atomic_file
import lock_context
import native_programs
import root_helper_build
import rust_toolchain

MAX_OUTPUT_BYTES = 128 * 1024 * 1024


def publish_compiled(source, destination, uid):
    """Detach Cargo's linked output before verifying or transferring it.

    This account-only copy opens one bounded regular descriptor. Cargo may
    retain another name for that inode; the published copy has one link.
    """
    descriptor = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as compiled:
        before = os.fstat(compiled.fileno())
        if (not stat.S_ISREG(before.st_mode) or before.st_uid != uid
                or before.st_mode & 0o022 or not before.st_mode & 0o111
                or not 4 <= before.st_size <= MAX_OUTPUT_BYTES):
            raise OSError("unsafe compiled maintenance descriptor")
        data = compiled.read(MAX_OUTPUT_BYTES + 1)
        after = os.fstat(compiled.fileno())
        if (len(data) != before.st_size or
                (before.st_size, before.st_mtime_ns, before.st_ctime_ns) !=
                (after.st_size, after.st_mtime_ns, after.st_ctime_ns)):
            raise OSError("compiled maintenance changed while reading")
    with atomic_file.replacing(destination, "wb") as published:
        os.fchmod(published.fileno(), 0o555)
        published.write(data)
    root_helper_build.verify(destination, uid, directory=False)
    return data


def build(root, *, accept_known_advisories=False, accept_unreadable_audits=False):
    """Build the isolated root maintenance executable as the account.

    `accept_known_advisories` is the person's ACCEPT_KNOWN_ADVISORIES=1 on
    sudo make run-fast or sudo make run: the dependency check reports a known
    security advisory and continues, and refuses everything else as always.
    `accept_unreadable_audits` (ACCEPT_UNREADABLE_AUDITS=1) does the same for a
    crate only an audit set that could not be read might vouch for.
    """
    if os.geteuid() == 0:
        raise ValueError("maintenance compilation runs as the account")
    program = next(program for program in native_programs.load(root) if program.id == "maintenance")
    owner = root_helper_build.account()
    protected = root_helper_build.storage(owner)
    # Spawner preparation has already installed this pinned, protected compiler.
    environment = {"HOME": owner.pw_dir, "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8",
                   "RUSTUP_HOME": str(protected / "rustup"), "CARGO_HOME": str(protected / "cargo"),
                   "RUSTUP_AUTO_INSTALL": "0", "RUSTFLAGS": "-Clinker=/usr/bin/cc"}
    compiler = protected / "rustup/toolchains" / (root_helper_build.version(root) + "-" + root_helper_build.native_host()) / "bin/rustc"
    if not compiler.is_file():
        print(f"Downloading the pinned Rust {root_helper_build.version(root)} compiler and standard library "
              "(about 120 MB) to build SeedDesk's fixed root helpers.", flush=True)
        subprocess.run(rust_toolchain.rustup_command("--quiet", "toolchain", "install", root_helper_build.version(root),
                                                     "--profile", "minimal", "--no-self-update"),
                       cwd="/", env=environment, check=True)
    directory = protected / "maintenance"
    directory.mkdir(mode=0o700, exist_ok=True)
    directory.chmod(0o700)
    root_helper_build.verify(directory, owner.pw_uid)
    descriptor = os.open(protected / "build.lock", os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, "r+b") as lock, lock_context.held_flock(
            lock, lock_context.LockMode.EXCLUSIVE, purpose=lock_context.LockPurpose.DEPENDENCY_COMPILATION):
        root_helper_build.verify(protected / "build.lock", owner.pw_uid, directory=False)
        # Root setup names the command the person ran (root_setup_account.py).
        invoked_as = os.environ.get("SEEDDESK_INVOKED_AS")
        subprocess.run(["/usr/bin/python3", "-I", "-B", str(root / "root/scripts/dependency_security.py"),
                        "--manifest", str(root / program.manifest),
                        *(["--accept-known-advisories"] if accept_known_advisories else []),
                        *(["--accept-unreadable-audits"] if accept_unreadable_audits else []),
                        *(["--invoked-as", invoked_as] if invoked_as else [])],
                       cwd="/", env=environment, check=True)
        print("Preparing SeedDesk's isolated root maintenance executable as the account.", flush=True)
        subprocess.run(rust_toolchain.rustup_command(
                           "run", root_helper_build.version(root), "cargo", "build",
                           "--release", "--locked", "--manifest-path", str(root / program.manifest),
                           "--target-dir", str(directory / "target"), "--bin", program.binary),
                       cwd="/", env={**environment, "PATH": rust_toolchain.run_path(compiler.parent, environment["PATH"])},
                       umask=0o077, check=True)
        # Cargo's locked dependency graph and its depfiles decide compilation
        # reuse. The receipt binds the completed output to the selected tools.
        output = directory / program.binary
        data = publish_compiled(directory / "target/release" / program.binary, output, owner.pw_uid)
        receipt = directory / "built-v1.json"
        with atomic_file.replacing(receipt) as staged:
            os.fchmod(staged.fileno(), 0o600)
            staged.write(json.dumps({"program": program.id, "binary": hashlib.sha256(data).hexdigest(),
                                    "toolchain": root_helper_build.toolchain_identity(root, environment)}))
        return output
