"""Trusted Arch boot-file discovery, also staged into the disposable guest."""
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


def preset_paths(text: str) -> tuple[str, str]:
    values = {}
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        key, _, value = line.partition('=')
        if key not in ('ALL_kver', 'default_image'):
            continue
        match = re.fullmatch(r'''["'](/[-A-Za-z0-9_./]+)["']\s*''', value)
        if not match or key in values:
            raise ValueError('boot preset needs one literal kernel and initramfs path')
        values[key] = match[1]
    if set(values) != {'ALL_kver', 'default_image'}:
        raise ValueError('boot preset has no ordinary kernel/initramfs output')
    return values['ALL_kver'], values['default_image']


def validate_initramfs(listing: str, release: str, builtin_listing: str = '') -> None:
    releases = set(re.findall(r'(?:^|/)lib/modules/([^/\s]+)/', listing))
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
    preset = trusted_file(root, '/etc/mkinitcpio.d/linux.preset', require_root_owner=require_root_owner)
    configured_kernel, configured_initrd = preset_paths(preset.read_text())
    module_kernel = '/usr/lib/modules/' + release + '/vmlinuz'
    installed = trusted_file(root, module_kernel, require_root_owner=require_root_owner)
    kernel = trusted_file(root, configured_kernel, require_root_owner=require_root_owner)
    if installed.read_bytes() != kernel.read_bytes():
        raise ValueError('generated boot kernel does not match the running package kernel')
    initrd = trusted_file(root, configured_initrd, require_root_owner=require_root_owner)
    builtin_file = trusted_file(root, '/usr/lib/modules/' + release + '/modules.builtin',
                                require_root_owner=require_root_owner)
    builtin_listing = builtin_file.read_text()
    result = run(['/usr/bin/lsinitcpio', '-l', str(initrd)], capture_output=True, text=True, check=True)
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
    # mkinitcpio copies this packaged source into /boot; the generated copy
    # has no ALPM owner. Its exact bytes and initramfs were checked above.
    # https://archlinux.org/news/new-kernel-packages-and-mkinitcpio-hooks/
    source = root / 'usr/lib/modules' / release / 'vmlinuz'
    for packaged_file in (source, source.with_name('modules.builtin')):
        owner = run(['/usr/bin/pacman', '-Qqo', str(packaged_file)], capture_output=True, text=True, check=True)
        if owner.stdout.strip() != 'linux':
            raise ValueError('the boot kernel metadata is not owned by the regular linux package: ' + str(packaged_file))
    for name, path in (('vmlinuz', kernel), ('initrd', initrd)):
        target = root / ('run/seeddesk-boot-' + name)
        target.unlink(missing_ok=True)
        target.symlink_to(path)


if __name__ == '__main__':
    stage_boot_files(Path('/'), os.uname().release)
