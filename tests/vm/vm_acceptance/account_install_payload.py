"""
Stages offline source, kept runtime, and compiler onto the read-only artifact share;
only `account-install` asks for full committed source instead of the small operational checkout.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import pwd
import shutil
import stat
import subprocess
import tarfile
import tempfile

import atomic_file
import crate_standing
import dependency_record_cache
import root_helper_build
import maintenance_controller
import rust_toolchain

REQUIRED_RUNTIME = (
    "Xwayland", "seeddesk", "seeddeskctl", "seeddesk-desktop", "seeddesk-renderer", "sdscheduler",
    "seeddesk-app-catalog", "seeddesk-merge-manager", "seeddesk-mutator",
    "seeddesk-recorder", "seeddesk_vm_wayland_probe", "seeddesk_vm_shutdown_probe",
)
PAYLOAD = "account-install"


def runtime_inputs(args) -> dict[str, Path]:
    release = Path(args.controller).parent
    files = {name: release / name for name in REQUIRED_RUNTIME}
    # Keep the complete catalog's application layer, including payloads this
    # VM case never opens. make run-fast installs that same complete runtime.
    for path in release.glob("seeddesk-*"):
        metadata = path.lstat()
        if stat.S_ISREG(metadata.st_mode) and metadata.st_mode & 0o111:
            files[path.name] = path
    files.update({"seeddesk": Path(args.compositor), "seeddeskctl": Path(args.controller),
                  "seeddesk-desktop": Path(args.desktop), "seeddesk-renderer": Path(args.renderer),
                  "Xwayland": Path(args.xwayland),
                  "seeddesk_vm_wayland_probe": Path(args.wayland_probe),
                  "seeddesk_vm_shutdown_probe": Path(args.shutdown_probe)})
    files.update({f"seeddesk-{identifier}": Path(path) for identifier, path in args.application})
    for name, path in files.items():
        metadata = path.lstat()
        if not stat.S_ISREG(metadata.st_mode) or not metadata.st_mode & 0o111:
            raise ValueError(f"the kept-runtime fixture needs a regular executable: {name}")
    return files


def stage(root: Path, medium: Path, args, stage_file) -> None:
    # Packs compiler symlinks into one archive because the VM medium janitor accepts only regular
    # leaves;
    # stages in `scratch(medium)` so killed runs are reclaimed on retirement or next run.
    from .staging_placement import scratch
    with tempfile.TemporaryDirectory(prefix="account-install-payload-", dir=scratch(medium)) as temporary:
        directory = Path(temporary)
        _stage_tree(root, directory, args, stage_file)
        archive_payload(directory, medium / (PAYLOAD + ".tar"))


def archive_payload(directory: Path, destination: Path) -> None:
    with atomic_file.replacing(destination, "wb") as output:
        # atomic-write: exempt tar writes only to the already staged atomic stream
        with tarfile.open(fileobj=output, mode="w") as archive:
            for entry in sorted(directory.iterdir()):
                archive.add(entry, arcname=entry.name)


def _stage_tree(root: Path, directory: Path, args, stage_file) -> None:
    head = subprocess.check_output(["git", "rev-parse", "HEAD^{commit}"], cwd=root, text=True).strip()
    if subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=normal"], cwd=root):
        raise ValueError("the sudo-flow fixture needs exact committed source; commit before make test-vm")
    subprocess.run(["git", "bundle", "create", str(directory / "source.bundle"), "HEAD"],
                   cwd=root, check=True)
    runtime = directory / "runtime"
    runtime.mkdir()
    for name, source in runtime_inputs(args).items():
        stage_file(source, runtime / name)
    # Stages the no-default-features controller under `fixture_lane(root)` so concurrent guests
    # sharing this checkout's build/selection do not race (product canonical-operation lock covers
    # guest side).
    from .maintenance_fixture import fixture_lane
    kept = directory / "maintenance-controller"
    kept.mkdir()
    with fixture_lane(root):
        controller = maintenance_controller.controller_for_setup(root,
            target_directory=root / maintenance_controller.RETAINED_DIRECTORY / "cargo")
        stage_file(controller, kept / "seeddeskctl")
        stage_file(root / maintenance_controller.RETAINED_DIRECTORY / maintenance_controller.RETAINED_RECEIPT,
                   kept / maintenance_controller.RETAINED_RECEIPT)
    release = rust_toolchain.checkout_toolchain(root)
    root_release = root_helper_build.version(root)
    if root_release != release:
        raise ValueError(
            f"root/rust-toolchain.toml pins Rust {root_release}, which disagrees with rust-toolchain.toml ({release})"
        )
    account = pwd.getpwuid(os.getuid())
    # The gate's compiler store: a Merge Manager validation's protected
    # install, whose home holds no `.rustup`, or the account's otherwise.
    environment = {"HOME": account.pw_dir, "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8",
                   "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home()), "RUSTUP_AUTO_INSTALL": "0"}
    staged_toolchains = directory / "toolchains"
    staged_toolchains.mkdir(mode=0o700)
    rustc = Path(subprocess.check_output(
        [*rust_toolchain.rustup_command(), "which", "--toolchain", release, "rustc"],
        cwd="/", env=environment, text=True).strip())
    compiler = rustc.parent.parent
    # Keep the installed component manifests so install-toolchain confirms
    # clippy/rustfmt/llvm-tools without a download. Documentation is unused.
    shutil.copytree(compiler, staged_toolchains / compiler.name, copy_function=stage_file,
                    symlinks=True, ignore=lambda path, names: ("doc",) if Path(path).name == "share" else ())
    atomic_file.write_text(directory / "manifest.json", json.dumps({
        "schema": 1, "commit": head, "toolchain": compiler.name,
        "runtime": sorted(runtime_inputs(args)),
        "crate_standing": stage_crate_standing(directory),
    }) + "\n", encoding="utf-8")


def stage_crate_standing(directory: Path) -> bool:
    """
    Stages the host's private crate-standing table so the guest avoids a ~2 GB crates.io dump
    download (which took 400/600 s and timed out on retries); falls back to download if table cannot
    answer.
    """
    names = (crate_standing.TABLE_FILENAME, crate_standing.STATE_FILENAME)
    for source in (crate_standing.published_directory() / crate_standing.PUBLISHED_TABLE_DIRECTORY,
                   dependency_record_cache.default_directory() / "crate-standing"):
        if all((source / name).is_file() for name in names):
            break
    else:
        return False
    staged = directory / "crate-standing" / crate_standing.PUBLISHED_TABLE_DIRECTORY
    staged.parent.mkdir(mode=0o700)
    staged.mkdir(mode=0o700)
    for name in names:
        shutil.copyfile(source / name, staged / name)
        os.chmod(staged / name, 0o600)
    return True


def setup_command() -> str:
    """
    Guest CoW disk lives in host RAM, so extracts the compiler straight to its final path
    and deletes source/runtime tarballs once built instead of keeping duplicate copies to case end.
    """
    return r'''set -eu
test -r /mnt/seeddesk-artifacts/account-install.tar
sudo mkdir -m 0755 /opt/seeddesk/account-install
sudo tar --extract --no-same-owner --file /mnt/seeddesk-artifacts/account-install.tar --directory /opt/seeddesk/account-install --exclude=toolchains --exclude=crate-standing
mv /home/seedtest/SeedDesk /home/seedtest/SeedDesk-operational
git clone --quiet /opt/seeddesk/account-install/source.bundle /home/seedtest/SeedDesk
python3 - <<'ACCOUNT_SOURCE'
import json, os, shutil
from pathlib import Path
medium = Path('/opt/seeddesk/account-install')
manifest = json.loads((medium/'manifest.json').read_text())
if manifest['schema'] != 1: raise RuntimeError('unsupported sudo-flow payload')
home = Path('/home/seedtest')
protected = home/'.local/share/seeddesk/runtime/root-helpers/spawner/rustup'
protected.mkdir(parents=True, exist_ok=True)
for parent in (home/'.local', home/'.local/share', home/'.local/share/seeddesk',
               home/'.local/share/seeddesk/runtime', protected.parent.parent, protected.parent, protected):
    parent.chmod(0o700)
# Extracted as the account, once, from the staged archive, with the modes
# and times the archive holds: no copy of the compiler is ever left below
# the medium. Both pins agree, so ~/.rustup symlinks to the single protected
# toolchain managed under protected/toolchains.
import subprocess
toolchain = manifest['toolchain']
subprocess.run(['tar', '--extract', '--file', '/mnt/seeddesk-artifacts/account-install.tar',
                '--directory', str(protected), 'toolchains/' + toolchain], check=True)
(protected/'toolchains').chmod(0o700)
# The host's crate standing table goes, as the account and private, into the
# account's host-only crate standing folder, ~/.cache/seeddesk/crate-standing/table/.
if manifest.get('crate_standing'):
    import sys
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(home/'SeedDesk/scripts'))
    import crate_standing
    import dependency_record_cache
    folder = home/crate_standing.PUBLISHED_RELATIVE
    dependency_record_cache.owned_ancestors(folder)
    for parent in (folder, folder/crate_standing.PUBLISHED_TABLE_DIRECTORY):
        dependency_record_cache.owned_directory(parent)
    subprocess.run(['tar', '--extract', '--file', '/mnt/seeddesk-artifacts/account-install.tar',
                    '--directory', str(folder.parent), 'crate-standing'], check=True)
t = protected/'settings.toml.new'
t.write_text('version = "12"\ndefault_toolchain = "'+toolchain+'"\nprofile = "minimal"\n')
t.replace(protected/'settings.toml')
ordinary = home/'.rustup'
ordinary.mkdir(mode=0o700, exist_ok=True)
(ordinary/'toolchains').mkdir(mode=0o700, exist_ok=True)
(ordinary/'toolchains'/toolchain).symlink_to(protected/'toolchains'/toolchain)
(ordinary/'toolchains').chmod(0o700)
t = ordinary/'settings.toml.new'
t.write_text('version = "12"\ndefault_toolchain = "'+toolchain+'"\nprofile = "minimal"\n')
t.replace(ordinary/'settings.toml')
shutil.copytree(medium/'maintenance-controller', home/'SeedDesk/target/maintenance-controller')
print(manifest['commit'])
ACCOUNT_SOURCE
revision=$(python3 -c 'import json; print(json.load(open("/opt/seeddesk/account-install/manifest.json"))["commit"])')
git -C /home/seedtest/SeedDesk checkout --quiet -B main "$revision"
git -C /home/seedtest/SeedDesk config user.name SeedDesk
git -C /home/seedtest/SeedDesk config user.email seeddesk@invalid
mkdir -p /home/seedtest/SeedDesk/.git/seeddesk
exec 9<>/home/seedtest/SeedDesk/.git/seeddesk/canonical-operation.lock
flock -x 9
SEEDDESK_CANONICAL_OPERATION_LOCK_HELD=1 /opt/seeddesk/account-install/runtime/seeddesk-merge-manager \
    --repo /home/seedtest/SeedDesk retain-canonical-build --expected-head "$revision" \
    --release-directory /opt/seeddesk/account-install/runtime --ungated
# The checkout and its kept build are made: what they were made from goes.
sudo rm -rf /opt/seeddesk/account-install/runtime /opt/seeddesk/account-install/source.bundle
'''
