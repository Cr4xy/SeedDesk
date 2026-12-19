"""The native Fedora 44 acceptance guest; planning is lazy and precedes compilation."""
from __future__ import annotations

from dataclasses import asdict, dataclass, replace
from contextlib import contextmanager
from pathlib import Path
import errno
import json
import shlex
import subprocess
import tempfile
import urllib.error
import urllib.request
from typing import ClassVar

import atomic_file
from host_pressure import dilated, timeout_report
from . import package_store as transport
from .arch_packages.recipe_data import NATIVE_LIBRARY_NEEDS
from .fedora_packages import boot, repodata, resolver, rpm, store
from .guest_facts import GuestHostKey, PrintingFacts, sshd_harness_policy_command
from .guest_recipe_common import (
    RollingGuestRecipe, WINDOW_CHROME_SHA256, WINDOW_CHROME_URL, atomic_failure_trap,
    cache_finalize_writes, check_current_host_plan, check_rolling_boot_facts, chrome_install_lines,
    common_rolling_prefix_writes, desktop_session_writes, guest_netdev_command, guest_profile,
    guest_requirements_root, nocloud_reboot_tail, render_nocloud_json, resolve_guest_identity,
    rolling_boot_fact_command,
)
from .network_shares_guest import NetworkSharesGuestFacts

RELEASE = 'fedora-44'
# Fedora empties releases/44 and updates/44 ~2 weeks after EOL, moving byte-identical files to
# /pub/archive/ (scripts/durable_download_check.py), so downloads fall back to archive URLs. Generic
# Cloud Base boots on QEMU's default SeaBIOS via a GPT BIOS boot partition and MBR GRUB beside the
# UEFI partition.
IMAGE_URL = 'https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-44-1.7.x86_64.qcow2'
IMAGE_ARCHIVE_URL = 'https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-44-1.7.x86_64.qcow2'
IMAGE_SHA256 = '28680fe5b371a5a82ebf43a31926e086a168e59949d03969c5093e7071f90b7f'
# The image digest above is the one Fedora's clearsigned CHECKSUM names; that
# file's signature verified against the Fedora 44 key below.
IMAGE_CHECKSUM_URL = 'https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Cloud/x86_64/images/Fedora-Cloud-44-1.7-x86_64-CHECKSUM'
IMAGE_CHECKSUM_ARCHIVE_URL = 'https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Cloud/x86_64/images/Fedora-Cloud-44-1.7-x86_64-CHECKSUM'
IMAGE_CHECKSUM_SHA256 = 'a436186ff0e930d77637d03e6f357206b686c4ef3fcde234b6f1da63041d4b32'
KEY = resolver.KeyPin('36F612DCF27F7D1A48A835E4DBFCF71C6D9F90A6',
                      '93642aec521a1e5e96dd715f7ae0ec0850ebc9de09a94ce03cae5263f26cc18a')
KEY_FILE = Path(__file__).parent / 'fedora_packages/fedora-44-primary.asc'
ORIGINS = resolver.Origins(
    release='https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/os',
    release_archive='https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Everything/x86_64/os',
    updates='https://dl.fedoraproject.org/pub/fedora/linux/updates/44/Everything/x86_64',
    updates_archive='https://dl.fedoraproject.org/pub/archive/fedora/linux/updates/44/Everything/x86_64',
    # rolling by design: only a later attempt behind the release and updates
    # trees and their archive. Koji prunes some of its signed copies.
    koji='https://kojipkgs.fedoraproject.org/packages',
    codecs='https://codecs.fedoraproject.org/openh264/44/x86_64')
# The release repository is immutable after release. Fedora's metalink names
# this repomd.xml digest, and that repomd.xml names the index below.
RELEASE_REPOMD_SHA256 = 'da3845427d188097f6fd71b417a039bdfb8efefc4f38ca44b5cbb94f95a18991'
RELEASE_INDEX = repodata.MetadataPin(
    'repodata/9db91ff58cf194bf374b1b89073fa52066b5cde56a950b9d74dde3458f283500-primary.sqlite.zst',
    '9db91ff58cf194bf374b1b89073fa52066b5cde56a950b9d74dde3458f283500', 40437727,
    '95001f00981f0d3ec9e3600219da049571b20ecb0017fca279bf7361696dc773', 188653568)
BOOTSTRAP_FILE = Path(__file__).parent / 'fedora_packages/bootstrap_manifest.json'
INPUTS = 'fedora-inputs'
UPDATES_PIN = 'recorded-updates-index.json'
UPDATES_PREFIX = 'updates-'
GUEST_KEY_PATH = '/etc/pki/rpm-gpg/seeddesk-fedora-44-primary'
# dnf reads only this directory in the sealed guest, which holds no
# repository; provisioning and cases name their own exact repository.
REPOSITORY_DIRECTORY = '/etc/seeddesk/dnf.repos.d'
PROVISIONING_REPOSITORIES = '/etc/seeddesk/provisioning.repos.d'

FILE_EXPLORER_PACKAGES = ('fuse-sshfs', 'fuse3', 'openssh', 'openssh-clients', 'openssh-server', 'udisks2',
                          'polkit', 'dbus-daemon', 'util-linux', 'coreutils', 'xdg-utils', '7zip', 'dosfstools')
# Native transfer components and their shipped artifacts. These facts are for
# the separately approved transfer scenario, not the existing disk assertions.
TRANSFER_DEVICE_GUEST_PACKAGES = (
    'gvfs', 'gvfs-client', 'gvfs-fuse', 'gvfs-mtp', 'gvfs-gphoto2', 'glib2', 'libgudev', 'libusb1',
    'libmtp', 'libgphoto2', 'fuse3', 'fuse3-libs', 'systemd-udev',
)
TRANSFER_DEVICE_PACKAGE_ARTIFACTS: dict[str, tuple[str, ...]] = {
    'gvfs': (
        '/usr/libexec/gvfsd',
        '/usr/lib64/gvfs/libgvfsdaemon.so',
        '/usr/share/dbus-1/services/org.gtk.vfs.Daemon.service',
        '/usr/lib/systemd/user/gvfs-daemon.service',
    ),
    'gvfs-client': (
        '/usr/lib64/gio/modules/libgvfsdbus.so',
        '/usr/lib64/gio/modules/libgioremote-volume-monitor.so',
        '/usr/lib64/gvfs/libgvfscommon.so',
    ),
    'gvfs-fuse': ('/usr/libexec/gvfsd-fuse',),
    'gvfs-mtp': (
        '/usr/libexec/gvfsd-mtp',
        '/usr/libexec/gvfs-mtp-volume-monitor',
        '/usr/share/dbus-1/services/org.gtk.vfs.MTPVolumeMonitor.service',
        '/usr/lib/systemd/user/gvfs-mtp-volume-monitor.service',
        '/usr/share/gvfs/mounts/mtp.mount',
        '/usr/share/gvfs/remote-volume-monitors/mtp.monitor',
    ),
    'gvfs-gphoto2': (
        '/usr/libexec/gvfsd-gphoto2',
        '/usr/libexec/gvfs-gphoto2-volume-monitor',
        '/usr/share/dbus-1/services/org.gtk.vfs.GPhoto2VolumeMonitor.service',
        '/usr/lib/systemd/user/gvfs-gphoto2-volume-monitor.service',
        '/usr/share/gvfs/mounts/gphoto2.mount',
        '/usr/share/gvfs/remote-volume-monitors/gphoto2.monitor',
    ),
    'glib2': (
        '/usr/lib64/libgio-2.0.so.0',
        '/usr/lib64/libgobject-2.0.so.0',
        '/usr/lib64/libglib-2.0.so.0',
    ),
    'libgudev': ('/usr/lib64/libgudev-1.0.so.0',),
    'libusb1': ('/usr/lib64/libusb-1.0.so.0',),
    'libmtp': (
        '/usr/lib64/libmtp.so.9',
        '/usr/lib/udev/mtp-probe',
        '/usr/lib/udev/rules.d/69-libmtp.rules',
        '/usr/lib/udev/hwdb.d/69-libmtp.hwdb',
    ),
    'libgphoto2': (
        '/usr/lib64/libgphoto2.so.6',
        '/usr/lib64/libgphoto2_port.so.12',
        '/usr/lib/udev/rules.d/40-libgphoto2.rules',
        '/usr/lib/udev/hwdb.d/20-gphoto2.hwdb',
    ),
    'fuse3': ('/usr/bin/fusermount3',),
    'fuse3-libs': ('/usr/lib64/libfuse3.so.4',),
    'systemd-udev': (
        '/usr/lib/udev/rules.d/70-uaccess.rules',
        '/usr/lib/udev/rules.d/73-seat-late.rules',
    ),
}

# The browser's own libraries: libatk-bridge is at-spi2-atk's, libcups cups-libs'.
WINDOW_INPUT_PACKAGES = ('gtk3', 'python3-pyqt6', 'qt6-qtwayland', 'curl', 'unzip', 'nss', 'at-spi2-atk',
                         'cups-libs', 'alsa-lib', 'libXcomposite', 'libXdamage', 'libXrandr')
# Fedora's gvfs package itself ships the WebDAV backend.
NETWORK_SHARES_PACKAGES = ('samba', 'samba-common-tools', 'openssl', 'ca-certificates', 'gvfs-smb')
NETWORK_SHARES_MASKED_SERVICES = ('smb.service', 'nmb.service', 'samba.service')
GUEST_PACKAGES = tuple(dict.fromkeys((
    # Native own-profile and password services for the Account settings case.
    'accountsservice', 'shadow-utils',
    'NetworkManager',
    *FILE_EXPLORER_PACKAGES, *TRANSFER_DEVICE_GUEST_PACKAGES, *WINDOW_INPUT_PACKAGES, *NETWORK_SHARES_PACKAGES,
    'xdg-desktop-portal', 'cups', 'cups-client', 'cups-printerapp', 'cups-filters', 'cups-pk-helper', 'avahi',
    # ipptool and ippfind, which the printing observation runs; Ubuntu's
    # cups-ipp-utils, a package of their own on Fedora.
    'cups-ipptool',
    'python3-gobject', 'python3-cairo', 'poppler-utils', 'python3-evdev', 'vulkan-tools', 'mesa-vulkan-drivers',
    # GTK 3's Gdk typelib needs the xlib and cairo typelibs, which Fedora ships
    # in gobject-introspection; PyGObject reads typelibs through glib2's
    # libgirepository and no longer pulls it in.
    'gobject-introspection',
    'gdb', 'git', 'bubblewrap', 'gcc', 'glibc-devel',
    # setfacl, with which the host package gives the guest account its
    # user-namespace entry; the cloud image ships only libacl.
    'acl',
    # Existing nested interactive guests need the full x86 system emulator.
    'make', 'patch', 'qemu-system-x86', 'qemu-img', 'genisoimage', 'weston', 'seatd',
    'dejavu-fonts-all', 'xkbcomp', 'xkeyboard-config', 'xlogo', 'xdpyinfo', 'xev', 'xwininfo', 'xmessage',
    # The managed X server prefers static libraries, but Fedora's libXau and
    # libXdmcp development packages ship none, so it loads both at run time;
    # unlike Ubuntu's and Arch's, Fedora's libxcb does not pull in libXdmcp.
    'libXau', 'libXdmcp',
    'wmctrl', 'xclip', 'ffmpeg-free', 'pulseaudio-libs', 'pulseaudio-utils', 'pipewire', 'pipewire-pulseaudio',
    # pw-dump, which the ScreenCast portal reads its graph with; Fedora's
    # pipewire package leaves it to pipewire-utils.
    'pipewire-utils',
    'wireplumber', 'libei', 'libeis', 'gstreamer1', 'pipewire-gstreamer', 'gstreamer1-plugins-base',
    'python3-dbus', 'gtk4', 'python3-gstreamer1', 'zxing-cpp',
    # FFmpeg's libavdevice links JACK, which two packages provide; Fedora
    # Workstation installs PipeWire's.
    'pipewire-jack-audio-connection-kit-libs',
    # Fedora ships vkms in kernel-modules-core, which the image already has,
    # the Intel HDA driver behind the guest's /dev/snd in kernel-modules, and
    # the USB/IP vhci-hcd the session-device fixture attaches in -extra.
    'kernel-modules-core', 'kernel-modules', 'kernel-modules-extra', 'dracut', 'btrfs-progs', 'cloud-utils-growpart', 'systemd-networkd', 'sudo',
)))
IDLE_SERVICES = ('systemd-tmpfiles-clean.timer', 'systemd-tmpfiles-clean.service',
                 'dnf-makecache.timer', 'dnf-makecache.service', 'dnf5-makecache.timer', 'dnf5-makecache.service',
                 'unbound-anchor.timer', 'unbound-anchor.service', 'fstrim.timer', 'logrotate.timer',
                 'plocate-updatedb.timer', 'raid-check.timer')


def bootstrap_manifest() -> tuple[tuple[str, str, str], ...]:
    return tuple((name, evr, arch) for name, evr, arch in json.loads(BOOTSTRAP_FILE.read_text()))


requirements_root = guest_requirements_root


def profile():
    return guest_profile(RELEASE)


def provider_names(requirements, needs=NATIVE_LIBRARY_NEEDS) -> tuple[str, ...]:
    """Resolves declared native-library needs through the profile's single table; not-applicable
    needs have no provider, and any gap refuses.
    """
    needs = tuple(needs)
    if not needs or len(needs) != len(set(needs)):
        raise resolver.ResolutionError('library provider needs must be nonempty and unique')
    if requirements.backend != 'dnf':
        raise resolver.ResolutionError('this guest resolver needs dnf host requirements')
    names = []
    for need in needs:
        try:
            names.extend(requirements.names_for_needs((need,)))
        except (ValueError, RuntimeError) as error:
            raise resolver.ResolutionError(f'declared library need {need} has no Fedora provider: {error}') from error
    if not names or any(rpm.NAME_PATTERN.fullmatch(name) is None for name in names):
        raise resolver.ResolutionError('the declared guest library providers are invalid')
    return tuple(sorted(set(names)))


def capture_host(installed: resolver.InstalledDatabase | None = None) -> tuple[resolver.HostPackage, ...]:
    installed = installed if installed is not None else resolver.read_installed()
    return resolver.capture_manifest(provider_names(profile()), installed)


def require_current_host(plan: resolver.Resolution) -> None:
    check_current_host_plan(plan, capture_host, (rpm.PackageError, OSError), 'Fedora', 'rpm -qa')


class PlanningInputsUnavailable(store.StoreError):
    """VM keys are unknown until execution prepares authenticated inputs."""


def release_index(*, cached_only=False) -> repodata.ReleaseIndex:
    return _pinned_index(RELEASE_INDEX, (ORIGINS.release, ORIGINS.release_archive), '', 'release',
                         cached_only=cached_only)


def updates_index(*, cached_only=False) -> repodata.ReleaseIndex:
    """Returns the updates index recorded during planning-input prep: updates moves without dated
    snapshots, so it only picks versions for packages the host lacks, while the plan pins exact
    builds (fetchable from Koji's signed copies). Every key and run in one gate reads this same pin.
    """
    pin = recorded_updates_pin()
    if pin is None:
        if cached_only:
            raise PlanningInputsUnavailable(
                'VM job keys are unknown until make check records the Fedora 44 updates index named by '
                f'{ORIGINS.updates}/repodata/repomd.xml')
        pin = refresh_updates_pin()
    return _pinned_index(pin, (ORIGINS.updates, ORIGINS.updates_archive), UPDATES_PREFIX, 'updates',
                         cached_only=cached_only)


def recorded_updates_pin() -> repodata.MetadataPin | None:
    from .configuration import CACHE
    record = CACHE / INPUTS / UPDATES_PIN
    try:
        value = json.loads(record.read_text())
        return repodata.MetadataPin(**value)
    except FileNotFoundError:
        return None
    except (OSError, ValueError, TypeError, rpm.PackageError) as error:
        raise store.StoreError(f'the recorded Fedora updates index pin {record} is unreadable') from error


def refresh_updates_pin() -> repodata.MetadataPin:
    from .configuration import CACHE
    url = f'{ORIGINS.updates}/repodata/repomd.xml'
    try:
        data, url = _tree_file((ORIGINS.updates, ORIGINS.updates_archive), 'repodata/repomd.xml',
                               repodata.MAX_REPOMD_BYTES + 1)
        pin = repodata.primary_database_pin(data)
    except rpm.PackageError as error:
        raise store.StoreError(f'Fedora updates metadata {url} is invalid: {error}') from error
    except (OSError, ValueError) as error:
        if isinstance(error, OSError) and error.errno in (errno.ENOSPC, errno.EDQUOT):
            raise
        raise store.StoreError('Fedora updates metadata is unavailable: ' + url) from error
    directory = CACHE / INPUTS
    directory.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(directory / UPDATES_PIN, json.dumps(asdict(pin), sort_keys=True) + '\n')
    return pin


def prune_updates_indexes(pin: repodata.MetadataPin) -> None:
    """Keep only the recorded updates index; an open reader keeps its own copy."""
    from .configuration import CACHE
    keep = {UPDATES_PREFIX + pin.open_sha256 + '.sqlite', UPDATES_PREFIX + pin.sha256 + '.sqlite.zst'}
    for path in (CACHE / INPUTS).glob(UPDATES_PREFIX + '*'):
        if path.name not in keep and path.is_file():
            path.unlink()


def _tree_file(trees: tuple[str, ...], relative: str, limit: int) -> tuple[bytes, str]:
    """Reads at most limit bytes of relative from the first tree in trees that has it. HTTP 404/410
    (e.g. an emptied EOL tree) falls through to the next tree; any other failure, or the last tree's
    failure, raises.
    """
    for tree in trees:
        url = f'{tree}/{relative}'
        try:
            with urllib.request.urlopen(url, timeout=transport.SOCKET_TIMEOUT_SECONDS) as response:
                return response.read(limit), url
        except urllib.error.HTTPError as error:
            if error.code not in (404, 410) or tree == trees[-1]:
                raise
    raise ValueError('no tree to read from')


def _pinned_index(pin: repodata.MetadataPin, trees: tuple[str, ...], prefix: str, label: str, *,
                  cached_only: bool) -> repodata.ReleaseIndex:
    """One pinned primary index, expanded once into the cache and checked on every use."""
    from .configuration import CACHE
    expanded = CACHE / INPUTS / (prefix + pin.open_sha256 + '.sqlite')
    if repodata.verified_file(expanded, pin.open_sha256, pin.open_size):
        return repodata.ReleaseIndex(expanded, pin)
    url = trees[0] + '/' + pin.location
    if cached_only:
        raise PlanningInputsUnavailable(
            f'VM job keys are unknown until make check prepares the authenticated pinned Fedora 44 {label} index '
            f'{url} (SHA-256 {pin.sha256}). Missing or corrupt input: {expanded}')
    compressed = CACHE / INPUTS / (prefix + pin.sha256 + '.sqlite.zst')
    try:
        if not repodata.verified_file(compressed, pin.sha256, pin.size):
            data, url = _tree_file(trees, pin.location, pin.size + 1)
            if len(data) != pin.size or store.digest(data) != pin.sha256:
                raise store.StoreError('download disagrees with its pin: ' + url)
            compressed.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(compressed, data)
        with tempfile.TemporaryDirectory(dir=compressed.parent, prefix='.expand-') as directory:
            partial = Path(directory) / 'index.sqlite'
            # Planning runs outside any operation and zstd has no other end: a stall budget, named when spent.
            budget = dilated(600)
            try:
                subprocess.run(['/usr/bin/zstd', '--quiet', '--decompress', '--force', '-o', str(partial),
                                '--', str(compressed)], check=True, timeout=budget, env={'PATH': '/usr/bin:/bin'},
                               stdin=subprocess.DEVNULL)
            except FileNotFoundError as error:
                raise store.StoreError('Fedora guest planning needs virtual-machine-package-compression '
                                       '(/usr/bin/zstd). Install the mapped development packages with '
                                       'sudo make run-fast; '
                                       'on Fedora, install zstd with sudo dnf install zstd.') from error
            except subprocess.TimeoutExpired as stalled:
                raise store.StoreError(f'the pinned Fedora {label} index could not be expanded: '
                                       + timeout_report('zstd', 600, budget)) from stalled
            if not repodata.verified_file(partial, pin.open_sha256, pin.open_size):
                raise store.StoreError(f'the expanded {label} index disagrees with its pin: ' + url)
            partial.chmod(0o444)
            partial.replace(expanded)
        return repodata.ReleaseIndex(expanded, pin)
    except store.StoreError:
        raise
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        if isinstance(error, OSError) and error.errno in (errno.ENOSPC, errno.EDQUOT):
            raise
        raise store.StoreError('pinned Fedora input is unavailable: ' + url) from error


@dataclass(frozen=True)
class ProvisioningStore:
    config: store.StoreConfig
    resolution: resolver.Resolution
    manifest: Path
    # Filled by prepare_store once the authenticated packages exist.
    generated: list

    @property
    def log(self):
        return self.config.log

    def serving(self) -> store.StoreConfig:
        return replace(self.config, generated=tuple(self.generated))


def verifier(directory: Path) -> store.SignatureVerifier:
    return store.SignatureVerifier(directory / 'keyring', KEY, store.read_key(KEY_FILE, KEY))


def authenticate_packages(instance: store.Store, resources, prefix: str):
    packages = [(resource, instance.package(resource)[1]) for resource in resources]
    return instance.prepare_repository(prefix, packages)


class RpmBackend:
    summarize_log = staticmethod(transport.summarize_log)

    @staticmethod
    def prepare_store(config: ProvisioningStore) -> bool:
        require_current_host(config.resolution)
        if not store.prepare_store(config.config):
            raise store.StoreError('the Fedora package store cannot be prepared')
        # Guestfwd authenticates a whole package before sending any bytes, and
        # the curated metadata needs every package's digest. Prepare them here,
        # under the builder's provisioning lock.
        print(f'Preparing {len(config.config.resources)} authenticated packages before booting the acceptance guest.',
              flush=True)
        with tempfile.TemporaryDirectory(prefix='seeddesk-fedora-prepare-') as directory:
            instance = store.Store(config.config, verifier(Path(directory)))
            try:
                config.generated[:] = authenticate_packages(instance, config.config.resources,
                                                            repository_prefix(config.resolution))
            finally:
                instance.log.close()
        return True


class RpmQueries:
    def installed(self, package: str) -> str:
        return 'rpm -q --quiet ' + shlex.quote(package)

    listed = installed

    def describe(self, package: str) -> str:
        return 'rpm -q ' + shlex.quote(package)

    def files(self, package: str) -> str:
        return 'rpm -ql ' + shlex.quote(package)

    def owner(self, path: str) -> str:
        return ("owner=$(rpm -qf --queryformat '%{NAME}\\n' " + shlex.quote(path)
                + ') && printf "%s: %s\\n" "$owner" ' + shlex.quote(path))

    def ownership_line(self, package: str, path: str) -> str:
        # Consumers require both the queried path and the package identity.
        return f'{package}: {path}'


def repository_prefix(plan: resolver.Resolution) -> str:
    return f'/fedora/{plan.vm_image}/seeddesk'


def resources(plan: resolver.Resolution, packages=None) -> tuple[store.Resource, ...]:
    prefix = repository_prefix(plan)
    return tuple(store.Resource(f'{prefix}/Packages/{value.metadata.filename}', ORIGINS.urls(value, KEY),
                                value.metadata.nevra, value.sha256, value.size, value.header_sha256)
                 for value in (plan.packages if packages is None else packages))


def repository_config(name: str, base: str) -> str:
    return f'''[{name}]
name=SeedDesk exact Fedora 44 guest packages
baseurl={base}
enabled=1
gpgcheck=1
repo_gpgcheck=0
gpgkey=file://{GUEST_KEY_PATH}
metadata_expire=0
skip_if_unavailable=0
'''


def dnf_config() -> str:
    return f'''[main]
reposdir={REPOSITORY_DIRECTORY}
gpgcheck=True
install_weak_deps=False
skip_if_unavailable=False
keepcache=False
best=True
'''


# The process keeps a frozen plan for its key; every use rechecks host libraries.
_PLANS: dict[str, resolver.Resolution] = {}
_ACTIVE: resolver.Resolution | None = None


@dataclass(frozen=True)
class FedoraGuestRecipe(RollingGuestRecipe):
    name: str = RELEASE
    base_image_name: str = 'fedora-cloud-base-generic-44-1.7-x86_64.qcow2'
    image_url: str = IMAGE_URL
    image_archive_urls: tuple[str, ...] = (IMAGE_ARCHIVE_URL,)
    image_sha256: str = IMAGE_SHA256
    # Fedora's seatd.service runs `seatd -g seat`, its sysusers group.
    device_groups: tuple[str, ...] = ('kvm', 'audio', 'render', 'seat')
    kernel_module_packages: tuple[str, ...] = ('kernel-modules-core', 'kernel-modules', 'kernel-modules-extra')
    guest_packages: tuple[str, ...] = GUEST_PACKAGES
    file_explorer_packages: tuple[str, ...] = FILE_EXPLORER_PACKAGES
    transfer_device_packages: tuple[str, ...] = TRANSFER_DEVICE_GUEST_PACKAGES
    window_input_packages: tuple[str, ...] = WINDOW_INPUT_PACKAGES
    idle_services: tuple[str, ...] = IDLE_SERVICES
    host_policy_filename: str = 'seeddesk-host-install.rpm'
    capabilities: ClassVar[dict[str, dict[str, object]]] = {
        "pdf-hardware-copy-preservation": {"available": True},
        "pdf-device-rgb-preservation": {"available": True},
        # Remove when Fedora's LightDM passes /dev/ttyN again: rerun
        # `pamtester -I tty=/dev/tty/7 lightdm-autologin seedtest open_session`
        # in the guest, and log in automatically to a Wayland session.
        "lightdm-wayland-session-tty": {
            "available": False,
            "reason": ("LightDM 1.33.1-2.fc44 hands a Wayland session the PAM terminal /dev/tty/<vt> "
                       "(upstream canonical/lightdm 290a74c528); pam_selinux cannot read that path's context "
                       "(ENOTDIR) and, with SELinux enforcing, refuses the session: pamtester opens "
                       "lightdm-autologin with tty=/dev/tty7 and fails with tty=/dev/tty/7 on stock Fedora 44"),
        },
    }
    package_store: ClassVar = RpmBackend
    package_queries: ClassVar = RpmQueries()
    display_manager_packages: ClassVar = (
        'lightdm', 'lightdm-gtk', 'at-spi2-core', 'xorg-x11-server-Xorg', 'xorg-x11-xauth', 'xorg-x11-drv-libinput',
    )
    # Fedora merged /usr/sbin into /usr/bin; the symlinked names come second.
    executable_candidates: ClassVar = {
        'sshd': ('/usr/bin/sshd', '/usr/sbin/sshd'),
        'sftp-server': ('/usr/libexec/openssh/sftp-server',),
        'lpinfo': ('/usr/bin/lpinfo', '/usr/sbin/lpinfo'),
        'ippeveprinter': ('/usr/bin/ippeveprinter', '/usr/sbin/ippeveprinter'),
        'runuser': ('/usr/bin/runuser', '/usr/sbin/runuser'),
        'vulkaninfo': ('/usr/bin/vulkaninfo',),
        'polkit-agent-helper': ('/usr/lib/polkit-1/polkit-agent-helper-1',),
    }
    # Fedora's sshd uses this packaged privilege-separation directory.
    ssh_runtime_directory: str = '/usr/share/empty.sshd'
    # Fedora's cups spec sets `ErrorLog syslog`: the scheduler logs to the journal.
    printing: ClassVar = PrintingFacts(('avahi-daemon', 'cups'), (), ('cups.socket', 'cups.service'), '/etc/polkit-1/rules.d',
                                       scheduler_log='journal:cups.service')
    # Fedora builds udisks2 without FHS media, so it mounts below /run/media.
    removable_mount_root: ClassVar = '/run/media/seedtest'
    file_explorer_artifacts: ClassVar = {
        'fuse-sshfs': ('/usr/bin/sshfs',), 'fuse3': ('/usr/bin/fusermount3',),
        'openssh': ('/usr/bin/ssh-keygen',),
        'openssh-clients': ('/usr/bin/ssh', '/usr/bin/ssh-agent', '/usr/bin/ssh-add'),
        'openssh-server': ('/usr/bin/sshd', '/usr/libexec/openssh/sftp-server'),
        'udisks2': ('/usr/libexec/udisks2/udisksd', '/usr/lib/systemd/system/udisks2.service', '/usr/share/dbus-1/system-services/org.freedesktop.UDisks2.service', '/usr/share/dbus-1/system.d/org.freedesktop.UDisks2.conf', '/usr/share/polkit-1/actions/org.freedesktop.UDisks2.policy'),
        'polkit': ('/usr/lib/polkit-1/polkitd', '/usr/lib/polkit-1/polkit-agent-helper-1', '/usr/bin/pkcheck', '/usr/lib/systemd/system/polkit.service', '/usr/share/dbus-1/system-services/org.freedesktop.PolicyKit1.service', '/usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf', '/usr/lib/pam.d/polkit-1'),
        'dbus-daemon': ('/usr/bin/dbus-daemon',), 'util-linux': ('/usr/bin/lsblk',),
        'coreutils': ('/usr/bin/df',), 'xdg-utils': ('/usr/bin/xdg-open',),
        'dosfstools': ('/usr/bin/mkfs.vfat',),
        '7zip': ('/usr/bin/7z', '/usr/libexec/7zip/7z.so'),
    }
    transfer_device_artifacts: ClassVar = TRANSFER_DEVICE_PACKAGE_ARTIFACTS
    file_chooser_artifacts: ClassVar = {
        'xdg-desktop-portal': ('/usr/libexec/xdg-document-portal', '/usr/libexec/xdg-permission-store',
                               '/usr/share/dbus-1/services/org.freedesktop.portal.Documents.service',
                               '/usr/share/dbus-1/services/org.freedesktop.impl.portal.PermissionStore.service')}
    network_shares: ClassVar = NetworkSharesGuestFacts(
        executable_candidates={"smbd": ("/usr/bin/smbd",), "smbpasswd": ("/usr/bin/smbpasswd",), "openssl": ("/usr/bin/openssl",)},
        trust_directory="/etc/pki/ca-trust/source/anchors", trust_refresh=("/usr/bin/update-ca-trust",),
        masked_services=NETWORK_SHARES_MASKED_SERVICES,
        package_artifacts={
            "samba": ("/usr/bin/smbd",),
            "samba-common-tools": ("/usr/bin/smbpasswd",),
            "openssl": ("/usr/bin/openssl",),
            "ca-certificates": ("/usr/bin/update-ca-trust",),
            "gvfs-smb": ("/usr/libexec/gvfsd-smb", "/usr/share/gvfs/mounts/smb.mount"),
            "gvfs": ("/usr/libexec/gvfsd-dav", "/usr/share/gvfs/mounts/dav.mount"),
        },
    )

    def plan(self, public_key: str, *, cached_only=False) -> resolver.Resolution:
        from .configuration import GUEST_DISK_SIZE
        global _ACTIVE
        installed = resolver.read_installed()
        manifest = capture_host(installed)
        if public_key in _PLANS:
            _PLANS[public_key].require_same_host(manifest)
            _ACTIVE = _PLANS[public_key]
            return _ACTIVE
        index = release_index(cached_only=cached_only)
        try:
            updates = updates_index(cached_only=cached_only)
        except BaseException:
            index.close()
            raise
        requirements = profile()
        recipe_identity = {
            'revision': 2, 'base_image_url': self.image_url, 'base_image_sha256': self.image_sha256,
            'image_checksum_sha256': IMAGE_CHECKSUM_SHA256, 'release_repomd_sha256': RELEASE_REPOMD_SHA256,
            'guest_disk_size': GUEST_DISK_SIZE, 'library_needs': list(NATIVE_LIBRARY_NEEDS),
            'public_key': public_key.strip(),
            'cloud_config_sha256': store.digest(self.cloud_config(public_key, 'CACHE_KEY').encode()),
            'pam_sha256': store.digest((requirements_root() / requirements.unlock_pam_policy).read_bytes()),
            'boot_discovery_sha256': store.digest(Path(boot.__file__).read_bytes()),
        }
        try:
            result = resolver.resolve(installed=installed, host=manifest, release=index,
                                      release_index_sha256=RELEASE_INDEX.open_sha256,
                                      bootstrap=bootstrap_manifest(), guest_packages=self.guest_packages,
                                      key=KEY, recipe_identity=recipe_identity, updates=updates)
        finally:
            index.close()
            updates.close()
        _PLANS[public_key] = _ACTIVE = result
        return result

    def prepare_planning_inputs(self) -> None:
        """Called by gate execution under the same typed lock as provisioning."""
        print('Preparing the authenticated Fedora 44 release index: '
              f'{ORIGINS.release}/{RELEASE_INDEX.location} (SHA-256 {RELEASE_INDEX.sha256})', flush=True)
        release_index().close()
        pin = refresh_updates_pin()
        print(f'Preparing the current Fedora 44 updates index: {ORIGINS.updates}/{pin.location} '
              f'(SHA-256 {pin.sha256})', flush=True)
        updates_index().close()
        prune_updates_indexes(pin)

    def cache_identity(self, public_key: str) -> tuple[str, dict[str, object]]:
        # Defined on this class so scripts/parents_mode_check.py traces image text in this module.
        return self._identity(public_key, cached_only=False)

    def _identity(self, public_key: str, *, cached_only) -> tuple[str, dict[str, object]]:
        return resolve_guest_identity(
            lambda: self.plan(public_key, cached_only=cached_only),
            unavailable_cls=PlanningInputsUnavailable, error_types=(rpm.PackageError, store.StoreError, OSError),
            failure_template="Fedora acceptance guest cannot be planned: {error}. Repair: update the host completely from Fedora's repositories. Verify: rpm -qa",
        )

    def download_origins(self) -> dict[str, str]:
        """Every origin the plan and store fetch from, without planning."""
        return {'guest_packages_release': f'{ORIGINS.release}/{RELEASE_INDEX.location}',
                'guest_packages_updates': f'{ORIGINS.updates}/repodata/repomd.xml',
                'guest_packages_koji': ORIGINS.koji + '/',
                'guest_packages_codecs': f'{ORIGINS.codecs}/repodata/repomd.xml'}

    def package_command(self) -> str:
        # One complete transaction of every exact package; dnf solves and
        # verifies it against only the curated repository.
        return ('systemctl mask --quiet ' + ' '.join(NETWORK_SHARES_MASKED_SERVICES) + '\n'
                + f'dnf --assumeyes --setopt=reposdir={PROVISIONING_REPOSITORIES} install '
                + ' '.join(self.guest_packages))

    def store_config(self, log: Path) -> ProvisioningStore:
        from .configuration import CACHE
        if _ACTIVE is None:
            raise store.StoreError('the Fedora guest must be planned before provisioning')
        require_current_host(_ACTIVE)
        config = store.StoreConfig(CACHE / 'fedora-package-store', resources(_ACTIVE), KEY, KEY_FILE, log,
                                   external=((WINDOW_CHROME_SHA256, WINDOW_CHROME_URL),))
        return ProvisioningStore(config, _ACTIVE, log.with_suffix('.config.json'), [])

    @contextmanager
    def additional_package_store(self, log: Path, additional: tuple[str, ...], case: str):
        """Serve a case's extra packages without changing the sealed guest's."""
        from .configuration import CACHE
        if _ACTIVE is None:
            raise store.StoreError('the guest must have a frozen package plan')
        require_current_host(_ACTIVE)
        index = release_index()
        try:
            updates = updates_index()
        except BaseException:
            index.close()
            raise
        try:
            plan = resolver.resolve(installed=resolver.read_installed(), host=_ACTIVE.host, release=index,
                                    release_index_sha256=RELEASE_INDEX.open_sha256, bootstrap=bootstrap_manifest(),
                                    guest_packages=(*self.guest_packages, *additional), key=KEY,
                                    recipe_identity={'case': case, 'guest': _ACTIVE.vm_image}, updates=updates)
        finally:
            index.close()
            updates.close()
        sealed = dict(_ACTIVE.final)
        if any(dict(plan.final).get(name) != nevra for name, nevra in sealed.items()):
            raise store.StoreError('case packages would change the sealed guest package versions')
        # dnf reads the sealed packages from the guest's rpmdb; serve the rest.
        new = tuple(value for value in plan.packages if value.metadata.name not in sealed)
        config = store.StoreConfig(CACHE / 'fedora-package-store', resources(plan, new), KEY, KEY_FILE, log)
        with tempfile.TemporaryDirectory(prefix='seeddesk-fedora-case-') as directory:
            instance = store.Store(config, verifier(Path(directory)))
            try:
                generated = authenticate_packages(instance, config.resources, repository_prefix(plan))
                serving = store.Store(replace(config, generated=generated), instance.verify, log=instance.log)
                yield (lambda: store.Connection(serving), plan)
            finally:
                instance.log.close()

    def account_install_store_command(self, port: int, plan) -> str:
        source = repository_config('seeddesk-account', f'http://10.0.2.2:{port}{repository_prefix(plan)}')
        return f'''sudo bash -eu <<'ACCOUNT_PACKAGES'
test ! -e {REPOSITORY_DIRECTORY}/seeddesk-account.repo
printf %s {shlex.quote(source)} > {REPOSITORY_DIRECTORY}/seeddesk-account.repo
ACCOUNT_PACKAGES'''

    def account_install_store_restore_command(self) -> str:
        return f'sudo rm -f {REPOSITORY_DIRECTORY}/seeddesk-account.repo'

    def account_install_resolution_command(self, names: str) -> str:
        return 'dnf --quiet repoquery --repo=seeddesk-account --location ' + names

    def package_cache_clean_command(self) -> str:
        # Downloaded packages stay in dnf's cache, on a guest disk the host
        # keeps in its memory, until the guest ends.
        return "sudo find /var/cache/libdnf5 -type f -name '*.rpm' -delete"

    def display_manager_install_command(self, port: int, plan) -> str:
        source = repository_config('seeddesk-display-manager', f'http://10.0.2.2:{port}{repository_prefix(plan)}')
        return f'''sudo bash -eu <<'DM_PACKAGES'
directory=$(mktemp -d)
trap 'rm -rf "$directory"' EXIT
printf %s {shlex.quote(source)} > "$directory/seeddesk-display-manager.repo"
dnf --assumeyes --setopt=reposdir="$directory" install {' '.join(self.display_manager_packages)}
DM_PACKAGES'''

    def netdev(self, port: int, config: ProvisioningStore) -> str:
        require_current_host(config.resolution)
        return guest_netdev_command(port, store.serve_command(config=config.serving(), manifest=config.manifest))

    def host_policy_install_command(self) -> str:
        return 'sudo dnf install --assumeyes ' + shlex.quote('/mnt/seeddesk-artifacts/' + self.host_policy_filename) + '; '

    def cloud_config(self, public_key: str, cache_key: str, host_key: GuestHostKey | None = None) -> str:
        if cache_key != 'CACHE_KEY' and (_ACTIVE is None or cache_key != _ACTIVE.vm_image):
            raise store.StoreError('cloud-config requires the exact frozen Fedora plan')
        return render_cloud_config(self, public_key, cache_key, None if cache_key == 'CACHE_KEY' else _ACTIVE,
                                   host_key=host_key)

    def boot_fact_command(self) -> str:
        return rolling_boot_fact_command(
            "rpm -qa --queryformat 'package %{NAME} %{NAME}-%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\\n' "
            "| grep -v '^package gpg-pubkey '",
            '/etc/dnf/dnf.conf',
            extra_before_repo=('echo "selinux $(getenforce)"',),
        )

    def verify_boot_facts(self, facts: list[str], cache_key: str, repair_image: Path) -> None:
        if _ACTIVE is None:
            raise store.StoreError('no frozen Fedora plan for boot validation')
        require_current_host(_ACTIVE)
        rows = [line.partition(' ')[2].split() for line in facts if line.partition(' ')[0] == 'package']
        actual = dict(rows) if all(len(row) == 2 for row in rows) and len({row[0] for row in rows}) == len(rows) else {}
        selinux = [line.partition(' ')[2] for line in facts if line.partition(' ')[0] == 'selinux']
        check_rolling_boot_facts(
            facts, cache_key, repair_image, expected_packages=_ACTIVE.expected(), actual_packages=actual,
            repo_config_digest=store.digest(dnf_config().encode()), repo_config_path='/etc/dnf/dnf.conf',
            distro_label='Fedora', extra_checks=((selinux == ['Enforcing'], 'SELinux is not enforcing in the guest'),),
        )

    def stack_command(self) -> str:
        return 'uname -a; df -h /; getenforce; cat /etc/dnf/dnf.conf; rpm -qa | sort'


FEDORA_44 = FedoraGuestRecipe()


def render_cloud_config(recipe: FedoraGuestRecipe, public_key: str, cache_key: str,
                        plan: resolver.Resolution | None = None,
                        *, host_key: GuestHostKey | None = None) -> str:
    """Render NoCloud data from a frozen plan, or its identity template."""
    from .configuration import CACHE_FAILURE_MARKER

    expected = plan.expected() if plan else {'RESOLVED_PACKAGES': 'NEVRA'}
    pins = plan.header_pins() if plan else {'HOST_PACKAGES': 'HEADER_SHA256'}
    install = [value.metadata.nevra for value in plan.packages] if plan else ['RESOLVED_TRANSACTION']
    # A plan that swaps an image package for its exclusive alternative lets
    # this one transaction erase it; the exact final set is verified below.
    swap = ' --allowerasing' if plan and plan.removed else ''
    sonames = sorted({provided.name.split('(')[0] for package in (plan.host if plan else ())
                      for provided in package.metadata.provides
                      if provided.name.endswith('(64bit)') and '.so' in provided.name.split('(')[0]})
    writes = common_rolling_prefix_writes(
        recipe.name, json.dumps({'packages': expected, 'headers': pins}, sort_keys=True) + '\n',
        Path(boot.__file__).read_text(),
        extra_before_network=[
            {'path': '/etc/dnf/dnf.conf', 'permissions': '0644', 'content': dnf_config()},
            {'path': f'{PROVISIONING_REPOSITORIES}/seeddesk.repo', 'permissions': '0644',
             'content': repository_config('seeddesk', f'http://{transport.GUEST_ADDRESS}/fedora/{cache_key}/seeddesk')},
            {'path': GUEST_KEY_PATH, 'permissions': '0644', 'content': KEY_FILE.read_text()},
            # systemd-networkd owns the guest's virtio NIC, so NetworkManager stays
            # masked for the network-configuration fixture, as on the other guests.
            {'path': '/etc/systemd/network/80-seeddesk-virtio.network', 'permissions': '0644',
             'content': '[Match]\nDriver=virtio_net\n[Network]\nDHCP=yes\n'},
        ],
    )
    writes.extend(desktop_session_writes(recipe.user))
    writes.append({'path': '/usr/local/libexec/seeddesk-verify-packages', 'permissions': '0755', 'content': '''import json, subprocess
from pathlib import Path
expected = json.loads(Path('/etc/seeddesk-vm-packages.json').read_text())
rows = [line.split('\\t') for line in subprocess.check_output(['rpm', '-qa', '--queryformat',
        '%{NAME}\\t%{NAME}-%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\\t%{SHA256HEADER}\\n'], text=True).splitlines()]
rows = [row for row in rows if row[0] != 'gpg-pubkey']
actual = {row[0]: row[1] for row in rows}
if len(actual) != len(rows) or actual != expected['packages']:
    raise SystemExit('installed packages differ from the resolved transaction')
headers = {row[0]: row[2] for row in rows}
if any(headers[name] != digest for name, digest in expected['headers'].items()):
    raise SystemExit('installed packages are not the host builds the plan pinned')
sonames = ''' + repr(sonames) + '''
listed = {line.strip().split()[0] for line in subprocess.check_output(['ldconfig', '-p'], text=True).splitlines()[1:] if line.strip()}
# Plugins and private libraries (PipeWire modules, systemd's core, samba's
# and GCC's private libraries, LLVM's plugin) live outside the loader cache and
# are found through their users' run paths: rpm names their installed provider,
# or the package installs the file.
missing = sorted(set(sonames) - listed)
if missing:
    answer = subprocess.run(['rpm', '-q', '--whatprovides', *(name + '()(64bit)' for name in missing)],
                            capture_output=True, text=True).stdout
    missing = [name for name in missing if 'no package provides ' + name + '()(64bit)' in answer]
if missing:
    # A provide naming its directory (lib64/LLVMgold.so) is its installed file.
    files = {Path(line).name for line in subprocess.check_output(['rpm', '-qa', '--queryformat', '[%{FILENAMES}\\n]'],
                                                                 text=True).splitlines()}
    missing = [name for name in missing if Path(name).name not in files]
if missing: raise SystemExit('guest is missing required host sonames: ' + repr(missing))
'''})
    writes.extend(cache_finalize_writes(
        recipe.user, cache_key, python_bin='python3',
        create_guest_dirs='install -d -m 0755 /mnt/seeddesk-artifacts /opt/seeddesk',
        extra_checks=('test "$(getenforce)" = Enforcing',),
    ))
    labelled = ' '.join(shlex.quote(value['path']) for value in writes)
    script = f'''set -eux
{atomic_failure_trap(CACHE_FAILURE_MARKER)}
# SELinux stays enforcing; give every written file its policy label.
restorecon -F {labelled}
# The immutable cloud image has a Btrfs root subvolume.
btrfs filesystem resize max /
install -d -m 0755 {REPOSITORY_DIRECTORY}
rpmkeys --import {GUEST_KEY_PATH}
# NetworkManager keeps the provisioning network until the reboot below, after
# which systemd-networkd configures the NIC and NetworkManager stays masked.
systemctl mask {' '.join(NETWORK_SHARES_MASKED_SERVICES)}
# dnf validates the one curated transaction, including every signature.
dnf --assumeyes --setopt=reposdir={PROVISIONING_REPOSITORIES} install{swap} {' '.join(install)}
python3 /usr/local/libexec/seeddesk-verify-packages
# Every connection comes from the forwarder's one address: no sshd penalty may shut the harness out.
{sshd_harness_policy_command()}
{chrome_install_lines(WINDOW_CHROME_URL, WINDOW_CHROME_SHA256, 'install -d -m 0755 /opt/seeddesk/browser')}
printf '%s\\n' '{recipe.user}:{recipe.password}' | chpasswd
usermod -aG {','.join(recipe.device_groups)} {recipe.user}
systemctl enable systemd-networkd.service
# The transaction may enable an alias of a masked unit, such as
# NetworkManager-dispatcher's dbus-org.freedesktop.nm-dispatcher.service;
# --force replaces that link with the mask.
{nocloud_reboot_tail(recipe.idle_services, recipe.network.masked_services, force_mask=True)}
'''
    return render_nocloud_json(recipe, public_key, writes, script, host_key=host_key)
