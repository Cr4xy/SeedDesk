"""Trusted Fedora boot-file discovery, also staged into the disposable guest.

Fedora's kernel-install writes one Boot Loader Specification entry per
installed kernel under /boot/loader/entries and a dracut initramfs beside the
kernel. The entry for the running release names both files. Paths in an entry
are relative to the file system holding /boot: Fedora Cloud keeps /boot as a
Btrfs subvolume of the root file system, so they begin with /boot; a separate
boot partition would name them from its own root. This module stays
self-contained because the guest runs it with its own Python.
"""
from pathlib import Path
import json
import os
import re
import stat
import subprocess
import sys


ROOT_STORAGE_MODULES = {
    'virtio_blk': 'kernel/drivers/block/virtio_blk.ko',
    'btrfs': 'kernel/fs/btrfs/btrfs.ko',
}
KERNEL_PACKAGE = 'kernel-core'


def trusted_file(root: Path, name: str, *, require_root_owner: bool = True) -> Path:
    if not name.startswith('/') or '..' in Path(name).parts:
        raise ValueError('invalid boot file path')
    path = root / name.lstrip('/')
    # Guest boot files are regular files, not unreviewed redirecting links.
    relative = path.relative_to(root)
    for parent in (root / value for value in (*reversed(relative.parents), relative)):
        info = parent.lstat()
        if (info.st_mode & 0o022 or (require_root_owner and info.st_uid != 0)
                or not (stat.S_ISDIR(info.st_mode) if parent != path else stat.S_ISREG(info.st_mode))):
            raise ValueError('untrusted boot file or parent: ' + str(parent))
    if path.stat().st_size == 0:
        raise ValueError('empty boot file: ' + name)
    return path


def entry_paths(text: str, release: str) -> tuple[str, str]:
    """The literal kernel and initramfs of one BLS entry for this release."""
    values = {}
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        key, _, value = line.strip().partition(' ')
        if key not in ('version', 'linux', 'initrd'):
            continue
        value = value.strip()
        if key in values or (key != 'version' and re.fullmatch(r'/[-A-Za-z0-9_.+/]+', value) is None):
            raise ValueError('boot entry needs one literal kernel and initramfs path')
        values[key] = value
    if set(values) != {'version', 'linux', 'initrd'} or values['version'] != release:
        raise ValueError('boot entry is not an ordinary entry for the running kernel')
    return values['linux'], values['initrd']


def boot_path(name: str) -> str:
    return name if name.startswith('/boot/') else '/boot' + name


def validate_initramfs(listing: str, release: str, builtin_listing: str = '') -> None:
    releases = set(re.findall(r'(?:^|/)lib/modules/([^/\s]+)/', listing, re.MULTILINE))
    if releases != {release}:
        raise ValueError('initramfs does not match the running kernel')
    # Kbuild lists drivers compiled into this kernel in modules.builtin:
    # https://docs.kernel.org/kbuild/kbuild.html#modules-builtin
    # Such drivers need no loadable .ko in the initramfs.
    builtins = set(builtin_listing.splitlines())
    for module, path in ROOT_STORAGE_MODULES.items():
        if (path not in builtins
                and not re.search(r'/' + module + r'\.ko(?:\.(?:zst|xz|gz))?(?:\s|$)', listing)):
            raise ValueError('kernel and initramfs are missing root-storage driver ' + module)


def discover_boot_files(root: Path, release: str, *, run=subprocess.run,
                        require_root_owner: bool = True) -> tuple[Path, Path]:
    if re.fullmatch(r'[A-Za-z0-9_.+\-]+', release) is None:
        raise ValueError('invalid kernel release')
    entries = root / 'boot/loader/entries'
    for parent in (entries, *entries.relative_to(root).parents):
        info = (root / parent).lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_mode & 0o022 or (require_root_owner and info.st_uid != 0):
            raise ValueError('untrusted boot entry directory: ' + str(root / parent))
    matches = []
    for entry in sorted(entries.glob('*.conf')):
        trusted = trusted_file(root, '/boot/loader/entries/' + entry.name, require_root_owner=require_root_owner)
        try:
            matches.append(entry_paths(trusted.read_text(), release))
        except ValueError as error:
            if 'not an ordinary entry' not in str(error):
                raise
    if len(matches) != 1:
        raise ValueError('the running kernel needs exactly one boot entry, found ' + str(len(matches)))
    configured_kernel, configured_initrd = (boot_path(value) for value in matches[0])
    installed = trusted_file(root, '/usr/lib/modules/' + release + '/vmlinuz', require_root_owner=require_root_owner)
    kernel = trusted_file(root, configured_kernel, require_root_owner=require_root_owner)
    if installed.read_bytes() != kernel.read_bytes():
        raise ValueError('the boot kernel does not match the running package kernel')
    initrd = trusted_file(root, configured_initrd, require_root_owner=require_root_owner)
    builtin_file = trusted_file(root, '/usr/lib/modules/' + release + '/modules.builtin',
                                require_root_owner=require_root_owner)
    builtin_listing = builtin_file.read_text()
    result = run(['/usr/bin/lsinitrd', str(initrd)], capture_output=True, text=True, check=True)
    try:
        validate_initramfs(result.stdout, release, builtin_listing)
    except ValueError:
        # Preserve the exact inputs in the finalizer's journal and serial log.
        print('Boot validation inputs: ' + json.dumps({
            'release': release, 'initramfs': str(initrd), 'initramfs_listing': result.stdout,
            'builtin_file': str(builtin_file), 'builtin_listing': builtin_listing,
        }, sort_keys=True), file=sys.stderr, flush=True)
        raise
    return kernel, initrd


def stage_boot_files(root: Path, release: str, *, run=subprocess.run,
                     require_root_owner: bool = True) -> None:
    kernel, initrd = discover_boot_files(root, release, run=run, require_root_owner=require_root_owner)
    # kernel-install copies this packaged source to /boot; its exact bytes and
    # initramfs were checked above, and rpm names the packaged source's owner.
    source = root / 'usr/lib/modules' / release / 'vmlinuz'
    for packaged_file in (source, source.with_name('modules.builtin')):
        owner = run(['/usr/bin/rpm', '-qf', '--queryformat', '%{NAME}\n', str(packaged_file)],
                    capture_output=True, text=True, check=True)
        if owner.stdout.strip() != KERNEL_PACKAGE:
            raise ValueError('the boot kernel metadata is not owned by ' + KERNEL_PACKAGE + ': ' + str(packaged_file))
    for name, path in (('vmlinuz', kernel), ('initrd', initrd)):
        target = root / ('run/seeddesk-boot-' + name)
        target.unlink(missing_ok=True)
        target.symlink_to(path)


if __name__ == '__main__':
    stage_boot_files(Path('/'), os.uname().release)
