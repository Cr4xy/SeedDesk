"""Pinned Ubuntu Noble guest recipe and distro-specific facts. Generic harness helper imports stay
inside methods so configuration can expose historical constant names without an import cycle.
"""

from __future__ import annotations

from dataclasses import dataclass
from contextlib import contextmanager
from pathlib import Path
import hashlib
import json
import shlex
import textwrap
from typing import ClassVar
from . import account_locations as locations

from . import package_store
from .guest_facts import (
    GuestHostKey, cloud_init_host_keys,
    SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT, SSHD_LOGIN_FACT, NetworkFacts, PrintingFacts,
    require_sshd_refuses_passwords, sshd_login_fact_command,
)
from .guest_recipe_common import (
    BaseGuestRecipe, WINDOW_CHROME_SHA256, WINDOW_CHROME_URL, chrome_install_lines, guest_netdev_command,
)
from .network_shares_guest import NetworkSharesGuestFacts

IMAGE_URL = "https://cloud-images.ubuntu.com/releases/noble/release-20260518/ubuntu-24.04-server-cloudimg-amd64.img"
IMAGE_SHA256 = "53fdde898feed8b027d94baa9cfe8229867f330a1d9c49dc7d84465ee7f229f7"
APT_SNAPSHOT = "20260518T235959Z"

# The common transfer group already supplies gvfs-backends for SMB and DAV.
NETWORK_SHARES_PACKAGES = ("samba", "samba-common-bin", "openssl", "ca-certificates")
NETWORK_SHARES_MASKED_SERVICES = ("smbd.service", "nmbd.service", "samba-ad-dc.service")
FILE_EXPLORER_GUEST_PACKAGES = (
    "sshfs",
    "fuse3",
    "openssh-client",
    "openssh-server",
    "openssh-sftp-server",
    "udisks2",
    "polkitd",
    "dbus-daemon",
    "util-linux",
    "coreutils",
    "xdg-utils",
    "7zip",
    "dosfstools",
)
# Native transfer components and their shipped artifacts. These facts are for
# the separately approved transfer scenario, not the existing disk assertions.
TRANSFER_DEVICE_GUEST_PACKAGES = (
    "gvfs",
    "gvfs-daemons",
    "gvfs-libs",
    "gvfs-backends",
    "gvfs-fuse",
    "libglib2.0-0t64",
    "libgudev-1.0-0",
    "libusb-1.0-0",
    "libmtp9t64",
    "libmtp-common",
    "libmtp-runtime",
    "libgphoto2-6t64",
    "libgphoto2-port12t64",
    "libfuse3-3",
    "fuse3",
    "systemd",
)
TRANSFER_DEVICE_PACKAGE_ARTIFACTS: dict[str, tuple[str, ...]] = {
    "gvfs": (
        "/usr/lib/x86_64-linux-gnu/gio/modules/libgvfsdbus.so",
        "/usr/lib/x86_64-linux-gnu/gio/modules/libgioremote-volume-monitor.so",
    ),
    "gvfs-daemons": (
        "/usr/libexec/gvfsd",
        "/usr/share/dbus-1/services/org.gtk.vfs.Daemon.service",
        "/usr/lib/systemd/user/gvfs-daemon.service",
    ),
    "gvfs-libs": (
        "/usr/lib/x86_64-linux-gnu/gvfs/libgvfscommon.so",
        "/usr/lib/x86_64-linux-gnu/gvfs/libgvfsdaemon.so",
    ),
    "gvfs-backends": (
        "/usr/libexec/gvfsd-mtp",
        "/usr/libexec/gvfs-mtp-volume-monitor",
        "/usr/share/dbus-1/services/org.gtk.vfs.MTPVolumeMonitor.service",
        "/usr/lib/systemd/user/gvfs-mtp-volume-monitor.service",
        "/usr/share/gvfs/mounts/mtp.mount",
        "/usr/share/gvfs/remote-volume-monitors/mtp.monitor",
        "/usr/libexec/gvfsd-gphoto2",
        "/usr/libexec/gvfs-gphoto2-volume-monitor",
        "/usr/share/dbus-1/services/org.gtk.vfs.GPhoto2VolumeMonitor.service",
        "/usr/lib/systemd/user/gvfs-gphoto2-volume-monitor.service",
        "/usr/share/gvfs/mounts/gphoto2.mount",
        "/usr/share/gvfs/remote-volume-monitors/gphoto2.monitor",
    ),
    "gvfs-fuse": (
        "/usr/libexec/gvfsd-fuse",
    ),
    "libglib2.0-0t64": (
        "/usr/lib/x86_64-linux-gnu/libgio-2.0.so.0",
        "/usr/lib/x86_64-linux-gnu/libgobject-2.0.so.0",
        "/usr/lib/x86_64-linux-gnu/libglib-2.0.so.0",
    ),
    "libgudev-1.0-0": (
        "/usr/lib/x86_64-linux-gnu/libgudev-1.0.so.0",
    ),
    "libusb-1.0-0": (
        "/usr/lib/x86_64-linux-gnu/libusb-1.0.so.0",
    ),
    "libmtp9t64": (
        "/usr/lib/x86_64-linux-gnu/libmtp.so.9",
    ),
    "libmtp-common": (
        "/usr/lib/udev/rules.d/69-libmtp.rules",
        "/usr/lib/udev/hwdb.d/69-libmtp.hwdb",
    ),
    "libmtp-runtime": (
        "/usr/lib/udev/mtp-probe",
    ),
    "libgphoto2-6t64": (
        "/usr/lib/x86_64-linux-gnu/libgphoto2.so.6",
        "/usr/lib/udev/rules.d/60-libgphoto2-6t64.rules",
        "/usr/lib/udev/hwdb.d/20-libgphoto2-6t64.hwdb",
    ),
    "libgphoto2-port12t64": (
        "/usr/lib/x86_64-linux-gnu/libgphoto2_port.so.12",
    ),
    "libfuse3-3": (
        "/lib/x86_64-linux-gnu/libfuse3.so.3",
    ),
    "fuse3": (
        "/bin/fusermount3",
    ),
    "systemd": (
        "/usr/lib/udev/rules.d/70-uaccess.rules",
        "/usr/lib/udev/rules.d/73-seat-late.rules",
    ),
}

RESTART_GUEST_PACKAGES = ()
# Exact Noble package artifacts consumed by File Explorer, including UDisks2 and polkit service
# activation and policy files that form the system privilege boundary (not SeedDesk-installed copies
# or reimplemented work).
FILE_EXPLORER_PACKAGE_ARTIFACTS: dict[str, tuple[str, ...]] = {
    "sshfs": ("/usr/bin/sshfs",),
    "fuse3": ("/bin/fusermount3",),
    "openssh-client": (
        "/usr/bin/ssh",
        "/usr/bin/ssh-agent",
        "/usr/bin/ssh-add",
        "/usr/bin/ssh-keygen",
    ),
    "openssh-server": ("/usr/sbin/sshd",),
    "openssh-sftp-server": ("/usr/lib/openssh/sftp-server",),
    "udisks2": (
        "/usr/libexec/udisks2/udisksd",
        "/usr/lib/systemd/system/udisks2.service",
        "/usr/share/dbus-1/system-services/org.freedesktop.UDisks2.service",
        "/usr/share/dbus-1/system.d/org.freedesktop.UDisks2.conf",
        "/usr/share/polkit-1/actions/org.freedesktop.UDisks2.policy",
    ),
    "polkitd": (
        "/usr/lib/polkit-1/polkitd",
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/bin/pkcheck",
        "/usr/lib/systemd/system/polkit.service",
        "/usr/share/dbus-1/system-services/org.freedesktop.PolicyKit1.service",
        "/usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf",
        "/usr/lib/pam.d/polkit-1",
    ),
    "dbus-daemon": ("/usr/bin/dbus-daemon",),
    "util-linux": ("/usr/bin/lsblk",),
    "coreutils": ("/usr/bin/df",),
    "dosfstools": ("/usr/sbin/mkfs.vfat",),
    "xdg-utils": ("/usr/bin/xdg-open",),
    "7zip": (
        "/usr/bin/7z",
        "/usr/lib/7zip/7z",
        "/usr/lib/7zip/7z.so",
    ),
}
# The public FileChooser itself is SeedDesk code. These are the standard
# document-grant and permission-store processes it activates on an
# application's private bus so a sandbox can use the URI it receives.
FILE_CHOOSER_GUEST_PACKAGES = ("xdg-desktop-portal",)
FILE_CHOOSER_PACKAGE_ARTIFACTS: dict[str, tuple[str, ...]] = {
    "xdg-desktop-portal": (
        "/usr/libexec/xdg-document-portal",
        "/usr/libexec/xdg-permission-store",
        "/usr/share/dbus-1/services/org.freedesktop.portal.Documents.service",
        "/usr/share/dbus-1/services/org.freedesktop.impl.portal.PermissionStore.service",
    ),
}
WINDOW_INPUT_GUEST_PACKAGES = (
    "gir1.2-gtk-3.0", "python3-pyqt6", "qt6-wayland", "curl", "unzip",
    "libnss3", "libatk-bridge2.0-0t64", "libcups2t64", "libasound2t64",
    "libxcomposite1", "libxdamage1", "libxrandr2",
)
GUEST_PACKAGES = (
    # Only the owned network-configuration fixture starts the daemon. Its
    # systemd/D-Bus activation units are masked before this package is installed.
    "network-manager",
    *NETWORK_SHARES_PACKAGES,
    *WINDOW_INPUT_GUEST_PACKAGES,
    # Paint's native QR reader is probed before the desktop may start.
    "libzxing3",
    # Build the installed-spawner credential witness and hostile preload
    # against this guest's libc, without scenario-time package installs.
    "gcc", "libc6-dev",
    # Printing acceptance uses only an isolated guest queue and OpenPrinting's
    # driverless test printer; no real printer or host spooler is contacted.
    "cups", "cups-client", "cups-ipp-utils", "cups-pk-helper", "avahi-daemon",
    # The fixed printer administration helper is authorized by this executable;
    # Noble ships it separately from the polkitd authorization service.
    "pkexec",
    "python3-gi-cairo", "poppler-utils",
    "libpam0g",
    "libpam-modules",
    # Account settings exercises the installed own-profile service and PAM
    # password tool; AccountsService activates through its packaged bus unit.
    "accountsservice", "passwd",
    "libseat1",
    "libinput10",
    # The VM lab's supervisor-owned helper provisions a real kernel uinput
    # touchpad. Its clients send only closed bounded gestures, never evdev
    # packets or held contacts.
    "python3-evdev",
    "libudev1",
    "libgbm1",
    "libegl1",
    # Mesa's Vulkan ICD is CPU-only on virtio scanout, letting the GPU canary prove production
    # rejects software Vulkan; vulkaninfo keeps future accelerated or passthrough devices observable
    # for the hardware path.
    "libvulkan1",
    "mesa-vulkan-drivers",
    "vulkan-tools",
    "libxkbcommon0",
    "libicu74",
    "tzdata",
    "libwayland-server0",
    "libdrm2",
    "systemd-coredump",
    "gdb",
    "git",
    "bubblewrap",
    # The host package gives the guest account its user-namespace entry with
    # setfacl; a guest claim leaves that dependency to this image.
    "acl",
    "make",
    "patch",
    # Supports the interactive nested profile so a candidate Mutator can test VM controller changes
    # under a second disposable VM layer (KVM when nested virt is exposed, otherwise QEMU software
    # emulation).
    "qemu-system-x86",
    "qemu-utils",
    "genisoimage",
    # A real, desktop-brand-independent Wayland session stays alive on a VT
    # chosen only by this fixture. It proves the controller discovers a
    # graphical logind session instead of accepting a getty or assuming VT7.
    "weston",
    # Noble's Weston uses libseat's seatd backend for real DRM and input
    # ownership. The package runs its socket as group video, which seedtest
    # already belongs to.
    "seatd",
    # gio, which xdg-mime runs to tell a file's type and which the preflight
    # requires; Noble ships it apart from the GLib libraries.
    "libglib2.0-bin",
    *FILE_EXPLORER_GUEST_PACKAGES,
    *(package for package in TRANSFER_DEVICE_GUEST_PACKAGES
      if package not in FILE_EXPLORER_GUEST_PACKAGES),
    *RESTART_GUEST_PACKAGES,
    *FILE_CHOOSER_GUEST_PACKAGES,
    "fonts-dejavu-core",
    # Deliberately omits xwayland so tests prove SeedDesk's own built X server ran rather than the
    # distro's; installs only its runtime shared libraries, keymap compiler, and keyboard data.
    "libwayland-client0",
    "libgl1",
    "libexpat1",
    "libx11-6",
    # The generic X11 cursor probe uses the same public libraries ordinary
    # toolkits use to load a standard named cursor and create a custom one.
    "libxcursor1",
    "libxfixes3",
    "libxcb1",
    "libxau6",
    "libxdmcp6",
    "libbsd0",
    "libmd0",
    "libffi8",
    "x11-xkb-utils",
    "xkb-data",
    # X11 test clients: x11-apps (xlogo constant picture), x11-utils (xdpyinfo reachability without
    # drawing, xev input), and wmctrl (EWMH fullscreen focus survival).
    "x11-apps",
    "x11-utils",
    "wmctrl",
    # An X11 clipboard client, which is the only way to read a selection the
    # way an X11 application reads one — and to put one there the way an X11
    # application does.
    "xclip",
    # The encoder the desktop hands a screen recording's frames to, which
    # preflight requires before the desktop that declares it may start, and
    # whose own `ffprobe` is how this harness reads a finished recording back.
    "ffmpeg",
    # One private, cardless server supplies two synthetic tones to the
    # recording privacy checks: a default microphone and the monitor of a
    # default null sink. Nothing in the VM reaches a host sound device.
    "pulseaudio",
    "pulseaudio-utils",
    # Private per-session PipeWire/WirePlumber graph used only after ScreenCast approval; the portal
    # acceptance consumer uses the same pinned snapshot to exercise public transport rather than a
    # byte pipe.
    "pipewire",
    "pipewire-bin",
    "wireplumber",
    # Native EIS server and client for attended input and its approved VT check.
    "libeis1",
    "libei1",
    "gstreamer1.0-tools",
    "gstreamer1.0-pipewire",
    "gstreamer1.0-plugins-base",
    "python3-dbus",
    "python3-gi",
    # Read live GTK preferences through real Wayland and private X11 clients.
    "gir1.2-gtk-3.0",
    "gir1.2-gtk-4.0",
    "python3-gst-1.0",
    "gir1.2-gst-plugins-base-1.0",
)
GUEST_IDLE_SERVICES = (
    "apt-daily.timer", "apt-daily.service",
    "apt-daily-upgrade.timer", "apt-daily-upgrade.service",
    "unattended-upgrades.service",
    "snapd.socket", "snapd.service",
    "multipathd.socket", "multipathd.service",
    "ModemManager.service",
)

# Noble's APT can spin and OOM in its delayed-retry queue (Debian #1111554), so Acquire::Retries=0
# is set and fresh processes retry against the host package store (which handles origin retries);
# cached downloads resume across attempts.
APT_STORE_COMMAND = f"apt-get -o Acquire::Retries=0 -o Acquire::http::Timeout={package_store.GUEST_REQUEST_TIMEOUT_SECONDS} -o Acquire::Languages=none -o Acquire::IndexTargets::deb::DEP-11::DefaultEnabled=false -o Acquire::IndexTargets::deb::CNF::DefaultEnabled=false"
PROVISIONING_APT_RETRY = f"""apt_retry() {{
  apt_limit=$1
  shift
  apt_attempt=1
  while true; do
    if {APT_STORE_COMMAND} "$@"; then
      return 0
    else
      apt_status=$?
    fi
    if test "$apt_attempt" -ge "$apt_limit"; then
      return "$apt_status"
    fi
    apt_attempt=$((apt_attempt + 1))
    sleep 15
  done
}}"""

# Max apt-get process attempts per operation, shared at parity between index update and install so
# install does not abandon a recovered update early; exhaustion is always fatal (never proceed on
# partial metadata).
PROVISIONING_APT_ATTEMPTS = 12
PROVISIONING_STORE_EXTERNAL = {WINDOW_CHROME_SHA256: WINDOW_CHROME_URL}


class DpkgQueries:

    def installed(self, package: str) -> str:
        return ("dpkg-query -W -f='${db:Status-Status}\\n' " + shlex.quote(package)
                + " 2>/dev/null | grep -qx installed")

    def listed(self, package: str) -> str:
        return "dpkg-query -W " + shlex.quote(package) + " >/dev/null 2>&1"

    def describe(self, package: str) -> str:
        return "dpkg-query -W " + shlex.quote(package)

    def files(self, package: str) -> str:
        return "dpkg-query -L -- " + shlex.quote(package)

    def owner(self, path: str) -> str:
        return "dpkg-query -S -- " + shlex.quote(path)

    def ownership_line(self, package: str, path: str) -> str:
        return f"{package}: {path}"


@dataclass(frozen=True)
class UbuntuGuestRecipe(BaseGuestRecipe):
    """Ubuntu 24.04 and its Mint 22 host family use the existing Noble guest."""

    name: str = "ubuntu-24.04"
    base_image_name: str = "ubuntu-24.04-20260518-amd64.qcow2"
    image_url: str = IMAGE_URL
    # Ubuntu keeps every LTS release's cloud images where they are.
    image_archive_urls: tuple[str, ...] = ()
    image_sha256: str = IMAGE_SHA256
    package_snapshot: str = APT_SNAPSHOT
    initial_groups: tuple[str, ...] = ("adm", "sudo", "video", "input")
    pam_auth_include: str = "common-auth"
    pam_account_include: str = "common-account"
    user_namespace_sysctls: tuple[tuple[str, int], ...] = (
        ("kernel.apparmor_restrict_unprivileged_userns", 0),
        ("kernel.unprivileged_userns_clone", 1),
    )
    kernel_module_packages: tuple[str, ...] = ("linux-modules-extra-$(uname -r)",)
    # A future recipe may name a genuinely unavailable capability and why.
    # Nothing is skipped by this refactor; all existing Noble cases stay required.
    capabilities: ClassVar[dict[str, dict[str, object]]] = {
        "pdf-hardware-copy-preservation": {"available": True},
        "pdf-device-rgb-preservation": {"available": True},
    }
    host_policy_filename: str = "seeddesk-host-install.deb"
    boot_files: tuple[tuple[str, str], ...] = (
        ("vmlinuz", "/boot/vmlinuz-$(uname -r)"),
        ("initrd", "/boot/initrd.img-$(uname -r)"),
    )
    guest_packages: tuple[str, ...] = GUEST_PACKAGES
    file_explorer_packages: tuple[str, ...] = FILE_EXPLORER_GUEST_PACKAGES
    transfer_device_packages: tuple[str, ...] = TRANSFER_DEVICE_GUEST_PACKAGES
    restart_packages: tuple[str, ...] = RESTART_GUEST_PACKAGES
    file_chooser_packages: tuple[str, ...] = FILE_CHOOSER_GUEST_PACKAGES
    window_input_packages: tuple[str, ...] = WINDOW_INPUT_GUEST_PACKAGES
    file_explorer_artifacts: ClassVar = FILE_EXPLORER_PACKAGE_ARTIFACTS
    transfer_device_artifacts: ClassVar = TRANSFER_DEVICE_PACKAGE_ARTIFACTS
    file_chooser_artifacts: ClassVar = FILE_CHOOSER_PACKAGE_ARTIFACTS
    idle_services: tuple[str, ...] = GUEST_IDLE_SERVICES
    package_store: ClassVar = package_store
    package_queries: ClassVar = DpkgQueries()
    polkit_package: str = "polkitd"
    authentication_log_command: str = "sudo cat /var/log/auth.log 2>/dev/null || true"
    printing: ClassVar = PrintingFacts(
        services=("avahi-daemon", "cups"),
        stop_services=("cups-browsed.service",),
        restore_services=("cups.socket", "cups.service"),
        polkit_rules_directory="/etc/polkit-1/rules.d",
    )
    network: ClassVar = NetworkFacts(("/usr/sbin/NetworkManager",), "/etc/polkit-1/rules.d",
                                    netplan_generator_candidates=("/usr/libexec/netplan/generate",))
    executable_candidates: ClassVar = {
        "sshd": ("/usr/sbin/sshd", "/usr/bin/sshd"),
        "sftp-server": ("/usr/lib/openssh/sftp-server", "/usr/lib/ssh/sftp-server"),
        "lpinfo": ("/usr/sbin/lpinfo", "/usr/bin/lpinfo"),
        "ippeveprinter": ("/usr/sbin/ippeveprinter", "/usr/bin/ippeveprinter"),
        "runuser": ("/usr/sbin/runuser", "/usr/bin/runuser"),
        "vulkaninfo": ("/usr/bin/vulkaninfo",),
        "polkit-agent-helper": ("/usr/lib/polkit-1/polkit-agent-helper-1",),
    }

    network_shares: ClassVar = NetworkSharesGuestFacts(
        executable_candidates={"smbd": ("/usr/sbin/smbd",), "smbpasswd": ("/usr/bin/smbpasswd",), "openssl": ("/usr/bin/openssl",)},
        trust_directory="/usr/local/share/ca-certificates", trust_refresh=("/usr/sbin/update-ca-certificates",),
        masked_services=NETWORK_SHARES_MASKED_SERVICES,
        package_artifacts={
            "samba": ("/usr/sbin/smbd",),
            "samba-common-bin": ("/usr/bin/smbpasswd",),
            "openssl": ("/usr/bin/openssl",),
            "ca-certificates": ("/usr/sbin/update-ca-certificates",),
            "gvfs-backends": (
                "/usr/libexec/gvfsd-smb", "/usr/libexec/gvfsd-dav",
                "/usr/share/gvfs/mounts/smb.mount", "/usr/share/gvfs/mounts/dav.mount",
            ),
        },
    )

    def package_command(self) -> str:
        packages = " ".join(self.guest_packages)
        attempts = PROVISIONING_APT_ATTEMPTS
        return ("systemctl mask --quiet " + " ".join(NETWORK_SHARES_MASKED_SERVICES) + "\n"
                + PROVISIONING_APT_RETRY
                + f"\napt_retry {attempts} -o APT::Update::Error-Mode=any update\n"
                + f"apt_retry {attempts} install -y --no-install-recommends {packages}"
                + " " + " ".join(self.kernel_module_packages))

    def cloud_config(self, public_key: str, cache_key: str, host_key: GuestHostKey | None = None) -> str:
        from .configuration import (
            CACHE_FAILURE_MARKER, CACHE_MARKER, CACHE_READY_MARKER,
            HOST_COLLISION_LOG, HOST_COLLISION_SOCKET,
            HOST_COLLISION_WRAPPER, HOST_DESKTOP_LOG, HOST_DESKTOP_SERVICE,
            HOST_DESKTOP_TTY, HOST_DESKTOP_VT, HOST_DESKTOP_WRAPPER,
        )
        from .visual_constants import BWRAP_PROBE_COMMAND

        package_command = textwrap.indent(self.package_command(), "    ")
        chrome_install = textwrap.indent(
            chrome_install_lines(
                WINDOW_CHROME_URL, WINDOW_CHROME_SHA256,
                "install -d -m 0755 /opt/seeddesk/browser", quote_url=True,
            ), "    "
        )
        sshd_login = textwrap.indent(SSHD_LOGIN_DROP_IN_TEXT, "      ")
        host_keys = cloud_init_host_keys(host_key)
        host_private = textwrap.indent(host_keys["ssh_keys"]["ed25519_private"], "    ")
        host_public = host_keys["ssh_keys"]["ed25519_public"]
        return (f"""#cloud-config
growpart:
  mode: auto
  devices: ['/']
resize_rootfs: true
apt:
  preserve_sources_list: true
users:
  - name: {self.user}
    groups: [{', '.join(self.initial_groups)}]
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    ssh_authorized_keys:
      - {public_key.strip()}
ssh_deletekeys: true
ssh_genkeytypes: []
ssh_keys:
  ed25519_private: |
{host_private}  ed25519_public: {host_public}
write_files:
  - path: {SSHD_LOGIN_DROP_IN}
    permissions: '0644'
    content: |
{sshd_login}  - path: /etc/tmpfiles.d/seeddesk-vm-network.conf
    permissions: '0644'
    content: |
      d /run/NetworkManager 0755 root root -
  - path: {locations.resolve('PAM_SERVICE_PATH')}
    permissions: '0644'
    content: |
      # Disposable guest's deliberate ordinary unlock policy.
      auth include {self.pam_auth_include}
      account include {self.pam_account_include}
  - path: /etc/apt/sources.list.d/ubuntu.sources
    permissions: '0644'
    content: |
      Types: deb
      URIs: http://{package_store.GUEST_ADDRESS}/ubuntu/{self.package_snapshot}
      Suites: noble noble-updates noble-backports noble-security
      Components: main universe restricted multiverse
      Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
  - path: {HOST_DESKTOP_WRAPPER}
    permissions: '0755'
    content: |
      #!/bin/sh
      export XDG_SESSION_TYPE=wayland
      export XDG_SEAT=seat0
      export XDG_VTNR={HOST_DESKTOP_VT}
      exec /usr/bin/dbus-run-session -- /usr/bin/weston --backend=drm-backend.so --seat=seat0 --idle-time=0 --log={HOST_DESKTOP_LOG}
  - path: {HOST_COLLISION_WRAPPER}
    permissions: '0755'
    content: |
      #!/bin/sh
      export XDG_SESSION_TYPE=wayland
      export XDG_SEAT=seat0
      export XDG_VTNR=9
      exec /usr/bin/dbus-run-session -- /usr/bin/weston --backend=headless-backend.so --socket={HOST_COLLISION_SOCKET} --idle-time=0 --log={HOST_COLLISION_LOG}
  - path: /etc/systemd/system/getty@tty7.service.d/autologin.conf
    permissions: '0644'
    content: |
      # Negative fixture only: this console must be refused as a host desktop.
      [Service]
      ExecStart=
      ExecStart=-/sbin/agetty --autologin {self.user} --noclear %I $TERM
  - path: /etc/systemd/system/{HOST_DESKTOP_SERVICE}
    permissions: '0644'
    content: |
      [Unit]
      Description=SeedDesk VM parallel graphical session
      After=systemd-logind.service systemd-udevd.service seatd.service
      Requires=seatd.service
      Conflicts=getty@{HOST_DESKTOP_TTY}.service

      [Service]
      Type=simple
      Environment=XDG_SESSION_TYPE=wayland
      Environment=XDG_SESSION_CLASS=user
      Environment=XDG_SEAT=seat0
      Environment=XDG_VTNR={HOST_DESKTOP_VT}
      ExecStart=/usr/sbin/runuser --login --shell {HOST_DESKTOP_WRAPPER} -- {self.user}
      Restart=on-failure
      StandardInput=tty-fail
      TTYPath=/dev/{HOST_DESKTOP_TTY}
      KillMode=control-group
      TimeoutStopSec=5s
  - path: /etc/sysctl.d/99-seeddesk-vm-userns.conf
    permissions: '0644'
    content: |
      {self.user_namespace_sysctls[0][0]} = {self.user_namespace_sysctls[0][1]}
      {self.user_namespace_sysctls[1][0]} = {self.user_namespace_sysctls[1][1]}
runcmd:
  - |
    set -eux
    trap 'status=$?; if test "$status" -ne 0; then printf "%s\\n" "$status" > {CACHE_FAILURE_MARKER}; fi' EXIT
    rm -f /etc/apt/sources.list /etc/apt/sources.list.d/*.list
    # Prevent post-install scripts and system-bus activation from starting NM
    # before its fixture's strict device/storage isolation has been installed.
    systemctl mask {' '.join(self.network.masked_services)}
{package_command}
    systemd-tmpfiles --create /etc/tmpfiles.d/seeddesk-vm-network.conf
{chrome_install}
    printf '%s\\n' '{self.user}:{self.password}' | chpasswd
    # Packages have now created the host device groups; fresh guest boots
    # give the login and user services their durable credentials.
    usermod -aG {','.join(self.device_groups)} {self.user}
    sysctl --load /etc/sysctl.d/99-seeddesk-vm-userns.conf
    runuser -u {self.user} -- {BWRAP_PROBE_COMMAND}
    install -d -m 0755 /mnt/seeddesk-artifacts /opt/seeddesk
    systemctl mask {' '.join(self.idle_services)}
    systemctl daemon-reload
    printf '%s\\n' '{cache_key}' > {CACHE_MARKER}
    touch /etc/cloud/cloud-init.disabled
    echo ready > {CACHE_READY_MARKER}
final_message: SeedDesk provisioned cache setup finished
""")  # atomic-write: exempt ready is polled by name, the cache marker read after it, the failure status is diagnostic; editing this text rebuilds the shared image

    def store_config(self, log: Path) -> package_store.StoreConfig:
        from .configuration import CACHE

        return package_store.StoreConfig(
            store=CACHE / package_store.STORE_DIRECTORY_NAME,
            snapshot=self.package_snapshot,
            external=dict(PROVISIONING_STORE_EXTERNAL),
            log=log,
        )

    @contextmanager
    def display_manager_package_store(self, log: Path):
        config = self.store_config(log)
        events = package_store.EventLog(log)
        try:
            yield (lambda: package_store.Connection(config, log=events), self.display_manager_install_command)
        finally:
            events.close()

    @contextmanager
    def account_install_package_store(self, log: Path, packages: tuple[str, ...]):
        # APT resolves the closure against these same signed pinned indexes.
        config = self.store_config(log)
        events = package_store.EventLog(log)
        try:
            yield (lambda: package_store.Connection(config, log=events),
                   self.account_install_store_command)
        finally:
            events.close()

    def account_install_store_command(self, port: int) -> str:
        return f'''sudo bash -eu <<'ACCOUNT_PACKAGES'
source=/etc/apt/sources.list.d/ubuntu.sources
test ! -e "$source.seeddesk-account-saved"
cp -p "$source" "$source.seeddesk-account-saved"
sed 's@http://{package_store.GUEST_ADDRESS}@http://10.0.2.2:{port}@g' "$source.seeddesk-account-saved" > "$source"
{APT_STORE_COMMAND} -o APT::Update::Error-Mode=any update
ACCOUNT_PACKAGES'''

    def account_install_resolution_command(self, names: str) -> str:
        return "sudo apt-get --print-uris --yes --download-only install " + names

    def account_install_store_restore_command(self) -> str:
        return 'sudo mv -f /etc/apt/sources.list.d/ubuntu.sources.seeddesk-account-saved /etc/apt/sources.list.d/ubuntu.sources'

    def package_cache_clean_command(self) -> str:
        # The archives a case installed stay in APT's cache, on a guest disk
        # the host keeps in its memory, until the guest ends.
        return 'sudo apt-get clean'

    def display_manager_install_command(self, port: int) -> str:
        # Keep the sealed image's package set and sources unchanged. APT verifies
        # these case-only indexes and archives exactly as during provisioning.
        return f'''sudo bash -eu <<'DM_PACKAGES'
source=/etc/apt/seeddesk-display-manager.sources
sed 's@http://{package_store.GUEST_ADDRESS}@http://10.0.2.2:{port}@g' /etc/apt/sources.list.d/ubuntu.sources > "$source"
policy=/usr/sbin/policy-rc.d
if test -e "$policy"; then cp -p "$policy" "$policy.seeddesk-dm-saved"; fi
printf '#!/bin/sh\\nexit 101\\n' > "$policy"
chmod 0755 "$policy"
restore() {{ rm -f "$policy" "$source"; if test -e "$policy.seeddesk-dm-saved"; then mv "$policy.seeddesk-dm-saved" "$policy"; fi; }}
trap restore EXIT
export DEBIAN_FRONTEND=noninteractive
{APT_STORE_COMMAND} -o Dir::Etc::sourcelist="$source" -o Dir::Etc::sourceparts=- update
{APT_STORE_COMMAND} -o Dir::Etc::sourcelist="$source" -o Dir::Etc::sourceparts=- --no-install-recommends -y install lightdm lightdm-gtk-greeter at-spi2-core xserver-xorg-core xserver-xorg-input-libinput
DM_PACKAGES'''

    def netdev(self, port: int, config: package_store.StoreConfig) -> str:
        from .core import require

        require(
            config.log is not None,
            "the provisioning package store has no event log",
            "give the store configuration the build's log path",
            "inspect provisioning_store_config",
        )
        command = package_store.serve_command(
            store=config.store,
            log=config.log,
            snapshot=config.snapshot,
            external=config.external,
        )
        return guest_netdev_command(port, command)

    def proof_identity(self) -> tuple[str, dict[str, object]]:
        """The image recipe with one fixed key, for a portable verdict."""
        from .configuration import PROOF_PUBLIC_KEY
        return self.cache_identity(PROOF_PUBLIC_KEY)

    def cache_identity(self, public_key: str) -> tuple[str, dict[str, object]]:
        from .configuration import CACHE_SCHEMA, GUEST_DISK_SIZE

        template = self.cloud_config(public_key, "CACHE_KEY")
        identity: dict[str, object] = {
            "schema": CACHE_SCHEMA,
            "base_image_url": self.image_url,
            "base_image_sha256": self.image_sha256,
            "apt_snapshot": self.package_snapshot,
            "guest_disk_size": GUEST_DISK_SIZE,
            "guest_packages": list(self.guest_packages),
            "public_key": public_key.strip(),
            "cloud_config_sha256": hashlib.sha256(template.encode()).hexdigest(),
        }
        encoded = json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()
        return hashlib.sha256(encoded).hexdigest(), identity

    def boot_fact_command(self) -> str:
        from .configuration import CACHE_MARKER
        from .visual_constants import BWRAP_PROBE_COMMAND
        GUEST_ADDRESS = package_store.GUEST_ADDRESS
        package_names = self.package_names()
        expected_source = f"URIs: http://{GUEST_ADDRESS}/ubuntu/{self.package_snapshot}"
        # Reads every required provisioned-image fact in one SSH command (separate SSH exchanges
        # would add ~1.5s per guest start); each line is tagged so missing facts fail with a
        # specific message.
        return ("; ".join((
            f"echo \"marker $(cat {CACHE_MARKER})\"",
            "if test -f /etc/cloud/cloud-init.disabled; then echo cloud-init-disabled 1; "
            "else echo cloud-init-disabled 0; fi",
            f"dpkg-query -W -f='package ${{db:Status-Abbrev}} ${{Package}} ${{Version}}\\n' {package_names}",
            "echo \"userns $(sysctl -n kernel.apparmor_restrict_unprivileged_userns) "
            "$(sysctl -n kernel.unprivileged_userns_clone)\"",
            f"if {BWRAP_PROBE_COMMAND} >/dev/null 2>&1; then echo bwrap 1; else echo bwrap 0; fi",
            f"if grep -Fxq '{expected_source}' /etc/apt/sources.list.d/ubuntu.sources; "
            "then echo snapshot-source 1; else echo snapshot-source 0; fi",
            "echo \"root-blocks $(df --output=size / | tail -n 1)\"",
            sshd_login_fact_command(),
        )))

    def verify_boot_facts(self, facts: list[str], cache_key: str, repair_image: Path) -> None:
        from .configuration import CACHE_MARKER, GUEST_DISK_SIZE
        from .core import require
        from .visual_constants import BWRAP_PROBE_COMMAND
        package_names = self.package_names()

        def fact(name: str) -> list[str]:
            return [line.split(" ", 1)[1] if " " in line else "" for line in facts
                    if line.split(" ", 1)[0] == name]

        marker = (fact("marker") or [""])[0].strip()
        require(marker == cache_key, "the booted guest does not match its provisioned cache identity", f"delete {repair_image} and its JSON manifest, then rerun make test-all", f"cat {CACHE_MARKER}")
        require(fact("cloud-init-disabled") == ["1"], "cloud-init is not disabled in the provisioned guest", "rebuild the exact provisioned cache", "test -f /etc/cloud/cloud-init.disabled")
        package_status = fact("package")
        require(
            package_status and all(line.startswith("ii ") for line in package_status),
            "the provisioned guest does not contain every exact required package",
            "rebuild the exact provisioned cache",
            f"dpkg-query -W {package_names}",
        )
        user_namespace_policy = (fact("userns") or [""])[0].split()
        require(
            user_namespace_policy == ["0", "1"],
            f"the provisioned guest has incompatible unprivileged-user-namespace policy {user_namespace_policy!r}",
            "rebuild the exact provisioned cache with SeedDesk's Bubblewrap policy",
            "sysctl kernel.apparmor_restrict_unprivileged_userns kernel.unprivileged_userns_clone",
        )
        require(
            fact("bwrap") == ["1"],
            "the provisioned guest cannot create SeedDesk's desktop-user Bubblewrap sandbox",
            "rebuild the exact provisioned cache with unprivileged Bubblewrap namespaces enabled",
            BWRAP_PROBE_COMMAND,
        )
        require(
            fact("snapshot-source") == ["1"],
            "the provisioned guest does not use the pinned Ubuntu snapshot through the host package store",
            "rebuild the exact provisioned cache",
            "cat /etc/apt/sources.list.d/ubuntu.sources",
        )
        root_blocks_text = (fact("root-blocks") or [""])[0].strip()
        root_blocks = int(root_blocks_text) if root_blocks_text.isdigit() else 0
        require(
            root_blocks >= 10 * 1024 * 1024,
            f"guest root filesystem has only {root_blocks} KiB",
            f"rebuild the exact {GUEST_DISK_SIZE} provisioned cache",
            "df -h /",
        )
        require_sshd_refuses_passwords(fact(SSHD_LOGIN_FACT))

    def package_names(self) -> str:
        return " ".join((*self.guest_packages, *self.kernel_module_packages))

    def stack_command(self) -> str:
        return (
            "uname -a; df -h /; cat /etc/apt/sources.list.d/ubuntu.sources; "
            "dpkg-query -W -f='${Package} ${Version}\\n' "
            f"{self.package_names()} linux-image-$(uname -r)"
        )

    def host_policy_install_command(self) -> str:
        return "sudo dpkg --install " + shlex.quote("/mnt/seeddesk-artifacts/" + self.host_policy_filename) + "; "

    def keyboard_setup_command(self) -> str:
        return (
            "printf '%s\\n' 'XKBMODEL=pc105' 'XKBLAYOUT=de' 'XKBVARIANT=' 'XKBOPTIONS=' "
            "| sudo tee /etc/default/keyboard >/dev/null; "
        )


UBUNTU_24_04 = UbuntuGuestRecipe()
