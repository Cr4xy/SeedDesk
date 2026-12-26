"""The native Arch acceptance guest; planning is lazy and precedes compilation."""
from __future__ import annotations

from dataclasses import asdict, dataclass
from contextlib import contextmanager
from pathlib import Path
import errno
import json
import shlex
import shutil
import subprocess
import tempfile
import urllib.request
from typing import ClassVar

import atomic_file
import private_directories
from release_signatures import faked_system_time
from . import account_locations as locations  # Re-exported for unit tests.
from . import package_store as transport
from .arch_packages import resolver, store, boot
from .arch_packages.recipe_data import NATIVE_LIBRARY_NEEDS
from .guest_facts import (
    BaseInstaller, GuestHostKey, cloud_init_host_keys,
    SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT, PrintingFacts,
    sshd_harness_policy_command,
)
from .guest_recipe_common import (
    RollingGuestRecipe, WINDOW_CHROME_SHA256, WINDOW_CHROME_URL, atomic_failure_trap,
    cache_finalize_writes, check_current_host_plan, check_rolling_boot_facts, chrome_install_lines,
    common_rolling_prefix_writes, desktop_session_writes, guest_netdev_command, guest_profile,
    guest_requirements_root, nocloud_reboot_tail, render_nocloud_json, resolve_guest_identity,
    rolling_boot_fact_command,
)
from .network_shares_guest import NetworkSharesGuestFacts

SNAPSHOT = '2026/10/05'
# Package signatures and the pinned keyring's keys are judged as of the
# snapshot, on the host and in the guest, never by today's clock.
SIGNATURE_REFERENCE_TIME = store.snapshot_reference_time(SNAPSHOT)
# pacman's private keyring in the guest; its gpg.conf carries that moment.
GUEST_PACMAN_KEYRING = '/etc/pacman.d/gnupg'
ORIGIN = 'https://archive.archlinux.org'
DATABASES = (
    store.DatabasePin('core', '0b4bd466ed1277a945ed3e94c5959c1865da6297e2e6af1ca6b12b72ad526572', SNAPSHOT),
    store.DatabasePin('extra', '26f06708040052f8f62f722ff9ef7ae6d053b797a0edf20a310a8e458b14326f', SNAPSHOT),
    store.DatabasePin('multilib', '86329518fda7ac6dd06eba707e3834a69eccdf1d1f7dd41ebc74e9e240a89039', SNAPSHOT),
)
KEYRING = store.KeyringPin(
    '6a8ea16f51d3b305c18322d5884ca959f12c32a3f186873090fdc18465605293',
    '6e5e9373e4684d646f2274e2df54d7fea5f79bc0df981ad8cd7851d1d2454ba3',
    '384c7daf07a89ec6610859142b009ca5c0b3062ed3ab2d3c50629fef9d002e8f',
    'aafbc33d6be7e200dd6226dbb467623a38a00db431826258bccfaf5cebfef6a1')
KEYRING_URL = ORIGIN + '/packages/a/archlinux-keyring/archlinux-keyring-20260909-1-any.pkg.tar.zst'
# Base disk installs from Arch's monthly ISO plus snapshot packages. `ISO_SIGNATURE_SHA256` pins
# `ISO_URL + '.sig'`, verified by release key `ISO_SIGNER` in the pinned keyring.
ISO_URL = ORIGIN + '/iso/2026.10.01/archlinux-2026.10.01-x86_64.iso'
ISO_SHA256 = '684ded26c63240ff4a41e8c25ee84ea6da233f557364821f13d12c2b0a9059a5'
ISO_SIGNER = '3E80CA1A8B89F69CBA57D98A76A5EF9054449A5C'
ISO_SIGNATURE_SHA256 = 'd58d995b99115b78dad900a0a72c44c8be2c681f8b386774a922de2a07a06510'
# Booted directly with BIOS entry args plus serial console, running from medium (`copytoram=n`).
# Masks `systemd-time-wait-sync` and `pacman-init` because offline NTP would stall cloud-init and
# the installer never uses that keyring.
ISO_KERNEL = ('/arch/boot/x86_64/vmlinuz-linux', '8ebc2c71271e000540f0a7545afd8e73504fcb724671f3d38c720b241842b901')
ISO_INITRD = ('/arch/boot/x86_64/initramfs-linux.img', '35b4362207fcabc66535444aea0b97f3508128b32e97e66aa5f56487007bfe52')
ISO_COMMAND_LINE = ('archisobasedir=arch archisosearchuuid=2026-10-01-14-49-03-00 copytoram=n console=ttyS0,115200 '
                    'systemd.mask=systemd-time-wait-sync.service systemd.mask=pacman-init.service')
# Matches the former Arch cloud image package set without UEFI tools or guest agent. `dhclient`,
# `zlib`, and `iptables` settle virtual deps `dhcp-client`, `libz.so`, and `libxtables.so`.
BASE_PACKAGES = ('base', 'linux', 'mkinitcpio', 'grub', 'btrfs-progs', 'gptfdisk', 'openssh', 'sudo',
                 'cloud-init', 'cloud-guest-utils', 'dhclient', 'zlib', 'iptables')
BASE_DISK_SIZE = '4G'
# Bounds what is read from the medium; its initramfs is about 250 MB.
MEDIUM_FILE_LIMIT = 1 << 30
# Matches the cloud image services (cloud-init.target is enabled by its generator) except omitting
# time-wait-sync: waiting for NTP stalls offline builds, and signatures use the snapshot time.
BASE_SERVICES = ('cloud-init-local.service', 'cloud-init-main.service', 'cloud-init-network.service',
                 'cloud-config.service', 'cloud-final.service', 'sshd.service', 'systemd-networkd.service',
                 'systemd-resolved.service', 'systemd-timesyncd.service')
# The installer's own pacman keyring and configuration, in its live system's
# memory; the live system's keyring is never used.
INSTALLER_KEYRING = '/run/seeddesk-pacman-gnupg'
INSTALLER_PACMAN_CONFIG = '/run/seeddesk-base-pacman.conf'
MKINITCPIO_CONFIG = 'MODULES=(virtio_pci virtio_blk btrfs)\nHOOKS=(base systemd modconf block filesystems fsck)\n'
FILE_EXPLORER_PACKAGES = ('sshfs', 'fuse3', 'openssh', 'udisks2', 'polkit', 'dbus',
                          'util-linux', 'coreutils', 'xdg-utils', '7zip', 'dosfstools')
# Native transfer components and their shipped artifacts. These facts are for
# the separately approved transfer scenario, not the existing disk assertions.
TRANSFER_DEVICE_GUEST_PACKAGES = (
    'gvfs',
    'gvfs-mtp',
    'gvfs-gphoto2',
    'glib2',
    'libgudev',
    'libusb',
    'libmtp',
    'libgphoto2',
    'fuse3',
    'systemd',
)
TRANSFER_DEVICE_PACKAGE_ARTIFACTS: dict[str, tuple[str, ...]] = {
    'gvfs': (
        '/usr/lib/gvfsd',
        '/usr/lib/gvfsd-fuse',
        '/usr/lib/gio/modules/libgvfsdbus.so',
        '/usr/lib/gio/modules/libgioremote-volume-monitor.so',
        '/usr/lib/gvfs/libgvfscommon.so',
        '/usr/lib/gvfs/libgvfsdaemon.so',
        '/usr/share/dbus-1/services/org.gtk.vfs.Daemon.service',
        '/usr/lib/systemd/user/gvfs-daemon.service',
    ),
    'gvfs-mtp': (
        '/usr/lib/gvfsd-mtp',
        '/usr/lib/gvfs-mtp-volume-monitor',
        '/usr/share/dbus-1/services/org.gtk.vfs.MTPVolumeMonitor.service',
        '/usr/lib/systemd/user/gvfs-mtp-volume-monitor.service',
        '/usr/share/gvfs/mounts/mtp.mount',
        '/usr/share/gvfs/remote-volume-monitors/mtp.monitor',
    ),
    'gvfs-gphoto2': (
        '/usr/lib/gvfsd-gphoto2',
        '/usr/lib/gvfs-gphoto2-volume-monitor',
        '/usr/share/dbus-1/services/org.gtk.vfs.GPhoto2VolumeMonitor.service',
        '/usr/lib/systemd/user/gvfs-gphoto2-volume-monitor.service',
        '/usr/share/gvfs/mounts/gphoto2.mount',
        '/usr/share/gvfs/remote-volume-monitors/gphoto2.monitor',
    ),
    'glib2': (
        '/usr/lib/libgio-2.0.so.0',
        '/usr/lib/libgobject-2.0.so.0',
        '/usr/lib/libglib-2.0.so.0',
    ),
    'libgudev': (
        '/usr/lib/libgudev-1.0.so.0',
    ),
    'libusb': (
        '/usr/lib/libusb-1.0.so.0',
    ),
    'libmtp': (
        '/usr/lib/libmtp.so.9',
        '/usr/lib/udev/mtp-probe',
        '/usr/lib/udev/rules.d/69-libmtp.rules',
        '/usr/lib/udev/hwdb.d/69-libmtp.hwdb',
    ),
    'libgphoto2': (
        '/usr/lib/libgphoto2.so.6',
        '/usr/lib/libgphoto2_port.so.12',
        '/usr/lib/udev/rules.d/40-gphoto.rules',
        '/usr/lib/udev/hwdb.d/20-gphoto.hwdb',
    ),
    'fuse3': (
        '/usr/bin/fusermount3',
        '/usr/lib/libfuse3.so.4',
    ),
    'systemd': (
        '/usr/lib/udev/rules.d/70-uaccess.rules',
        '/usr/lib/udev/rules.d/73-seat-late.rules',
    ),
}

WINDOW_INPUT_PACKAGES = ('gtk3', 'python-pyqt6', 'qt6-wayland', 'curl', 'unzip', 'nss',
                         'at-spi2-core', 'cups', 'alsa-lib', 'libxcomposite', 'libxdamage', 'libxrandr')
NETWORK_SHARES_PACKAGES = ("samba", "openssl", "ca-certificates-utils", "gvfs-smb", "gvfs-dnssd")
NETWORK_SHARES_MASKED_SERVICES = ("smb.service", "nmb.service", "samba.service")
GUEST_PACKAGES = tuple(dict.fromkeys((
    # Native own-profile and password services for the Account settings case.
    'accountsservice', 'shadow',
    'networkmanager',
    *FILE_EXPLORER_PACKAGES, *TRANSFER_DEVICE_GUEST_PACKAGES, *WINDOW_INPUT_PACKAGES, *NETWORK_SHARES_PACKAGES, 'xdg-desktop-portal',
    'cups-pk-helper', 'avahi', 'python-gobject', 'python-cairo', 'poppler',
    'python-evdev', 'vulkan-tools', 'vulkan-swrast', 'gdb', 'git', 'bubblewrap',
    # Existing nested interactive guests need the split graphics devices too.
    # https://archlinux.org/packages/extra/x86_64/qemu-desktop/
    'make', 'patch', 'qemu-desktop', 'qemu-img', 'cdrtools', 'weston', 'seatd',
    'ttf-dejavu', 'xorg-xkbcomp', 'xkeyboard-config', 'xorg-xlogo', 'xorg-xdpyinfo',
    'xorg-xev', 'xorg-xwininfo', 'xorg-xmessage', 'wmctrl', 'xclip', 'ffmpeg', 'libpulse', 'pipewire', 'pipewire-pulse',
    'wireplumber', 'libei', 'gstreamer', 'gst-plugin-pipewire', 'gst-plugins-base',
    'python-dbus', 'gtk4', 'gst-python', 'linux', 'mkinitcpio', 'btrfs-progs',
    'cloud-guest-utils', 'sudo')))


def base_plan(snapshots) -> resolver.Resolution:
    return resolver.resolve_base(snapshots, packages=BASE_PACKAGES, keyring=KEYRING,
                                 recipe_identity={'base_inputs_sha256': BASE_INPUTS_SHA256})


def base_floor(snapshots) -> tuple[resolver.HostPackage, ...]:
    """What the base disk holds, which the guest transaction keeps and never downgrades."""
    return resolver.installed_floor(base_plan(snapshots))


def authenticated_snapshots(*, cached_only=False) -> tuple[store.RepositoryDatabase, ...]:
    from .configuration import CACHE
    return tuple(store.authenticate_database(
        pinned_download(CACHE / 'arch-inputs' / (pin.sha256 + '.db'),
                        f'{ORIGIN}/repos/{pin.date}/{pin.repository}/os/x86_64/{pin.repository}.db',
                        pin.sha256, store.MAX_DATABASE_BYTES, cached_only=cached_only), pin) for pin in DATABASES)


def extract_medium_file(medium: Path, member: tuple[str, str], target: Path) -> Path:
    from .core import HostUnavailable
    if shutil.which('isoinfo') is None:
        raise HostUnavailable('isoinfo is missing; it reads the installer kernel from the pinned Arch medium. '
                              'Repair: sudo pacman -Syu --needed cdrtools. Verify: command -v isoinfo')
    path, sha256 = member
    with target.open('wb') as output:  # atomic-write: exempt a private build file, held to its pin before any use
        completed = subprocess.run(['isoinfo', '-R', '-i', str(medium), '-x', path], stdout=output,
                                   stderr=subprocess.PIPE, text=True, check=False)
    if completed.returncode != 0 or store.file_digest(target, MEDIUM_FILE_LIMIT)[0] != sha256:
        raise store.StoreError(f'the pinned Arch medium does not hold the expected {path}: {completed.stderr.strip()}')
    return target


def profile():
    return guest_profile('arch')


def capture_host() -> tuple[resolver.HostPackage, ...]:
    return resolver.capture_manifest(resolver.provider_names(profile()),
                                     resolver.read_installed_database(Path('/var/lib/pacman/local')))


def require_current_host(plan: resolver.Resolution) -> None:
    check_current_host_plan(plan, capture_host, (store.StoreError, OSError), 'Arch', 'pacman -Q')


class PlanningInputsUnavailable(store.StoreError):
    """VM keys are unknown until execution prepares authenticated inputs."""


def pinned_download(path: Path, url: str, sha256: str, limit: int, *, cached_only=False) -> bytes:
    try:
        if path.is_file() and path.stat().st_size <= limit:
            data = path.read_bytes()
            if len(data) <= limit and store.digest(data) == sha256:
                return data
        if cached_only:
            sources = ', '.join(f'{pin.repository} ({pin.date}, SHA-256 {pin.sha256})' for pin in DATABASES)
            raise PlanningInputsUnavailable('VM job keys are unknown until make check prepares authenticated pinned Arch '
                + sources + ' databases from ' + ORIGIN + '. Missing or corrupt input: ' + str(path))
        with urllib.request.urlopen(url, timeout=transport.SOCKET_TIMEOUT_SECONDS) as response:
            data = response.read(limit + 1)
        if len(data) > limit or store.digest(data) != sha256:
            raise store.StoreError('download disagrees with its pin: ' + url)
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, data)
        return data
    except store.StoreError:
        raise
    except (OSError, ValueError) as error:
        if isinstance(error, OSError) and error.errno in (errno.ENOSPC, errno.EDQUOT):
            raise
        raise store.StoreError('pinned Arch input is unavailable: ' + url) from error


@dataclass(frozen=True)
class ProvisioningStore:
    config: store.StoreConfig
    resolution: resolver.Resolution
    bootstrap: Path
    manifest: Path

    @property
    def log(self):
        return self.config.log


class ArchiveBackend:
    summarize_log = staticmethod(transport.summarize_log)

    @staticmethod
    def prepare_store(config: ProvisioningStore) -> bool:
        require_current_host(config.resolution)
        return ArchiveBackend.fill_store(config)

    @staticmethod
    def fill_store(config: ProvisioningStore) -> bool:
        """Authenticate every package the store will serve, before any guest asks."""
        pinned_download(config.bootstrap, KEYRING_URL, KEYRING.package_sha256, store.MAX_DATABASE_BYTES)
        trust = store.bootstrap_files(config.bootstrap, KEYRING)
        if not store.prepare_store(config.config):
            raise store.StoreError('the Arch package store cannot be prepared')
        # Guestfwd authenticates a whole object before sending any bytes.
        # Prepare cold archives here, under the builder's provisioning lock,
        # so pacman's unchanged low-speed bound measures local delivery.
        targets = tuple(resource.target for resource in config.config.resources if resource.package is not None)
        print(f"Preparing {len(targets)} authenticated packages before booting the acceptance guest.", flush=True)
        with tempfile.TemporaryDirectory(prefix='seeddesk-archive-prepare-') as directory:
            verify = store.GpgVerifier(Path(directory) / 'keyring', config.config.keyring, trust,
                                       reference_time=config.config.reference_time)
            instance = store.Store(config.config, verify)
            try:
                instance.seed_database(config.resolution.database_resource(), resolver.repository_bytes(config.resolution.packages))
                connection = store.Connection(instance)
                try:
                    connection.prefetch(targets)
                finally:
                    connection.log.close()
            finally:
                instance.log.close()
        return True


class PacmanQueries:
    def installed(self, package: str) -> str:
        return 'pacman -Q -- ' + shlex.quote(package) + ' >/dev/null 2>&1'

    listed = installed

    def describe(self, package: str) -> str:
        return 'pacman -Q -- ' + shlex.quote(package)

    def files(self, package: str) -> str:
        return 'pacman -Qlq -- ' + shlex.quote(package)

    def owner(self, path: str) -> str:
        return ('owner=$(pacman -Qqo -- ' + shlex.quote(path)
                + ') && printf "%s: %s\\n" "$owner" ' + shlex.quote(path))

    def ownership_line(self, package: str, path: str) -> str:
        # Consumers require both the queried path and the package identity.
        return f'{package}: {path}'


# The process keeps a frozen plan for its key; every use rechecks host libraries.
_PLANS: dict[str, resolver.Resolution] = {}
_ACTIVE: resolver.Resolution | None = None


@dataclass(frozen=True)
class ArchGuestRecipe(RollingGuestRecipe):
    name: str = 'arch'
    # Set from BASE_INPUTS_SHA256 where ARCH is made, below the installer.
    base_image_name: str = ''
    base_inputs_sha256: str = ''
    kernel_module_packages: tuple[str, ...] = ('linux',)
    guest_packages: tuple[str, ...] = GUEST_PACKAGES
    file_explorer_packages: tuple[str, ...] = FILE_EXPLORER_PACKAGES
    transfer_device_packages: tuple[str, ...] = TRANSFER_DEVICE_GUEST_PACKAGES
    window_input_packages: tuple[str, ...] = WINDOW_INPUT_PACKAGES
    idle_services: tuple[str, ...] = ('systemd-tmpfiles-clean.timer', 'systemd-tmpfiles-clean.service')
    host_policy_filename: str = 'seeddesk-host-install.pkg.tar.xz'
    # PDFio expands copies before the IPP backend sends them (OpenPrinting/libcupsfilters#233), and
    # `pdfioFileCreatePage` unconditionally injects DefaultRGB/CalRGB unlike the 2.1.2 QPDF path,
    # altering DeviceRGB interpretation. Keep the other assertions.
    capabilities: ClassVar[dict[str, dict[str, object]]] = {
        "pdf-hardware-copy-preservation": {
            "available": False,
            "reason": 'libcupsfilters 2.2.1.r23.gdee3b387 applies PDF copies before the IPP backend applies them again; OpenPrinting/libcupsfilters#233; remove when the recipe supplies 2.1.2 hardware-copy handling or an equivalent',
        },
        "pdf-device-rgb-preservation": {
            "available": False,
            "reason": 'libcupsfilters 2.2.1.r23.gdee3b387 with PDFio 1.6.5 injects DefaultRGB CalRGB on every created page via pdfioFileCreatePage; the ordinary 2.1.2 QPDF path never calls add_cm; remove when the recipe supplies a non-injecting path',
        },
    }
    package_store: ClassVar = ArchiveBackend
    package_queries: ClassVar = PacmanQueries()
    # Arch udisks2 mounts removable filesystems below /run/media.
    removable_mount_root: ClassVar = '/run/media/seedtest'
    display_manager_packages: ClassVar = (
        'lightdm', 'lightdm-gtk-greeter', 'at-spi2-core', 'xorg-server', 'xorg-xauth', 'xf86-input-libinput',
    )
    executable_candidates: ClassVar = {
        'sshd': ('/usr/bin/sshd', '/usr/sbin/sshd'),
        'sftp-server': ('/usr/lib/ssh/sftp-server', '/usr/lib/openssh/sftp-server'),
        'lpinfo': ('/usr/bin/lpinfo', '/usr/sbin/lpinfo'),
        'ippeveprinter': ('/usr/bin/ippeveprinter', '/usr/sbin/ippeveprinter'),
        'runuser': ('/usr/bin/runuser', '/usr/sbin/runuser'),
        'vulkaninfo': ('/usr/bin/vulkaninfo',),
        'polkit-agent-helper': ('/usr/lib/polkit-1/polkit-agent-helper-1',),
    }
    # polkit 127 uses a root socket-activated helper instead of setuid:
    # https://github.com/polkit-org/polkit/blob/127/data/polkit-agent-helper@.service.in
    polkit_helper_mode_bits: int = 0o1
    polkit_agent_socket: str | None = '/run/polkit/agent-helper.socket'
    printing: ClassVar = PrintingFacts(('avahi-daemon', 'cups'), (), ('cups.socket', 'cups.service'), '/etc/polkit-1/rules.d')
    file_explorer_artifacts: ClassVar = {
        'sshfs': ('/usr/bin/sshfs',), 'fuse3': ('/usr/bin/fusermount3',),
        'openssh': ('/usr/bin/ssh', '/usr/bin/ssh-agent', '/usr/bin/ssh-add', '/usr/bin/ssh-keygen', '/usr/bin/sshd', '/usr/lib/ssh/sftp-server'),
        'udisks2': ('/usr/lib/udisks2/udisksd', '/usr/lib/systemd/system/udisks2.service', '/usr/share/dbus-1/system-services/org.freedesktop.UDisks2.service', '/usr/share/dbus-1/system.d/org.freedesktop.UDisks2.conf', '/usr/share/polkit-1/actions/org.freedesktop.UDisks2.policy'),
        'polkit': ('/usr/lib/polkit-1/polkitd', '/usr/lib/polkit-1/polkit-agent-helper-1', '/usr/bin/pkcheck', '/usr/lib/systemd/system/polkit.service', '/usr/share/dbus-1/system-services/org.freedesktop.PolicyKit1.service', '/usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf', '/usr/lib/pam.d/polkit-1', '/usr/lib/systemd/system/polkit-agent-helper.socket', '/usr/lib/systemd/system/polkit-agent-helper@.service'),
        'dbus': ('/usr/bin/dbus-daemon',), 'util-linux': ('/usr/bin/lsblk',),
        'coreutils': ('/usr/bin/df',), 'xdg-utils': ('/usr/bin/xdg-open',),
        'dosfstools': ('/usr/bin/mkfs.vfat',),
        '7zip': ('/usr/bin/7z', '/usr/lib/7zip/7z', '/usr/lib/7zip/7z.so'),
    }
    transfer_device_artifacts: ClassVar = TRANSFER_DEVICE_PACKAGE_ARTIFACTS
    file_chooser_artifacts: ClassVar = {
        'xdg-desktop-portal': ('/usr/lib/xdg-document-portal', '/usr/lib/xdg-permission-store',
                               '/usr/share/dbus-1/services/org.freedesktop.portal.Documents.service',
                               '/usr/share/dbus-1/services/org.freedesktop.impl.portal.PermissionStore.service')}

    def plan(self, public_key: str, *, cached_only=False) -> resolver.Resolution:
        from .configuration import CACHE, GUEST_DISK_SIZE
        global _ACTIVE
        manifest = capture_host()
        if public_key in _PLANS:
            _PLANS[public_key].require_same_host(manifest)
            _ACTIVE = _PLANS[public_key]
            return _ACTIVE
        snapshots = []
        for pin in DATABASES:
            data = pinned_download(CACHE / 'arch-inputs' / (pin.sha256 + '.db'),
                                   f'{ORIGIN}/repos/{pin.date}/{pin.repository}/os/x86_64/{pin.repository}.db',
                                   pin.sha256, store.MAX_DATABASE_BYTES, cached_only=cached_only)
            snapshots.append(store.authenticate_database(data, pin))
        exact = []
        for path in sorted(Path('/var/lib/pacman/sync').glob('*.db')):
            exact.append(resolver.freeze_sync_database(path, path.stem))
        requirements = profile()
        recipe_identity = {
            'revision': 2, 'base_inputs_sha256': self.base_inputs_sha256,
            'guest_disk_size': GUEST_DISK_SIZE, 'library_needs': list(NATIVE_LIBRARY_NEEDS),
            'public_key': public_key.strip(), 'cloud_config_sha256': store.digest(self.cloud_config(public_key, 'CACHE_KEY').encode()),
            'pam_sha256': store.digest((requirements_root() / requirements.unlock_pam_policy).read_bytes()),
            'boot_discovery_sha256': store.digest(Path(boot.__file__).read_bytes()),
        }
        result = resolver.resolve(manifest, snapshots, exact=exact, guest_packages=self.guest_packages,
                                  bootstrap=base_floor(snapshots), keyring=KEYRING, recipe_identity=recipe_identity)
        _PLANS[public_key] = _ACTIVE = result
        return result

    def prepare_planning_inputs(self) -> None:
        """Called by gate execution under the same typed lock as provisioning."""
        from .configuration import CACHE
        for pin in DATABASES:
            url = f'{ORIGIN}/repos/{pin.date}/{pin.repository}/os/x86_64/{pin.repository}.db'
            print(f'Preparing authenticated guest planning database {pin.repository}: {url} (SHA-256 {pin.sha256})', flush=True)
            data = pinned_download(CACHE / 'arch-inputs' / (pin.sha256 + '.db'),
                                   url, pin.sha256, store.MAX_DATABASE_BYTES)
            store.authenticate_database(data, pin)

    def cache_identity(self, public_key: str) -> tuple[str, dict[str, object]]:
        # Defined on this class so scripts/parents_mode_check.py traces image text in this module.
        return self._identity(public_key, cached_only=False)

    def _identity(self, public_key: str, *, cached_only) -> tuple[str, dict[str, object]]:
        return resolve_guest_identity(
            lambda: self.plan(public_key, cached_only=cached_only),
            unavailable_cls=PlanningInputsUnavailable, error_types=(store.StoreError, OSError),
            failure_template='Arch acceptance guest cannot be planned: {error}. Repair: update the host completely and retain exact signed package metadata. Verify: pacman -Q',
        )

    def base_installer(self, work: Path) -> BaseInstaller:
        from .configuration import CACHE
        from .core import pinned_file
        base = base_plan(authenticated_snapshots())
        medium = pinned_file(CACHE / 'arch-inputs' / ISO_URL.rsplit('/', 1)[1], ISO_URL, ISO_SHA256,
                             'pinned Arch installation medium')
        kernel = extract_medium_file(medium, ISO_KERNEL, work / 'installer-vmlinuz')
        initrd = extract_medium_file(medium, ISO_INITRD, work / 'installer-initrd')
        log = work / 'package-store.log'
        config = ProvisioningStore(
            store.StoreConfig(CACHE / 'arch-package-store', (*base.resources(ORIGIN), base.database_resource()),
                              KEYRING, log, reference_time=SIGNATURE_REFERENCE_TIME),
            base, CACHE / 'arch-inputs/keyring.pkg.tar.zst', log.with_suffix('.config.json'))
        ArchiveBackend.fill_store(config)
        trust = store.bootstrap_files(config.bootstrap, KEYRING)
        command = store.serve_command(config=config.config, manifest=config.manifest, bootstrap=config.bootstrap)
        return BaseInstaller(
            medium=medium, kernel=kernel, initrd=initrd, command_line=ISO_COMMAND_LINE, disk_size=BASE_DISK_SIZE,
            user_data=lambda public_key, host_key: render_installer_config(public_key, base, trust, host_key=host_key),
            # Only the store and the harness's SSH reach the installer: no
            # route leads out, so nothing outside the pins can enter the disk.
            netdev=lambda port: guest_netdev_command(port, command, restrict=True),
            packages=tuple(value.record.identity() for value in base.packages), store_log=log)

    network_shares: ClassVar = NetworkSharesGuestFacts(
        executable_candidates={"smbd": ("/usr/bin/smbd",), "smbpasswd": ("/usr/bin/smbpasswd",), "openssl": ("/usr/bin/openssl",)},
        trust_directory="/etc/ca-certificates/trust-source/anchors", trust_refresh=("/usr/bin/update-ca-trust",),
        masked_services=NETWORK_SHARES_MASKED_SERVICES,
        package_artifacts={
            "samba": ("/usr/bin/smbd", "/usr/bin/smbpasswd"),
            "openssl": ("/usr/bin/openssl",),
            "ca-certificates-utils": ("/usr/bin/update-ca-trust",),
            "gvfs-smb": ("/usr/lib/gvfsd-smb", "/usr/share/gvfs/mounts/smb.mount"),
            "gvfs-dnssd": ("/usr/lib/gvfsd-dav", "/usr/share/gvfs/mounts/dav.mount"),
        },
    )

    def package_command(self) -> str:
        # One complete transaction includes every curated record. No refresh-only
        # operation or first partial install can leave a mixed rolling system.
        return ('systemctl mask --quiet ' + ' '.join(NETWORK_SHARES_MASKED_SERVICES) + '\n'
                + 'pacman -Syu --noconfirm -- ' + ' '.join(self.guest_packages))

    def store_config(self, log: Path) -> ProvisioningStore:
        from .configuration import CACHE
        if _ACTIVE is None:
            raise store.StoreError('the Arch guest must be planned before provisioning')
        require_current_host(_ACTIVE)
        config = store.StoreConfig(CACHE / 'arch-package-store',
                                   (*_ACTIVE.resources(ORIGIN), _ACTIVE.database_resource()), KEYRING, log,
                                   external=((WINDOW_CHROME_SHA256, WINDOW_CHROME_URL),),
                                   reference_time=SIGNATURE_REFERENCE_TIME)
        return ProvisioningStore(config, _ACTIVE, CACHE / 'arch-inputs/keyring.pkg.tar.zst', log.with_suffix('.config.json'))

    @contextmanager
    def additional_package_store(self, log: Path, additional: tuple[str, ...], case: str):
        from .configuration import CACHE
        if _ACTIVE is None:
            raise store.StoreError('the guest must have a frozen package plan')
        require_current_host(_ACTIVE)
        snapshots = tuple(store.authenticate_database(
            pinned_download(CACHE / 'arch-inputs' / (pin.sha256 + '.db'),
                f'{ORIGIN}/repos/{pin.date}/{pin.repository}/os/x86_64/{pin.repository}.db',
                pin.sha256, store.MAX_DATABASE_BYTES), pin) for pin in DATABASES)
        exact = tuple(resolver.freeze_sync_database(path, path.stem)
            for path in sorted(Path('/var/lib/pacman/sync').glob('*.db')))
        packages = (*self.guest_packages, *additional)
        plan = resolver.resolve(_ACTIVE.host, snapshots, exact=exact,
            guest_packages=packages, bootstrap=_ACTIVE.bootstrap, keyring=KEYRING,
            recipe_identity={'case': case})
        previous = {p.record.name: p.record.identity() for p in _ACTIVE.packages}
        selected = {p.record.name: p.record.identity() for p in plan.packages}
        if any(selected.get(name) != record for name, record in previous.items()):
            raise store.StoreError('case packages would change the sealed guest package versions')
        config = store.StoreConfig(CACHE / 'arch-package-store',
            (*plan.resources(ORIGIN), plan.database_resource()), KEYRING, log,
            reference_time=SIGNATURE_REFERENCE_TIME)
        instance = store.Store(config, lambda *_: None)
        try:
            instance.seed_database(plan.database_resource(), resolver.repository_bytes(plan.packages))
            yield (lambda: store.Connection(instance), plan)
        finally:
            instance.log.close()

    def _pacman_db_fetch(self, port: int, plan, temp_db: str) -> tuple[str, str]:
        source = pacman_config(plan.vm_image).replace(
            f'http://{transport.GUEST_ADDRESS}', f'http://10.0.2.2:{port}')
        database = plan.database_resource()
        fetch = (f"curl --fail -o {temp_db} http://10.0.2.2:{port}{database.target}\n"
                 f"echo '{database.sha256}  {temp_db}' | sha256sum --check --strict\n"
                 f"install -m 0644 {temp_db} /var/lib/pacman/sync/seeddesk.db")
        return source, fetch

    def account_install_store_command(self, port: int, plan) -> str:
        source, fetch = self._pacman_db_fetch(port, plan, '/tmp/seeddesk-account.db')
        return f'''sudo bash -eu <<'ACCOUNT_PACKAGES'
test ! -e /etc/pacman.conf.seeddesk-account-saved
cp -p /etc/pacman.conf /etc/pacman.conf.seeddesk-account-saved
printf %s {shlex.quote(source)} > /etc/pacman.conf
{fetch}
ACCOUNT_PACKAGES'''

    def account_install_resolution_command(self, names: str) -> str:
        return "sudo pacman --print --print-format '%l' -Syu --noconfirm -- " + names

    def account_install_store_restore_command(self) -> str:
        return 'sudo mv -f /etc/pacman.conf.seeddesk-account-saved /etc/pacman.conf'

    def package_cache_clean_command(self) -> str:
        # The packages a case installed stay in pacman's cache, on a guest
        # disk the host keeps in its memory, until the guest ends. `-Scc`
        # would ask, and --noconfirm answers its question with no.
        return "sudo find /var/cache/pacman/pkg -maxdepth 1 -type f -name '*.pkg.tar*' -delete"

    def display_manager_install_command(self, port: int, plan) -> str:
        source, fetch = self._pacman_db_fetch(port, plan, '/tmp/seeddesk-dm.db')
        return f'''sudo bash -eu <<'DM_PACKAGES'
printf %s {shlex.quote(source)} > /etc/pacman-seeddesk-dm.conf
trap 'rm -f /etc/pacman-seeddesk-dm.conf' EXIT
{fetch}
pacman --config /etc/pacman-seeddesk-dm.conf -S --noconfirm -- {' '.join(self.display_manager_packages)}
DM_PACKAGES'''

    def netdev(self, port: int, config: ProvisioningStore) -> str:
        require_current_host(config.resolution)
        command = store.serve_command(config=config.config, manifest=config.manifest, bootstrap=config.bootstrap)
        return guest_netdev_command(port, command)

    def host_policy_install_command(self) -> str:
        return 'sudo pacman -U --noconfirm -- ' + shlex.quote('/mnt/seeddesk-artifacts/' + self.host_policy_filename) + '; '

    def cloud_config(self, public_key: str, cache_key: str, host_key: GuestHostKey | None = None) -> str:
        if cache_key != 'CACHE_KEY':
            if _ACTIVE is None:
                raise store.StoreError('cloud-config requires the exact frozen Arch plan')
            if host_key is None:
                expected_key = _ACTIVE.vm_image
            else:
                from .provisioning import cache_identity
                expected_key = cache_identity(public_key, host_key.public)[0]
            if cache_key != expected_key:
                raise store.StoreError('cloud-config requires the exact frozen Arch plan')
        return render_cloud_config(self, public_key, cache_key, None if cache_key == 'CACHE_KEY' else _ACTIVE,
                                   host_key=host_key)

    def boot_fact_command(self) -> str:
        return rolling_boot_fact_command("pacman -Q | sed 's/^/package /'", '/etc/pacman.conf')

    def verify_boot_facts(self, facts: list[str], cache_key: str, repair_image: Path) -> None:
        if _ACTIVE is None:
            raise store.StoreError('no frozen Arch plan for boot validation')
        require_current_host(_ACTIVE)
        expected = {value.record.name: value.record.version for value in _ACTIVE.packages}
        actual = dict(line.partition(' ')[2].split() for line in facts if line.partition(' ')[0] == 'package')
        check_rolling_boot_facts(
            facts, cache_key, repair_image, expected_packages=expected, actual_packages=actual,
            repo_config_digest=store.digest(pacman_config(_ACTIVE.vm_image).encode()),
            repo_config_path='/etc/pacman.conf', distro_label='Arch',
        )

    def stack_command(self) -> str:
        return 'uname -a; df -h /; cat /etc/pacman.conf; pacman -Q'


requirements_root = guest_requirements_root


def pacman_config(cache_key: str, *, keyring: str | None = None) -> str:
    keyring_line = f'GPGDir = {keyring}\n' if keyring else ''
    return f'''[options]
Architecture = x86_64
SigLevel = PackageRequired PackageTrustedOnly DatabaseNever
LocalFileSigLevel = Optional
ParallelDownloads = 1
{keyring_line}[seeddesk]
Server = http://{transport.GUEST_ADDRESS}/arch/{cache_key}/seeddesk
'''


def frozen_pacman_keyring(directory: str) -> str:
    """Shell lines making a fresh pacman keyring using `faked-system-time` at the snapshot moment,
    with no keyserver. A boot-initialized local key has a timestamp after the snapshot, which gpg
    would refuse as made in the future.
    """
    keyring = shlex.quote(directory)
    option = '' if directory == GUEST_PACMAN_KEYRING else f' --gpgdir {keyring}'
    clock = shlex.quote('faked-system-time ' + faked_system_time(SIGNATURE_REFERENCE_TIME))
    return f'''gpgconf --homedir {keyring} --kill all || true
rm -rf {keyring}
install -d -m 0755 {keyring}
printf '%s\\n' {clock} > {keyring}/gpg.conf.new && mv -- {keyring}/gpg.conf.new {keyring}/gpg.conf
pacman-key{option} --init
pacman-key{option} --populate archlinux'''


def trust_file_writes(trust_files: dict[str, bytes] | None) -> list[dict[str, str]]:
    """NoCloud writes of the pinned trust files over the system's own keyring package's."""
    import base64
    return [{'path': '/usr/share/pacman/keyrings/' + name, 'permissions': '0644', 'encoding': 'b64',
             'content': base64.b64encode(trust_files[name]).decode() if trust_files else name.upper() + '_BASE64'}
            for name in ('archlinux.gpg', 'archlinux-trusted', 'archlinux-revoked')]


def render_cloud_config(recipe: ArchGuestRecipe, public_key: str, cache_key: str,
                        plan: resolver.Resolution | None = None,
                        trust_files: dict[str, bytes] | None = None,
                        *, host_key: GuestHostKey | None = None) -> str:
    from .configuration import CACHE_FAILURE_MARKER

    expected = {value.record.name: value.record.version for value in plan.packages} if plan else {'RESOLVED_PACKAGES': 'VERSION'}
    database_sha256 = plan.database_resource().sha256 if plan else 'CURATED_DATABASE_SHA256'
    package_image = plan.vm_image if plan else cache_key
    if plan and trust_files is None:
        from .configuration import CACHE
        path = CACHE / 'arch-inputs/keyring.pkg.tar.zst'
        pinned_download(path, KEYRING_URL, KEYRING.package_sha256, store.MAX_DATABASE_BYTES)
        trust_files = store.bootstrap_files(path, KEYRING)
    writes = common_rolling_prefix_writes(
        recipe.name, json.dumps(expected, sort_keys=True) + '\n', Path(boot.__file__).read_text(),
        extra_before_network=[{'path': '/etc/pacman.conf', 'permissions': '0644', 'content': pacman_config(package_image)}],
    )
    writes.append({'path': '/etc/mkinitcpio.conf', 'permissions': '0644', 'content': MKINITCPIO_CONFIG})
    writes.extend(desktop_session_writes(recipe.user))
    sonames = set()
    for package in plan.host if plan else ():
        for provided in package.provides:
            name, operation, version = resolver.relation(provided)
            if '.so' in name:
                if ':' in name:
                    sonames.add(name.split(':', 1)[1])
                elif version is None:
                    sonames.add(name)
                else:
                    # ALPM v1 encodes interface version or unversioned SONAME plus ELF class
                    # (`alpm-sonamev1.7.html`); `rpartition('-')` preserves hyphens in library names
                    # such as JNI.
                    interface, separator, elf_class = version.rpartition('-')
                    if operation != '=' or not separator or elf_class not in ('32', '64'):
                        raise resolver.ResolutionError('unsupported host soname provision: ' + provided)
                    sonames.add(interface if interface.endswith('.so') else name + '.' + interface)
    version_check = '''import json, subprocess
from pathlib import Path
expected = json.loads(Path('/etc/seeddesk-vm-packages.json').read_text())
actual = dict(line.split() for line in subprocess.check_output(['pacman', '-Q'], text=True).splitlines())
if actual != expected: raise SystemExit('installed packages differ from the resolved transaction')
'''
    version_check += "sonames = " + repr(sorted(sonames)) + "\n"
    version_check += '''listed = {line.strip().split()[0] for line in subprocess.check_output(['ldconfig', '-p'], text=True).splitlines()[1:] if line.strip()}
if not set(sonames) <= listed: raise SystemExit('guest is missing required host sonames: ' + repr(set(sonames) - listed))
'''
    writes.append({'path': '/usr/local/libexec/seeddesk-verify-packages', 'permissions': '0755', 'content': version_check})
    writes.extend(cache_finalize_writes(
        recipe.user, cache_key, python_bin='python',
        create_guest_dirs='install -d -m 0755 /mnt/seeddesk-artifacts /opt/seeddesk',
    ))
    writes.extend(trust_file_writes(trust_files))
    transaction = 'pacman -Syu --noconfirm -- ' + shlex.join(sorted(expected))
    script = f'''set -eux
{atomic_failure_trap(CACHE_FAILURE_MARKER)}
# The base disk has cloud-guest-utils and a Btrfs root, last on the disk.
btrfs filesystem resize max /
# Trust is established before the first package transaction, as of the snapshot.
{frozen_pacman_keyring(GUEST_PACMAN_KEYRING)}
rm -f /var/lib/pacman/sync/*.db /var/lib/pacman/sync/*.db.sig
curl --fail --connect-timeout 20 --max-time 600 -o /tmp/seeddesk.db http://{transport.GUEST_ADDRESS}/arch/{package_image}/seeddesk/seeddesk.db
echo '{database_sha256}  /tmp/seeddesk.db' | sha256sum --check --strict
install -m 0644 /tmp/seeddesk.db /var/lib/pacman/sync/seeddesk.db
# ALPM must validate the whole curated transaction, including replacements.
systemctl mask {' '.join(recipe.network.masked_services)}
pacman -Syu --print-format '%n %v' -- {' '.join(sorted(expected))}
{transaction}
python /usr/local/libexec/seeddesk-verify-packages
# Every connection comes from the forwarder's one address: no sshd penalty may shut the harness out.
{sshd_harness_policy_command()}
{chrome_install_lines(WINDOW_CHROME_URL, WINDOW_CHROME_SHA256, 'install -d -m 0755 /opt/seeddesk/browser')}
printf '%s\\n' '{recipe.user}:{recipe.password}' | chpasswd
usermod -aG {','.join(recipe.device_groups)} {recipe.user}
# Generate the root-storage initramfs and bootloader for the installed kernel.
mkinitcpio -P
grub-mkconfig -o /boot/grub/grub.cfg
{nocloud_reboot_tail(recipe.idle_services, recipe.network.masked_services)}
'''
    return render_nocloud_json(recipe, public_key, writes, script, host_key=host_key)


# The harness's SSH account in the installer's live system, as in every guest.
ARCH_INSTALLER_USER = 'seedtest'


def render_installer_config(public_key: str, base: resolver.Resolution | None = None,
                            trust_files: dict[str, bytes] | None = None,
                            *, host_key: GuestHostKey | None = None) -> str:
    """Installer NoCloud config (or its identity template when `base=None`): partitions, installs
    `base` via pacstrap with a snapshot-dated keyring, and sets up GRUB/cloud-init/SSH. Leaves no
    SSH host key, pacman keyring, or machine identity on disk; guest provisioning supplies those.
    """
    # The markers live in the installer's memory and never on the disk, so the
    # template the base inputs cover names them by placeholder; it is rendered
    # at import, before the harness configuration may be read.
    if base:
        from .configuration import CACHE_FAILURE_MARKER as failure, CACHE_READY_MARKER as ready
    else:
        failure, ready = 'CACHE_FAILURE_MARKER', 'CACHE_READY_MARKER'
    key = base.vm_image if base else 'BASE_KEY'
    database_sha256 = base.database_resource().sha256 if base else 'BASE_DATABASE_SHA256'
    names = ' '.join(value.record.name for value in base.packages) if base else 'BASE_PACKAGE_NAMES'
    grub_defaults = shlex.join(('GRUB_TIMEOUT=1', 'GRUB_CMDLINE_LINUX_DEFAULT="console=tty0 console=ttyS0,115200"',
                                'GRUB_TERMINAL="serial console"', 'GRUB_SERIAL_COMMAND="serial --speed=115200"'))
    script = f'''set -eux
trap 'status=$?; if test "$status" -ne 0; then printf "%s\\n" "$status" > {failure}.new && mv -- {failure}.new {failure}; fi' EXIT
{frozen_pacman_keyring(INSTALLER_KEYRING)}
# A BIOS boot partition for GRUB, then the Btrfs root, last so the guest can grow it.
sgdisk --clear --new=1:0:+1M --typecode=1:ef02 --change-name=1:bios --new=2:0:0 --typecode=2:8304 --change-name=2:root /dev/vda
udevadm settle
mkfs.btrfs -q -L root /dev/vda2
mount -o compress=zstd:1 /dev/vda2 /mnt
{private_directories.private_directory_command('/mnt/var/lib/pacman/sync', mode=0o755)}
curl --fail --connect-timeout 20 --max-time 600 -o /mnt/var/lib/pacman/sync/seeddesk.db http://{transport.GUEST_ADDRESS}/arch/{key}/seeddesk/seeddesk.db
echo '{database_sha256}  /mnt/var/lib/pacman/sync/seeddesk.db' | sha256sum --check --strict
# Every planned package by name, from the store alone: the disk holds exactly the plan.
pacstrap -C {INSTALLER_PACMAN_CONFIG} -G -M /mnt {names}
genfstab -U /mnt >> /mnt/etc/fstab
# Nothing reads the new system's files until it first boots, after this script.
printf %s {shlex.quote(MKINITCPIO_CONFIG)} > /mnt/etc/mkinitcpio.conf  # atomic-write: exempt the unbooted target disk
printf '%s\\n' {grub_defaults} >> /mnt/etc/default/grub  # atomic-write: exempt the unbooted target disk
# A first boot (no machine identity yet) asks on the console for whatever is unset.
systemd-firstboot --root=/mnt --locale=C.UTF-8 --keymap=us --timezone=UTC --hostname=archlinux
arch-chroot /mnt mkinitcpio -P
arch-chroot /mnt grub-install --target=i386-pc /dev/vda
arch-chroot /mnt grub-mkconfig -o /boot/grub/grub.cfg
# The target's own units, never the live system's runtime masks.
systemctl --root=/mnt enable {' '.join(BASE_SERVICES)}
ln -sf /run/systemd/resolve/stub-resolv.conf /mnt/etc/resolv.conf
rm -f /mnt/etc/machine-id /mnt/var/lib/pacman/sync/* /mnt/var/cache/pacman/pkg/*
if test -e /mnt/etc/pacman.d/gnupg || ls /mnt/etc/ssh/ssh_host_* >/dev/null 2>&1; then
    echo 'the base disk holds a pacman keyring or SSH host key' >&2
    exit 1
fi
umount -R /mnt
sync
echo ready > {ready}.new && mv -- {ready}.new {ready}
'''
    document = {
        'users': [{'name': ARCH_INSTALLER_USER, 'groups': ['wheel'], 'shell': '/bin/bash',
                   'sudo': 'ALL=(ALL) NOPASSWD:ALL', 'ssh_authorized_keys': [public_key.strip()]}],
        **cloud_init_host_keys(host_key),
        'write_files': [{'path': SSHD_LOGIN_DROP_IN, 'permissions': '0644', 'content': SSHD_LOGIN_DROP_IN_TEXT},
                        {'path': INSTALLER_PACMAN_CONFIG, 'permissions': '0644',
                         'content': pacman_config(key, keyring=INSTALLER_KEYRING)},
                        *trust_file_writes(trust_files)],
        'runcmd': [script],
        'final_message': 'SeedDesk base disk installed',
    }
    # JSON is a YAML subset accepted by NoCloud, with no shell/YAML interpolation.
    return '#cloud-config\n' + json.dumps(document, indent=2) + '\n'


def base_inputs() -> dict[str, object]:
    """Everything that decides the base disk's contents; its digest names the disk."""
    return {
        'revision': 1,
        'medium': {'url': ISO_URL, 'sha256': ISO_SHA256, 'signer': ISO_SIGNER,
                   'signature_sha256': ISO_SIGNATURE_SHA256, 'kernel': list(ISO_KERNEL),
                   'initrd': list(ISO_INITRD), 'command_line': ISO_COMMAND_LINE},
        'databases': [asdict(pin) for pin in DATABASES], 'keyring': asdict(KEYRING),
        'packages': list(BASE_PACKAGES), 'services': list(BASE_SERVICES), 'disk_size': BASE_DISK_SIZE,
        'signature_reference_time': SIGNATURE_REFERENCE_TIME,
        'installer_sha256': store.digest(render_installer_config('PUBLIC_KEY').encode()),
        # The plan follows from the pins and names through the resolver.
        'resolver_sha256': store.digest(Path(resolver.__file__).read_bytes()),
    }


BASE_INPUTS_SHA256 = store.digest(store.canonical(base_inputs()))
ARCH = ArchGuestRecipe(base_image_name=f'arch-base-{BASE_INPUTS_SHA256[:16]}-x86_64.qcow2',
                       base_inputs_sha256=BASE_INPUTS_SHA256)
