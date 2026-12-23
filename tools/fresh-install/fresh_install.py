#!/usr/bin/env python3
"""Install SeedDesk on a freshly installed distribution, end to end.

This is the one check of what a person with a new machine does first: install
Linux Mint, clone SeedDesk, follow the README, and end up on SeedDesk's VT9.
It is deliberately outside the Test Jobs: no job, acceptance gate, Flake Gate or flake
hunt runs it, it proves nothing to any of them, and it is run by hand, by a
person in a host terminal or through a Mutator chat's trusted KVM broker. Its virtual machine still starts through the Test Worker Pool, like
every other heavy run on this host. README.md beside this file says how to use
it and what it changes on top of a stock installation.

    fresh_install.py base   install Linux Mint into a cached disk image, once
    fresh_install.py run    copy that image, follow the README on it, and check
                            that SeedDesk came up on VT9, locks and unlocks,
                            opens a terminal and comes back after a login
    fresh_install.py control  measure stock churn without installing SeedDesk
"""

from __future__ import annotations

import argparse
import base64
from contextlib import contextmanager, suppress, ExitStack
from dataclasses import asdict, dataclass, field
import datetime
import errno
import gzip
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import select
import signal
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from typing import Iterator, Sequence
import uuid
import zlib

ROOT = Path(__file__).resolve().parents[2]
# fixture-dependency: crates/seeddesk-appearance/themes/original.json
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import private_directories  # noqa: E402
import desktop_checks  # noqa: E402
import footprint  # noqa: E402
import guest_harness  # noqa: E402
import guest_profiles  # noqa: E402
import host_tools  # noqa: E402
import execution  # noqa: E402
import probe_packages  # noqa: E402
import runtime_probe  # noqa: E402
# guest_profiles puts tests/vm on the path.
from vm_acceptance.socket_owners import TCP_TABLES, port_owners  # noqa: E402

MINT_RELEASE = "22.3"
ISO_NAME = guest_profiles.MINT.iso_name
ISO_URL = guest_profiles.MINT.iso_url
ISO_SHA256 = guest_profiles.MINT.iso_sha256
BASE_NAME = guest_profiles.MINT.base_name
ACCOUNT = "seedtest"
PASSWORD = "Test123"
HOSTNAME = "seeddesk-fresh"
# What a guest on QEMU's user network reaches the host's loopback as.
HOST_FROM_GUEST = "10.0.2.2"
DEFAULT_CACHE = Path.home() / ".cache" / "seeddesk-fresh-install"
GIB = 1024 ** 3
BASE_MEMORY_MIB = 4096
# Bounds that catch a hung step rather than judge a slow one.
INSTALL_SECONDS = 3 * 60 * 60
FIRST_BOOT_SECONDS = 45 * 60
BOOT_SECONDS = 15 * 60
STEP_SECONDS = 10 * 60 * 60
SCREEN_INTERVAL_SECONDS = 60
INSTALL_STALL_SECONDS = 10 * 60
# After a launch or a login, and after each key press the run makes in it.
READY_SECONDS = 10 * 60
# SysRq keys and what says the kernel took each: print everything, blocked
# tasks, every task, every active CPU. A kernel with many tasks answers faster than its
# console prints, and then drops its earliest lines, the heading among them.
TASK_STATE_KEYS = (("9", re.compile(rb"sysrq: Changing Loglevel")),
                   ("w", re.compile(rb"sysrq: Show Blocked State")),
                   ("t", re.compile(rb"sysrq: Show State|\btask:\S+ +state:")),
                   ("l", re.compile(rb"sysrq: Show backtrace of all active CPUs")))
TASK_STATE_KEY_SECONDS = 20
TASK_STATE_BYTES = 4 * 1024 * 1024
ACTION_SECONDS = 3 * 60
CONTROLLER = "/var/lib/seeddesk/artifact/seeddeskctl"
DESKTOP_TOOLS = "/var/tmp/seeddesk-fresh-desktop"
INSTALL_REPORT_DIRECTORY = "/var/tmp/seeddesk-fresh-install-report"
# How long each further stock session runs before it is measured. Nothing announces that a desktop has written all it
# writes after a login, so this is time; a file the profile knows to come late is waited for by itself.
STOCK_SESSION_SECONDS = 90
STOCK_FIRST_WRITE_SECONDS = 2 * 60
CONTROL_LABELS = ("after-control-idle", "after-control-reboot", "after-control-final-reboot")


def source_card_edge() -> bytes:
    """The edge of a screen-sharing source nobody chose yet, as Original
    paints it on a fresh installation: the shell's panel edge."""
    theme = json.loads((ROOT / "crates/seeddesk-appearance/themes/original.json").read_text(encoding="utf-8"))
    edge = theme["palette"]["shell"]["panel_edge"]
    return bytes(int(edge[at:at + 2], 16) for at in (1, 3, 5))


def log(message: str) -> None:
    print(f"[{datetime.datetime.now().strftime('%H:%M:%S')}] {message}", flush=True)


class Failure(RuntimeError):
    """A step did not reach its outcome; the message says which and why."""


class HostCondition(Failure, execution.HostUnavailable):
    """Missing host tools, KVM or disk space prevent the experiment."""


class CommandFailure(Failure):
    def __init__(self, message: str, exit_status: int):
        super().__init__(message)
        self.exit_status = exit_status




HOST_TOOLS: dict[str, str] = {}


def host_tool(name: str) -> str:
    # Preflight resolves and verifies every actual host command before a VM
    # starts. The bare name keeps command construction usable in pure tests.
    return HOST_TOOLS.get(name, name)


def require_host(cache: Path, free_gib: int, profile=guest_profiles.MINT) -> None:
    try:
        for name in ("qemu-system-x86_64", "qemu-img", "ssh", "ssh-keygen", "curl", "git"):
            HOST_TOOLS[name] = host_tools.find_tool(name)
        HOST_TOOLS["7z"] = host_tools.find_tool("7z", "7zz")
        if profile.uefi:
            host_tools.find_firmware()
    except RuntimeError as error:
        raise HostCondition(str(error)) from error
    if not os.access("/dev/kvm", os.R_OK | os.W_OK):
        raise HostCondition("this host has no usable /dev/kvm. Switch CPU virtualization on in the firmware settings, "
                      "or give this account access to /dev/kvm")
    cache.mkdir(parents=True, exist_ok=True)
    free = shutil.disk_usage(cache).free
    if free < free_gib * GIB:
        raise HostCondition(f"{cache} has {free / GIB:.0f} GiB free; this needs about {free_gib} GiB. "
                      "Free some space or pass --cache on a larger disk")


def uefi_drives(variables: Path, *, template: Path | None = None) -> list[str]:
    try:
        code, stock_vars = host_tools.find_firmware()
    except RuntimeError as error:
        raise Failure(str(error)) from error
    if not variables.exists():
        shutil.copyfile(template or stock_vars, variables)
        variables.chmod(0o600)
    return ["-drive", f"if=pflash,format=raw,readonly=on,file={code}",
            "-drive", f"if=pflash,format=raw,file={variables}"]


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(16 * 1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def ensure_iso(cache: Path, given: Path | None, profile=guest_profiles.MINT) -> Path:
    iso = given if given is not None else cache / profile.iso_name
    if given is None and not iso.exists():
        log(f"Downloading {profile.iso_name} (about {profile.iso_size_gib} GB).")
        partial = iso.with_name(iso.name + ".part")
        addresses = (profile.iso_url, *profile.iso_archive_urls)
        for address in addresses:
            # An HTTP error (curl exit 22) from a tree its upstream has emptied
            # passes on to the archive that keeps the same bytes.
            completed = subprocess.run([host_tool("curl"), "--fail", "--location", "--retry", "5",
                                        "--continue-at", "-", "--output", os.fspath(partial), address])
            if completed.returncode == 0:
                break
            if completed.returncode != 22 or address == addresses[-1]:
                raise subprocess.CalledProcessError(completed.returncode, completed.args)
        partial.rename(iso)
    log(f"Checking {iso.name} against its published checksum.")
    if sha256(iso) != profile.iso_sha256:
        raise Failure(f"{iso} is not the {profile.description} image this tool pins "
                      f"(SHA-256 {profile.iso_sha256}). Delete it and run again to download it")
    return iso


def extract(iso: Path, directory: Path, members: Sequence[str]) -> None:
    subprocess.run([host_tool("7z"), "e", "-y", f"-o{directory}", os.fspath(iso), *members],
                   check=True, stdout=subprocess.DEVNULL)
    for member in members:
        if not (directory / Path(member).name).is_file():
            raise Failure(f"{iso.name} holds no {member}")


def live_arguments(grub: str) -> list[str]:
    """The kernel arguments the ISO's first boot entry starts the live
    system with, less the ones that only make sense to GRUB or a screen."""

    for line in grub.splitlines():
        words = line.split()
        if words[:1] == ["linux"]:
            return [word for word in words[2:]
                    if word not in ("quiet", "splash", "--") and not word.startswith("iso-scan/filename=")]
    raise Failure("the ISO's boot menu names no kernel")


def installer_arguments(grub: str, port: int) -> list[str]:
    # PID 1 passes this credential to resolved; casper leaves /proc/cmdline
    # intact. This is QEMU's DNS proxy, not a public DNS override.
    return [*live_arguments(grub), "automatic-ubiquity", "noprompt",
            f"url=http://{HOST_FROM_GUEST}:{port}/seeddesk.seed",
            "systemd.set_credential=network.dns:10.0.2.3",
            "printk.devkmsg=on", "console=ttyS0,115200", "console=tty0", "--"]


def ensure_key(cache: Path) -> Path:
    key = cache / "id_ed25519"
    if not key.exists():
        subprocess.run([host_tool("ssh-keygen"), "-q", "-t", "ed25519", "-N", "", "-C", "seeddesk-fresh-install",
                        "-f", os.fspath(key)], check=True)
    return key



FIRST_BOOT_UNIT = "seeddesk-fresh-install-first-boot.service"
FIRST_BOOT_PROGRAM = "/usr/local/sbin/seeddesk-fresh-install-first-boot"

SERIAL_FAILURE = "SEEDDESK_FRESH_INSTALL_FAILED "
FIRST_BOOT_READY = "SEEDDESK_FRESH_INSTALL_READY first-boot"
INSTALLER_READY = "SEEDDESK_FRESH_INSTALL_READY installer-setup"
# The installed system's kernel and systemd talk to the serial port too; the
# last console= is /dev/console, where systemd reports failed units.
SERIAL_CONSOLE = "console=tty0 console=ttyS0,115200"

FIRST_BOOT_SCRIPT = guest_profiles.MINT.first_boot_script.format(
    serial_failure=SERIAL_FAILURE, first_boot_unit=FIRST_BOOT_UNIT, first_boot_ready=FIRST_BOOT_READY,
    sshd_login_drop_in=guest_profiles.sshd_login_drop_in_command())

FIRST_BOOT_SERVICE = f"""[Unit]
Description=Install the SSH server the SeedDesk fresh-install test uses
Wants=network-online.target
After=network-online.target
# ttyS0 is also the system console, so systemd starts a getty on it, and agetty
# hangs the port up when it opens it: this service's output would end mid-install.
Before=serial-getty@ttyS0.service

[Service]
Type=oneshot
ExecStart={FIRST_BOOT_PROGRAM}
StandardOutput=tty
StandardError=tty
TTYPath=/dev/ttyS0
# Also report failures before the script starts (for example an ExecStart error).
ExecStopPost=/bin/sh -c 'if [ "$$SERVICE_RESULT" != success ]; then echo "{SERIAL_FAILURE}first-boot: service result=$$SERVICE_RESULT exit=$$EXIT_CODE/$$EXIT_STATUS"; fi'

[Install]
WantedBy=multi-user.target
"""


def debconf_delivered(value: str) -> str:
    """Mint 22.3 debconf transforms preseeded strings: casper-set-selections strips leading
    whitespace, ConfModule collapses whitespace runs, and Format::822 unescapes \\n on read,
    truncating answers at the first newline.
    """
    collapsed = " ".join(value.split())
    return collapsed.replace("\\n", "\n").split("\n", 1)[0]


def debconf_safe(name: str, value: str) -> str:
    if debconf_delivered(value) != value or "\\" in value:
        raise Failure(f"{name} would not reach Ubiquity intact: debconf collapses whitespace runs and turns "
                      "a backslash-n into a newline that ends the value. Write it without backslashes "
                      "or repeated whitespace")
    return value


# A newline built without a backslash, which debconf would not deliver.
NEWLINE = "nl=$(echo x; echo x); nl=${nl%x}; nl=${nl#x}"


def live_dns_diagnostics() -> str:
    return " ; ".join([
        "echo 'Live DNS: kernel command line and resolver configuration'",
        "cat /proc/cmdline /etc/resolv.conf || true",
        "if timeout 30 resolvectl status; then resolver_status=0; else resolver_status=$?; fi",
        "echo \"Live DNS: resolvectl status (exit $resolver_status)\"",
        "for mirror in archive.ubuntu.com packages.linuxmint.com; do "
        "if timeout 30 getent ahostsv4 \"$mirror\"; then dns_status=0; else dns_status=$?; fi; "
        "echo \"Live DNS: getent ahostsv4 $mirror (exit $dns_status)\"; done",
    ])


def installer_diagnostics() -> str:
    return " ; ".join([
        "ip address || true", "ip route || true", "timeout 30 nmcli device show || true",
        live_dns_diagnostics(),
        "tail -n 100 /var/log/installer/syslog /var/log/installer/debug /var/log/syslog 2>/dev/null || true",
    ])


def installer_command(body: str, phase: str) -> str:
    """One debconf line for Ubiquity's `sh -c`: installs an EXIT trap before I/O preserving exit
    status, writes to `/dev/kmsg` instead of opening a serial tty, retains live and `/target` logs,
    and forbids backslashes or whitespace runs (`debconf_safe`).
    """
    live_log = f"/tmp/seeddesk-fresh-install-{phase}.log"
    target_log = f"/target/var/log/installer/seeddesk-fresh-install-{phase}.log"
    # kmsg writes are best effort, in a subshell so even a redirection error
    # cannot end the reporting shell. Error priority also survives console
    # log-level changes. Emit the failure marker last, after saving evidence.
    emit = "(printf '<3>%.900s%s' \"$line\" \"$nl\" > /dev/kmsg) || printf '%s%s' \"$line\" \"$nl\" >&2"
    finish = (
        'status=$?; trap - EXIT; set +e; '
        f'if [ "$status" -ne 0 ]; then {{ {installer_diagnostics()}; }} >> {live_log} 2>&1; fi; '
        f'if [ -f {live_log} ]; then while IFS= read -r line || [ -n "$line" ]; do '
        f'{emit}; done < {live_log}; fi; '
        f'if [ "$status" -ne 0 ]; then '
        f'line=$(printf "{SERIAL_FAILURE}{phase}: %s (exit %s)" "$stage" "$status"); '
        f'printf "%s%s" "$line" "$nl" >> {live_log}; fi; '  # atomic-write: exempt this shell appends the marker before copying the completed diagnostic log; there are no concurrent readers
        f'if mkdir -p /target/var/log/installer && cp {live_log} {target_log}; then :; '
        f'else line="Installer: could not save diagnostics to {target_log}"; {emit}; fi; '
        f'if [ "$status" -ne 0 ]; then '
        f'line=$(printf "{SERIAL_FAILURE}{phase}: %s (exit %s)" "$stage" "$status"); {emit}; fi; '
        'exit "$status"'
    )
    script = (f"{NEWLINE}; stage={shlex.quote(phase)}; trap {shlex.quote(finish)} EXIT; set -eu; "
              f"{{ echo \"Installer: $stage started\"; {body}; }} > {live_log} 2>&1")
    return "sh -c " + shlex.quote(script)


def success_command(authorized_keys: bytes) -> str:
    if not authorized_keys.strip():
        raise Failure("the fresh-install SSH public key is empty")
    wants = "/target/etc/systemd/system/multi-user.target.wants"
    ssh = f"/target/home/{ACCOUNT}/.ssh"
    commands = [
        "stage='recording live DNS state'",
        live_dns_diagnostics(),
        "stage='writing embedded SSH setup files'",
        f"mkdir -p /target/usr/local/sbin {wants}",
        f"uid=$(chroot /target id -u {ACCOUNT})",
        f"gid=$(chroot /target id -g {ACCOUNT})",
        private_directories.private_directory_command(ssh, owner='"$uid:$gid"'),
    ]
    for path, content, mode in (
        (f"/target{FIRST_BOOT_PROGRAM}", FIRST_BOOT_SCRIPT.encode(), "0755"),
        (f"/target/etc/systemd/system/{FIRST_BOOT_UNIT}", FIRST_BOOT_SERVICE.encode(), "0644"),
        (f"{ssh}/authorized_keys", authorized_keys, "0600"),
    ):
        encoded = base64.b64encode(content).decode("ascii")
        digest = hashlib.sha256(content).hexdigest()
        owner = '"$uid":"$gid"' if path.endswith("authorized_keys") else "0:0"
        commands.append(
            f"printf %s {shlex.quote(encoded)} | base64 -d > {path}.new; "
            f"test -s {path}.new; "
            f"sum=$(sha256sum < {path}.new); test \"${{sum%% *}}\" = {digest}; "
            f"chmod {mode} {path}.new; "
            f"chown {owner} {path}.new; "
            f'test "$(stat -c %a {path}.new)" = {mode.lstrip("0")}; '
            f"mv -f {path}.new {path}"
        )
    commands.extend([
        "stage='enabling and verifying the first-boot service'",
        f"ln -sf /etc/systemd/system/{FIRST_BOOT_UNIT} {wants}/{FIRST_BOOT_UNIT}",
        f'test "$(readlink {wants}/{FIRST_BOOT_UNIT})" = /etc/systemd/system/{FIRST_BOOT_UNIT}',
        f'test "$(stat -c %a {ssh})" = 700',
        f'test "$(stat -c %u:%g {ssh})" = "$uid:$gid"',
        f'test "$(stat -c %u:%g {ssh}/authorized_keys)" = "$uid:$gid"',
        "echo 'Installer: embedded SSH setup verified and enabled'",
        # GRUB's defaults keep the console across kernel updates; grub.cfg is
        # edited too because update-grub needs /dev, /proc and /sys in /target,
        # which Ubiquity has already unmounted.
        "stage='giving the installed system a serial console'",
        f"sed -i 's|^GRUB_CMDLINE_LINUX=\"|GRUB_CMDLINE_LINUX=\"{SERIAL_CONSOLE} |' /target/etc/default/grub",
        f"grep -q '^GRUB_CMDLINE_LINUX=\"{SERIAL_CONSOLE} ' /target/etc/default/grub",
        f"sed -i '/^[[:space:]]*linux[[:space:]]/s|$| {SERIAL_CONSOLE}|' /target/boot/grub/grub.cfg",
        f"grep -q '^[[:space:]]*linux[[:space:]].* {SERIAL_CONSOLE}$' /target/boot/grub/grub.cfg",
        f"echo '{INSTALLER_READY}'",
    ])
    return installer_command(" ; ".join(commands), "installer-setup")


def installer_failure_command() -> str:
    return installer_command(" ; ".join([
        "stage='Ubiquity reported an installation failure'",
        "exit 1",
    ]), "installer")


def answers(authorized_keys: bytes) -> str:
    """Ubiquity preseed fetched by casper via `url=`: English/US, whole disk, single auto-login
    user, no codecs or updates, boot-credential DNS; embeds setup files and powers off when done.
    """

    success = debconf_safe("ubiquity/success_command", success_command(authorized_keys))
    failure = debconf_safe("ubiquity/failure_command", installer_failure_command())
    return f"""d-i debian-installer/language string en
d-i debian-installer/country string US
d-i debian-installer/locale string en_US.UTF-8
d-i localechooser/supported-locales multiselect en_US.UTF-8
d-i keyboard-configuration/xkb-keymap select us
d-i keyboard-configuration/layoutcode string us
d-i keyboard-configuration/variantcode string
d-i console-setup/ask_detect boolean false
d-i time/zone string Etc/UTC
d-i clock-setup/utc boolean true
d-i clock-setup/ntp boolean false
d-i netcfg/choose_interface select auto
d-i netcfg/get_hostname string {HOSTNAME}
d-i netcfg/get_domain string
d-i partman-auto/disk string /dev/vda
d-i partman-auto/method string regular
d-i partman-auto/choose_recipe select atomic
d-i partman-lvm/device_remove_lvm boolean true
d-i partman-md/device_remove_md boolean true
d-i partman-partitioning/confirm_write_new_label boolean true
d-i partman/default_filesystem string ext4
d-i partman/choose_partition select finish
d-i partman/confirm boolean true
d-i partman/confirm_nooverwrite boolean true
d-i partman-efi/non_efi_system boolean true
d-i passwd/user-fullname string SeedDesk Test
d-i passwd/username string {ACCOUNT}
d-i passwd/user-password password {PASSWORD}
d-i passwd/user-password-again password {PASSWORD}
d-i passwd/auto-login boolean true
d-i user-setup/allow-password-weak boolean true
d-i user-setup/encrypt-home boolean false
d-i grub-installer/only_debian boolean true
d-i grub-installer/with_other_os boolean true
d-i grub-installer/bootdev string /dev/vda
ubiquity ubiquity/use_nonfree boolean false
ubiquity ubiquity/download_updates boolean false
ubiquity ubiquity/minimal_install boolean false
ubiquity ubiquity/summary note
ubiquity ubiquity/reboot boolean true
ubiquity ubiquity/poweroff boolean true
ubiquity ubiquity/success_command string {success}
ubiquity ubiquity/failure_command string {failure}
ubiquity ubiquity/automation_failure_command string {failure}
"""


@contextmanager
def serving(files: dict[str, bytes]) -> Iterator[int]:
    """Serve `files` to the guest from memory on an ephemeral loopback port,
    which QEMU's user network shows the guest as HOST_FROM_GUEST."""

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802 - the standard handler name
            body = files.get(self.path.lstrip("/"))
            if body is None:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *arguments: object) -> None:  # noqa: A002
            log(f"guest fetched: {format % arguments}")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server.server_address[1]
    finally:
        server.shutdown()
        server.server_close()




def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def ppm_pixels(data: bytes) -> tuple[int, int, bytes]:
    fields: list[bytes] = []
    position = 0
    while len(fields) < 4:
        while data[position:position + 1].isspace():
            position += 1
        if data[position:position + 1] == b"#":
            position = data.index(b"\n", position)
            continue
        end = position
        while end < len(data) and not data[end:end + 1].isspace():
            end += 1
        if end == len(data):
            raise Failure("QEMU's screendump has an incomplete PPM header")
        fields.append(data[position:end])
        position = end
    if fields[0] != b"P6" or fields[3] != b"255":
        raise Failure("QEMU's screendump is not an 8-bit binary PPM")
    width, height = int(fields[1]), int(fields[2])
    pixels = data[position + 1:]
    if width <= 0 or height <= 0 or len(pixels) != width * height * 3:
        raise Failure("QEMU's screendump has incomplete pixels")
    return width, height, pixels


def ppm_to_png(data: bytes) -> bytes:

    width, height, pixels = ppm_pixels(data)
    stride = width * 3
    raw = b"".join(b"\0" + pixels[row * stride:(row + 1) * stride] for row in range(height))

    def chunk(kind: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


@dataclass(frozen=True)
class ScreenState:
    digest: str
    blank: bool
    colours: int = 0

    @classmethod
    def from_ppm(cls, data: bytes) -> ScreenState:
        width, height, pixels = ppm_pixels(data)
        # A black display with QEMU's small "Display output is not active"
        # notice is blank too. Treating a dark frame conservatively as blank
        # preserves the timer; it can never masquerade as installation progress.
        blank = sum(value > 32 for value in pixels) <= len(pixels) // 100
        digest = hashlib.sha256(struct.pack(">II", width, height) + pixels).hexdigest()
        return cls(digest, blank, desktop_checks.distinct_colours(pixels))

    @property
    def drawn(self) -> bool:
        # Not `blank`: that judges installer screens by brightness, and
        # SeedDesk's desktop and lock screen are dark by design.
        return self.colours >= desktop_checks.DRAWN_COLOURS


@dataclass
class InstallerScreenWatch:
    # The last two different screens: a text cursor blinks on a system that
    # has stopped, and the pictures then alternate between the two.
    recent: tuple[str, ...] = ()
    unchanged_since: float | None = None
    last_active_picture: Path | None = None

    def observe(self, state: ScreenState, picture: Path, now: float) -> None:
        new = not state.blank and state.digest not in self.recent
        if self.unchanged_since is None or new:
            self.unchanged_since = now
        if new:
            self.recent = (*self.recent[-1:], state.digest)
        if not state.blank:
            self.last_active_picture = picture
        if now - self.unchanged_since >= INSTALL_STALL_SECONDS:
            detail = (f"; last active screen: {self.last_active_picture}"
                      if state.blank and self.last_active_picture else "")
            raise Failure("the installer stopped changing; it may be waiting on a dialog; "
                          f"last screenshot: {picture}{detail}")


@dataclass
class Machine:

    # Not a field: the kernel's tables on every machine, fixture files in tests.
    socket_tables = TCP_TABLES

    disk: Path
    artifacts: Path
    memory_mib: int
    cpus: int
    display: bool
    extra: list[str] = field(default_factory=list)
    firmware: list[str] = field(default_factory=list)
    serial_name: str = "serial.log"
    ready_marker: str = FIRST_BOOT_READY
    # An installer runs its own system, which nothing here asks for its tasks.
    task_states: bool = True
    ssh_port: int = 0
    process: subprocess.Popen | None = None
    monitor_directory: Path | None = None
    screen_state: ScreenState | None = field(default=None, init=False)
    _memory_group: Path | None = field(default=None, init=False, repr=False)
    _memory_before: dict = field(default_factory=dict, init=False, repr=False)
    _exit_record: dict | None = field(default=None, init=False, repr=False)

    def memory_events(self) -> dict:
        """Bounded, advisory cgroup counters; unavailable is never zero."""
        if self._memory_group is None:
            return {"available": False, "reason": "no visible unified cgroup"}
        try:
            with (self._memory_group / "memory.events").open("rb") as stream:
                data = stream.read(4097)
            if len(data) > 4096:
                raise ValueError("memory.events exceeds 4096 bytes")
            counts = {}
            for line in data.decode("ascii").splitlines():
                name, value = line.split()
                if not re.fullmatch(r"[a-z_]+", name) or not value.isascii() or not value.isdecimal() or name in counts:
                    raise ValueError("invalid memory.events counter")
                counts[name] = int(value)
            if not counts:
                raise ValueError("empty memory.events")
            return {"available": True, "counts": counts}
        except (OSError, ValueError) as error:
            return {"available": False, "reason": str(error)}

    def prepare_exit_evidence(self, *, proc: Path = Path("/proc"), cgroups: Path = Path("/sys/fs/cgroup")) -> None:
        self._memory_group = None
        try:
            # Popen inherits this group unchanged. Read it before spawning so
            # even an immediate QEMU exit cannot erase the observation.
            with (proc / "self/cgroup").open("rb") as stream:
                data = stream.read(4097)
            if len(data) > 4096:
                raise ValueError("cgroup membership exceeds 4096 bytes")
            groups = [line[3:] for line in data.decode("ascii").splitlines() if line.startswith("0::")]
            if len(groups) != 1 or not groups[0].startswith("/") or ".." in Path(groups[0]).parts:
                raise ValueError("no visible unified cgroup")
            self._memory_group = cgroups / groups[0].lstrip("/")
            self._memory_before = self.memory_events()
        except (OSError, ValueError) as error:
            self._memory_before = {"available": False, "reason": str(error)}

    def record_exit(self, *, stop_requested: bool, forced_kill: bool) -> None:
        if self.process is None:
            return
        if self._exit_record is None:
            status = self.process.poll()
            self._exit_record = {"schema_version": 1, "pid": self.process.pid, "returncode": status,
                "signal": -status if status is not None and status < 0 else None,
                "stop_requested": stop_requested, "forced_kill": forced_kill,
                # These may include other members; an increase alone does
                # not prove that the kernel killed this QEMU process.
                "memory_events": {"scope": "inherited launcher cgroup",
                    "path": str(self._memory_group) if self._memory_group is not None else None,
                    "before": self._memory_before, "after": self.memory_events()}}
        try:
            atomic_file.write_text(self.artifacts / f"{self.serial_log.stem}-qemu-exit-{self.process.pid}.json",
                                   json.dumps(self._exit_record, indent=2) + "\n")
        except (OSError, TypeError, ValueError) as error:
            log(f"Could not retain QEMU exit diagnostics: {error}")

    def command(self) -> list[str]:
        return [
            host_tool("qemu-system-x86_64"), "-enable-kvm", "-cpu", "host", "-machine", "q35,accel=kvm",
            "-m", str(self.memory_mib), "-smp", str(self.cpus), "-no-reboot",
            "-display", "gtk" if self.display else "none",
            # Cached UEFI variables name the disk at PCI slot 4. Pin the
            # original devices so adding input devices cannot move that path.
            "-drive", f"file={self.disk},if=none,id=systemdisk,format=qcow2,discard=unmap",
            "-device", "virtio-blk-pci,drive=systemdisk,addr=0x4",
            "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{self.ssh_port}-:22",
            "-device", "virtio-net-pci,netdev=net0,addr=0x1",
            # The graphics device SeedDesk's own VM layers drive it on.
            "-vga", "none", "-device", "virtio-gpu-pci,addr=0x2",
            "-device", "qemu-xhci,addr=0x3", "-device", "usb-tablet",
            # Virtio queues each key transition; a USB keyboard can collapse a
            # short press between its guest polling intervals.
            "-device", "virtio-keyboard-pci",
            "-chardev", f"file,id=serial0,path={self.serial_log},append=on",
            "-serial", "chardev:serial0",
            "-qmp", f"unix:{self.monitor},server=on,wait=off",
            *(["-smbios", "type=11,value=" + guest_profiles.TASK_STATE_CREDENTIAL] if self.task_states else []),
            *self.firmware, *self.extra,
        ]

    @property
    def serial_log(self) -> Path:
        return self.artifacts / self.serial_name

    def serial_status(self) -> tuple[bool, str | None]:
        """Read bounded recent console output; ignore an unfinished marker."""
        try:
            with self.serial_log.open("rb") as stream:
                stream.seek(0, os.SEEK_END)
                stream.seek(max(0, stream.tell() - 128 * 1024))
                data = stream.read()
        except FileNotFoundError:
            return False, None
        lines = terminal_text(data).split(b"\n")[:-1]
        ready = False
        for raw in lines:
            line = raw.decode("utf-8", errors="replace").strip("\r")
            # kmsg console output has a kernel timestamp; the installed
            # first-boot service still writes an ordinary tty line.
            line = re.sub(r"^\[\s*\d+(?:\.\d+)?\]\s*", "", line)
            if line.startswith(SERIAL_FAILURE):
                return False, line[len(SERIAL_FAILURE):]
            ready = ready or line == self.ready_marker
        return ready, None

    def check_serial_failure(self) -> bool:
        ready, failure = self.serial_status()
        if failure is not None:
            raise Failure(f"{failure}; see {self.serial_log}")
        return ready

    @property
    def monitor(self) -> Path:
        assert self.monitor_directory is not None
        return self.monitor_directory / "qmp"

    def start(self) -> None:
        self.ssh_port = self.ssh_port or free_port()
        # A unix socket's path is short; the artifact directory may not be.
        self.monitor_directory = Path(tempfile.mkdtemp(prefix="seeddesk-fresh-"))
        command = self.command()
        atomic_file.write_text(self.artifacts / "qemu-command.txt", shlex.join(command) + "\n")
        atomic_file.write_text(self.artifacts / (self.serial_log.stem + "-qemu-command.txt"), shlex.join(command) + "\n")
        self.prepare_exit_evidence()
        with (self.artifacts / "qemu.log").open("ab") as output:
            self.process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=output,
                                            stderr=subprocess.STDOUT)
        self._exit_record = None

    def running(self) -> bool:
        return self.process is not None and self.process.poll() is None

    def ssh_forward_is_own(self) -> bool:
        """True iff this QEMU owns a listening socket on `ssh_port` and no other account does; False
        if nothing listens yet. Raises Failure on stopped QEMU, another account's socket (any
        address), or unreadable tables.
        """
        if not self.running():
            raise Failure(f"the machine stopped; nothing more is sent to port {self.ssh_port}; see {self.artifacts}")
        try:
            owners = port_owners([self.ssh_port], self.socket_tables, listening_only=True, require_readable=True)
        except OSError as error:
            raise Failure("cannot read /proc/net/tcp or /proc/net/tcp6 to check who holds the guest's SSH port "
                          f"{self.ssh_port}") from error
        uids = owners.get(self.ssh_port, set())
        others = sorted(uids - {os.geteuid()})
        if others:
            raise Failure(f"another account on this machine (UID {', '.join(map(str, others))}; 65534 is an account "
                          f"this job's namespace cannot name) holds the guest's SSH port {self.ssh_port}, not this "
                          "run's QEMU; nothing was sent to it, and the run stops here")
        return bool(uids)

    def qmp(self, execute: str, arguments: dict | None = None) -> dict:
        with socket.socket(socket.AF_UNIX) as connection:
            connection.settimeout(30)
            connection.connect(os.fspath(self.monitor))
            stream = connection.makefile("rwb")
            stream.readline()
            for request in ({"execute": "qmp_capabilities"},
                            {"execute": execute, **({"arguments": arguments} if arguments else {})}):
                stream.write(json.dumps(request).encode() + b"\n")
                stream.flush()
                while True:
                    reply = json.loads(stream.readline())
                    if "return" in reply or "error" in reply:
                        break
            if "error" in reply:
                raise Failure(f"QEMU refused {execute}: {reply['error']}")
            return reply["return"]

    def send_keys(self, *chords: Sequence[str]) -> None:
        check = getattr(self, "keyboard_check", None)
        if check is None:
            raise Failure("The guest's virtio keyboard has not been checked. No keystroke was sent.")
        check()
        for chord in chords:
            self.press(chord)

    def press(self, chord: Sequence[str]) -> None:
        # Timed send-key presses overlap, dropping consecutive identical
        # keys. Distinct input frames carry every down and up transition.
        try:
            self.qmp("input-send-event", {"events": [
                {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": key}}}
                for key in chord]})
        finally:
            self.qmp("input-send-event", {"events": [
                {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": key}}}
                for key in reversed(chord)]})

    def serial_since(self, offset: int) -> bytes:
        with self.serial_log.open("rb") as stream:
            stream.seek(offset)
            return stream.read(TASK_STATE_BYTES)

    def keep_task_states(self, name: str) -> Path | None:
        """Ask the guest's kernel through SysRq what each of its tasks waits for, and keep the answer from the
        serial console. It needs nothing but the kernel and its keyboard, so it also works on a guest that
        never answers SSH. None when the kernel said nothing; a failed attempt never hides the caller's error.
        """
        if not self.running():
            return None
        try:
            start = self.serial_log.stat().st_size
            told = False
            for key, taken in TASK_STATE_KEYS:
                asked = self.serial_log.stat().st_size
                deadline, size, answer = time.monotonic() + TASK_STATE_KEY_SECONDS, -1, b""
                while time.monotonic() < deadline and not (taken.search(answer) and len(answer) == size):
                    if not taken.search(answer):
                        # A key can stay unanswered; asking again changes nothing in the guest.
                        self.press(("alt", "sysrq", key))
                    size = len(answer)
                    # sleep: exempt the kernel does not say when its answer is complete; a serial log that stopped growing does
                    time.sleep(2)
                    answer = self.serial_since(asked)
                told = told or (key != "9" and taken.search(answer) is not None)
            if not told:
                return None
            kept = self.artifacts / f"{name}.log"
            atomic_file.write_bytes(kept, self.serial_since(start))
            return kept
        except (OSError, ValueError, Failure) as error:
            log(f"Could not ask the guest's kernel for its task states: {error}")
            return None

    def screenshot(self, name: str) -> Path | None:

        self.screen_state = None
        self.screen_pixels = None
        if not self.running():
            return None
        assert self.monitor_directory is not None
        dump = self.monitor_directory / "screen.ppm"
        try:
            self.qmp("screendump", {"filename": os.fspath(dump)})
            picture = self.artifacts / f"{name}.png"
            data = dump.read_bytes()
            atomic_file.write_bytes(picture, ppm_to_png(data))
            self.screen_state = ScreenState.from_ppm(data)
            self.screen_width, self.screen_height, self.screen_pixels = ppm_pixels(data)
            return picture
        except (OSError, ValueError, Failure):
            return None
        finally:
            dump.unlink(missing_ok=True)

    def wait_until_off(self, seconds: float, *, screens: str | None = None) -> None:
        """Wait for shutdown; with `screens`, also detect an unchanged installer dialog. Missing
        screenshots count as no progress, and blanking preserves the prior active screen's timer
        instead of resetting the 10-minute budget.
        """

        assert self.process is not None
        deadline = time.monotonic() + seconds
        taken = 0
        screen_watch = InstallerScreenWatch()
        next_screen = time.monotonic() + SCREEN_INTERVAL_SECONDS
        while self.running():
            self.check_serial_failure()
            if time.monotonic() > deadline:
                self.screenshot(f"{screens or 'machine'}-stalled")
                raise Failure(f"the machine did not finish within {seconds / 60:.0f} minutes; "
                              f"see {self.artifacts}")
            if screens and time.monotonic() >= next_screen:
                taken += 1
                picture = self.screenshot(f"{screens}-{taken:03d}")
                if picture is not None and self.screen_state is not None:
                    screen_watch.observe(self.screen_state, picture, time.monotonic())
                next_screen += SCREEN_INTERVAL_SECONDS
            wake = min(deadline, next_screen) if screens else deadline
            with suppress(subprocess.TimeoutExpired):
                self.process.wait(timeout=min(5, max(0.0, wake - time.monotonic())))
        self.check_serial_failure()
        if self.process.returncode != 0:
            raise Failure(f"QEMU exited with status {self.process.returncode}; see {self.artifacts / 'qemu.log'}")

    def stop(self) -> None:
        stop_requested = self.running()
        forced_kill = False
        if stop_requested:
            with suppress(OSError, Failure, ValueError):
                self.qmp("quit")
            assert self.process is not None
            try:
                self.process.wait(timeout=60)
            except subprocess.TimeoutExpired:
                forced_kill = True
                self.process.kill()
                self.process.wait()
        self.record_exit(stop_requested=stop_requested, forced_kill=forced_kill)
        if self.monitor_directory is not None:
            shutil.rmtree(self.monitor_directory, ignore_errors=True)




@dataclass
class Guest:
    machine: Machine
    key: Path
    command_results: list[dict] = field(default_factory=list)

    def __post_init__(self):
        from keyboard_input import require_keyboard
        self.machine.keyboard_check = lambda: require_keyboard(self, Failure)

    def argv(self, command: str, *, terminal: bool = False) -> list[str]:
        if not self.machine.ssh_forward_is_own():
            raise Failure(f"nothing of this run listens on the guest's SSH port {self.machine.ssh_port}; "
                          "nothing was sent")
        return [host_tool("ssh"), "-F", "/dev/null", "-i", os.fspath(self.key), "-p", str(self.machine.ssh_port),
                "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                "-o", "LogLevel=ERROR", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10",
                "-o", "ServerAliveInterval=30", *(["-tt"] if terminal else []),
                f"{ACCOUNT}@127.0.0.1", command]

    def output(self, command: str, *, timeout: float = 120) -> str:
        completed = subprocess.run(self.argv(command), capture_output=True, text=True, timeout=timeout)
        if completed.returncode != 0:
            raise Failure(f"`{command}` failed in the guest: {completed.stderr.strip()[-2000:]}")
        return completed.stdout

    def privileged_output(self, command: str, *, timeout: float = 120) -> str:
        completed = subprocess.run(self.argv(f"sudo -S -p '' sh -c {shlex.quote(command)}"),
                                   input=PASSWORD + "\n", capture_output=True, text=True, timeout=timeout)
        if completed.returncode != 0:
            raise Failure(f"`{command}` failed in the guest: {completed.stderr.strip()[-2000:]}")
        return completed.stdout

    def _stream(self, name: str, remote: str, recorded_command: str, *, sudo: bool,
                timeout: float | None, terminal: bool = False, stdin: bytes | None = None,
                on_chunk=None, answers: list[dict] | None = None, timeout_detail=None) -> None:
        timed_out = False
        has_stdin = stdin is not None or on_chunk is not None
        with (self.machine.artifacts / f"{name}.log").open("ab") as transcript, \
                subprocess.Popen(self.argv(remote, terminal=terminal),
                                 stdin=subprocess.PIPE if has_stdin else subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as process:
            try:
                if stdin is not None:
                    assert process.stdin is not None
                    process.stdin.write(stdin)
                    process.stdin.close()
                deadline = time.monotonic() + timeout if timeout is not None else None
                assert process.stdout is not None
                while True:
                    ready, _, _ = select.select([process.stdout], [], [],
                        min(5, max(0, deadline - time.monotonic())) if deadline is not None else 5)
                    if ready:
                        chunk = os.read(process.stdout.fileno(), 65536)
                        if not chunk:
                            break
                        transcript.write(chunk)
                        transcript.flush()
                        sys.stdout.buffer.write(chunk)
                        sys.stdout.flush()
                        if on_chunk is not None:
                            assert process.stdin is not None
                            on_chunk(chunk, process.stdin)
                    if deadline is not None and time.monotonic() > deadline:
                        raise subprocess.TimeoutExpired(name, timeout)
                if on_chunk is not None:
                    assert process.stdin is not None
                    process.stdin.close()
                process.wait(timeout=max(0, deadline - time.monotonic()) if deadline is not None else None)
            except subprocess.TimeoutExpired:
                timed_out = True
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait()
                record = {"name": name, "command": recorded_command, "sudo": sudo,
                          "exit_status": process.returncode, "timed_out": timed_out,
                          "output": f"{name}.log"}
                if answers is not None:
                    record["answers"] = answers
                self.command_results.append(record)
                atomic_file.write_text(self.machine.artifacts / "commands.json",
                                       json.dumps(self.command_results, indent=2) + "\n")
        if timed_out:
            assert timeout is not None
            suffix = timeout_detail() if timeout_detail is not None else ""
            raise Failure(f"{name} did not finish within {timeout / 3600:.1f} hours{suffix}")
        if process.returncode != 0:
            raise CommandFailure(f"{name} failed with status {process.returncode}; "
                                 f"see {self.machine.artifacts / (name + '.log')}", process.returncode)

    def run(self, name: str, command: str, *, sudo: bool = False, stdin: bytes | None = None,
            timeout: float | None = STEP_SECONDS) -> None:
        remote = f"sudo -S -p '' sh -c {shlex.quote(command)}" if sudo else command
        payload = PASSWORD.encode() + b"\n" + (stdin or b"") if sudo else stdin
        self._stream(name, remote, command, sudo=sudo, timeout=timeout, stdin=payload)

    def answer(self, name: str, command: str, prompts: Sequence[tuple[bytes, bytes]],
               timeout: float = STEP_SECONDS, *, confirmations=()) -> None:
        pending = list(prompts)
        allowed = {marker: [reply, count] for marker, reply, count in confirmations}
        seen = b""
        answers: list[dict] = []

        def handle_chunk(chunk: bytes, stdin_stream) -> None:
            nonlocal seen
            seen = (seen + chunk)[-4096:]
            reply = prompt_response(seen, pending, allowed)
            if reply is not None:
                tail = terminal_text(seen).replace(b"\r", b"\n").split(b"\n")[-1].strip()
                answers.append({"prompt": tail.decode(errors="replace"), "bytes": len(reply)})
                stdin_stream.write(reply)
                stdin_stream.flush()
                seen = b""

        self._stream(name, command, command, sudo=command.startswith("sudo "), timeout=timeout,
                     terminal=True, on_chunk=handle_chunk, answers=answers,
                     timeout_detail=lambda: f"; last guest output (unknown prompts receive no answer): {seen.decode(errors='replace')[-1000:]}")

    def power_off(self) -> None:
        """Ask the guest to power off. The connection ends with the machine,
        so how it ends says nothing; the machine's exit is the answer."""

        with suppress(subprocess.TimeoutExpired):
            subprocess.run(self.argv("sudo -S -p '' systemctl poweroff"), input=PASSWORD.encode() + b"\n",
                           capture_output=True, timeout=60)

    def wait_for_ssh(self, seconds: float, *, first_boot: bool = False) -> None:
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            ready = self.machine.check_serial_failure()
            if not self.machine.running():
                raise Failure(f"the machine stopped before it answered SSH; see {self.machine.artifacts}")
            if self.machine.ssh_forward_is_own():
                with suppress(subprocess.TimeoutExpired):
                    if subprocess.run(self.argv("true"), capture_output=True, timeout=30).returncode == 0:
                        # ssh.service can start during package installation. Cache only
                        # after the setup script has also completed and disabled itself.
                        if not first_boot or ready:
                            self.require_sshd_refuses_passwords()
                            return
            # sleep: exempt a guest's SSH server announces nothing to the host until it answers, so the attempt is repeated after a pause
            time.sleep(5)
        self.machine.screenshot("no-ssh")
        tasks = self.machine.keep_task_states("no-ssh-tasks")
        raise Failure(f"the machine did not finish SSH setup within {seconds / 60:.0f} minutes; "
                      f"see {self.machine.serial_log}" + (f" and, for what each task waited for, {tasks}" if tasks
                      else "; its kernel did not say what its tasks waited for"))

    def require_sshd_refuses_passwords(self) -> None:
        """Refuse a booted machine whose sshd would take a password: its SSH is forwarded to a port on the host's
        loopback, and the test account's password is published here. sshd itself (`sshd -T`) says what it
        applies, so a drop-in its main configuration never reads, or an earlier file overrides, is seen."""

        effective = self.privileged_output('"$(command -v sshd || echo /usr/sbin/sshd)" -T')
        if not guest_profiles.sshd_refuses_passwords(effective):
            observed = sorted(line.strip().lower() for line in effective.splitlines()
                              if line.lower().startswith(("passwordauthentication ", "kbdinteractiveauthentication ")))
            raise Failure(f"the machine's sshd does not refuse password logins (its effective settings are "
                          f"{observed!r}); its recipe must write {guest_profiles.SSHD_LOGIN_DROP_IN} before sshd "
                          "first starts, and its base image must be rebuilt")

    def wait_for_desktop(self, seconds: float) -> str:

        deadline = time.monotonic() + seconds
        script = ("for id in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
                  "loginctl show-session \"$id\" -p Name -p Type -p Active -p VTNr | tr '\\n' ' '; echo; done")
        while time.monotonic() < deadline:
            for line in self.output(script).splitlines():
                fields = dict(part.split("=", 1) for part in line.split() if "=" in part)
                if (fields.get("Name") == ACCOUNT and fields.get("Type") in ("x11", "wayland")
                        and fields.get("Active") == "yes"):
                    return line.strip()
            # sleep: exempt the guest's login sessions are only seen by asking over SSH, which announces nothing, so the question is repeated after a pause
            time.sleep(5)
        self.machine.screenshot("no-desktop")
        raise Failure(f"no graphical session for {ACCOUNT} became active within {seconds / 60:.0f} minutes")




def artifacts_for(command: str, requested: Path | None = None) -> Path:
    return execution.artifacts_for(ROOT, command, requested)


def installer_payloads(profile, public_key: bytes, disk_gib: int) -> dict[str, bytes]:
    if profile.installer == "ubiquity":
        return {"seeddesk.seed": answers(public_key).encode()}
    if profile.installer == "archinstall":
        import arch_install
        return arch_install.payloads(public_key, disk_gib, profile.installer_audio)
    if profile.installer == "subiquity":
        import ubuntu_install
        return ubuntu_install.payloads(public_key, profile.installer_source)
    if profile.installer == "anaconda":
        import fedora_install
        return fedora_install.payloads(public_key)
    raise Failure(f"unsupported installer {profile.installer}")


def installer_boot_arguments(profile, boot: Path, files: dict[str, bytes], port: int) -> list[str]:
    if profile.installer == "ubiquity":
        return installer_arguments((boot / "grub.cfg").read_text(), port)
    if profile.installer == "archinstall":
        import arch_install
        files["arch-install.sh"] = arch_install.installer_script(files, port)
        return ["archisobasedir=arch", f"archisolabel={arch_install.ISO_LABEL}",
                f"script=http://{HOST_FROM_GUEST}:{port}/arch-install.sh", "console=ttyS0,115200", "console=tty0"]
    if profile.installer == "subiquity":
        import ubuntu_install
        return ubuntu_install.boot_arguments(port, (boot / "install-sources.yaml").read_text(), profile.installer_source)
    if profile.installer == "anaconda":
        import fedora_install
        try:
            return fedora_install.boot_arguments(port, (boot / "grub.cfg").read_text())
        except ValueError as error:
            raise Failure(str(error)) from error
    raise Failure(f"unsupported installer {profile.installer}")


def base(arguments: argparse.Namespace) -> int:
    profile = guest_profiles.selected(arguments)
    cache: Path = arguments.cache
    require_host(cache, 40, profile)
    target = cache / profile.base_name
    sealed_vars = target.with_suffix(target.suffix + ".vars.fd")
    if target.exists() and not arguments.rebuild:
        if profile.uefi and not sealed_vars.is_file():
            raise Failure("the installed image has no UEFI variable store; run base --rebuild")
        description = profile.install_description
        log(f"{target} already exists; pass --rebuild to install {description} into it again.")
        return 0
    artifacts = getattr(arguments, "artifact_directory", None) or artifacts_for(profile.artifact_prefix + "base")
    with execution.cache_lock(cache, "iso-and-key"):
        iso = ensure_iso(cache, arguments.iso, profile)
        key = ensure_key(cache)
    boot = Path(tempfile.mkdtemp(prefix="seeddesk-fresh-boot-",
                                  dir=getattr(arguments, "working_directory", None) or artifacts))
    building = cache / (profile.base_name + ".building")
    variables = building.with_suffix(building.suffix + ".vars.fd")
    try:
        extract(iso, boot, profile.boot_members)
        building.unlink(missing_ok=True)
        variables.unlink(missing_ok=True)
        subprocess.run([host_tool("qemu-img"), "create", "-q", "-f", "qcow2", os.fspath(building), f"{arguments.disk_gib}G"],
                       check=True)
        firmware = uefi_drives(variables) if profile.uefi else []
        files = installer_payloads(profile, key.with_suffix(".pub").read_bytes(), arguments.disk_gib)
        with serving(files) as port:
            command_line = installer_boot_arguments(profile, boot, files, port)
            for name, content in files.items():
                atomic_file.write_bytes(artifacts / name, content)
            installer = Machine(building, artifacts, BASE_MEMORY_MIB, min(4, os.cpu_count() or 2), arguments.display,
                                serial_name="installer-serial.log", ready_marker=INSTALLER_READY, firmware=firmware,
                                task_states=False, extra=[
                "-kernel", os.fspath(boot / profile.boot_kernel), "-initrd", os.fspath(boot / profile.boot_initrd),
                "-append", " ".join(command_line),
                "-drive", f"file={iso},media=cdrom,readonly=on",
            ])
            description = profile.install_description
            log(f"Installing {description} unattended; a screenshot a minute is kept in " + os.fspath(artifacts))
            try:
                installer.start()
                installer.wait_until_off(INSTALL_SECONDS, screens="install")
            finally:
                installer.stop()
        if not installer.check_serial_failure():
            raise Failure(profile.missing_setup_message.format(serial_log=installer.serial_log))
        log(profile.first_boot_message)
        first = Machine(building, artifacts, BASE_MEMORY_MIB, min(4, os.cpu_count() or 2), arguments.display,
                        serial_name="first-boot-serial.log", firmware=firmware)
        try:
            first.start()
            guest = Guest(first, key)
            guest.wait_for_ssh(FIRST_BOOT_SECONDS, first_boot=profile.wait_first_boot_marker)
            session = guest.wait_for_desktop(BOOT_SECONDS)
            for name, command, sudo in profile.base_checks:
                guest.run(name, command, sudo=sudo)
            first.screenshot("installed-desktop")
            record = {
                "iso": profile.iso_name, "iso_sha256": profile.iso_sha256, "created": datetime.datetime.now().isoformat(),
                "os_release": guest.output("cat /etc/os-release"),
                "packages": guest.output(profile.package_inventory).splitlines(),
                "session": session,
            }
            if profile.record_recipe:
                record.update(profile=profile.name, medium_date=profile.medium_date, package_snapshot=profile.package_snapshot,
                              installer_audio=profile.installer_audio)
            guest.power_off()
            first.wait_until_off(300)
        finally:
            first.stop()
        building.chmod(0o444)
        if profile.uefi:
            variables.chmod(0o444)
            variables.rename(sealed_vars)
        building.rename(target)
        atomic_file.write_text(cache / (profile.base_name + ".json"), json.dumps(record, indent=2) + "\n")
        log(f"Installed {profile.description} into {target}.")
        if profile.record_recipe:
            log(f"Base artifacts: {artifacts}")
        return 0
    except BaseException:
        if building.exists():
            advice = disk_inspection(building)
            atomic_file.write_text(artifacts / "disk-inspection.txt", advice + "\n")
            log(advice)
        log(f"Base artifacts: {artifacts}")
        raise
    finally:
        shutil.rmtree(boot, ignore_errors=True)


def disk_inspection(building: Path) -> str:
    return (f"Kept the failed base disk: {building}\n"
            "The next base run replaces it. After QEMU has stopped, inspect it read-only\n"
            "using an unused NBD device (nbd0 below is only an example):\n"
            "sudo modprobe nbd max_part=8\n"
            f"sudo qemu-nbd --read-only --connect=/dev/nbd0 {shlex.quote(os.fspath(building))}\n"
            "sudo udevadm settle\n"
            "lsblk -f /dev/nbd0  # choose the ext4 root partition below\n"
            "sudo mkdir -p /mnt/mintcheck\n"
            "sudo mount -o ro,noload /dev/nbd0pN /mnt/mintcheck\n"
            "# Read /mnt/mintcheck/var/log/installer and /var/log/journal.\n"
            "sudo umount /mnt/mintcheck\n"
            "sudo qemu-nbd --disconnect /dev/nbd0")


@dataclass
class Step:
    name: str
    seconds: float = 0.0
    outcome: str = "not run"
    branch: str | None = None


# A footprint run that also checks the desktop goes on twice from the disk its guest left when it shut down after the
# stop: these names mark the steps and results of each.
FOOTPRINT_BRANCH = "footprint"
DESKTOP_CHECKS_BRANCH = "desktop-checks"


@dataclass
class DiskBranch:
    disk: Path
    firmware: list[str] = field(default_factory=list)
    forked: bool = False
    outcome: str = "not run"
    error: str | None = None
    commands: list[dict] | None = None
    artifacts: str | None = None
    extra: tuple[str, ...] = ()


def fork_disk(overlay: Path, branches: dict[str, DiskBranch], profile) -> None:
    """Start every branch from the closed `overlay`, each with its own copy of the firmware variables. The caller's
    guest has shut itself down and its QEMU has exited; nothing may write to `overlay` from here on."""
    for branch in branches.values():
        branch.firmware = guest_harness.create_overlay(sys.modules[__name__], overlay, branch.disk, profile)
    for branch in branches.values():
        branch.forked = True


class FootprintRecorder:
    """Save named guest snapshots and diffs using this host tool's collector independently of the
    guest's installed revision, so older revisions can also be measured.
    """

    def __init__(self, guest: Guest, comparison_labels: tuple[str, ...] = ("after-uninstall", "after-uninstall-reboot"),
                 profile=guest_profiles.MINT):
        self.guest = guest
        self.profile = profile
        self.directory = guest.machine.artifacts / "footprint"
        self.directory.mkdir()
        self.guest_directory = "/var/tmp/seeddesk-fresh-footprint"
        self.baseline: dict | None = None
        # Stock snapshots until the baseline exists; afterwards only what differs from it.
        self.stock: list[dict] = []
        self.variation: list[dict] = []
        self.latest: dict | None = None
        self.records: list[dict] = []
        self.provider_checks: list[dict] = []
        self.uninstall_results: list[dict] = []
        self.installation_results: list[dict] = []
        self.dependency_transaction: dict | None = None
        self.probe_before: dict | None = None
        # Directories the run's dependencies and probe packages owned or held
        # paths in, and those packages: rpm may leave them behind on removal.
        self.dependency_directories: set[str] = set()
        self.dependency_packages: set[str] = set()
        self.apparmor_disable_purgers: set[str] = set()
        self.installed_info_files: set[str] = set()
        self.probe_transaction: dict | None = None
        self.installer_group_records: list[dict] = []
        self.comparison_labels = comparison_labels
        # Boots in which SeedDesk's desktop ran: what the kernel logs there may be its doing.
        self.desktop_boots: set[str] = set()

    @property
    def complete(self) -> bool:
        return bool(self.records) and all(record["complete"] for record in self.records)

    def prepare(self) -> None:
        sources = [ROOT / "tools/fresh-install" / name for name in ("footprint.py", "footprint_collect.py", "stock_settle.py", "runtime_probe.py")]
        sources.extend([ROOT / "scripts/atomic_file.py", ROOT / "tools/fresh-install/orphan_cleanup.py",
                        ROOT / "scripts/wait_until.py", ROOT / "scripts/process_scope.py"])
        _upload_guest_files(self.guest, "footprint-tools", self.guest_directory, sources)

    def probe_packages(self) -> frozenset[str]:
        before = (self.probe_before or {}).get("packages") or {}
        installed = (self.probe_transaction or {}).get("packages") or {}
        return frozenset(name for name, record in installed.items() if record.get("state") == "installed"
                         and before.get(name, {}).get("state") != "installed")

    def requested_harness_packages(self) -> list[str]:
        if self.probe_transaction is not None:
            return sorted(self.probe_packages())
        record_path = self.directory.parent / "probe-prerequisites.json"
        if not record_path.is_file():
            return []
        try:
            added = json.loads(record_path.read_text()).get("added", [])
        except (OSError, ValueError):
            return []
        return sorted(name for name in added if isinstance(name, str) and name)

    def write_diff(self, before: dict, after: dict) -> str:
        name = f"{before['label']}--{after['label']}"
        diff = footprint.compare(before, after)
        atomic_file.write_text(self.directory / f"{name}.json", json.dumps(diff, indent=2) + "\n")
        atomic_file.write_text(self.directory / f"{name}.txt", footprint.render(diff))
        return name

    def capture(self, label: str) -> None:
        filename = f"{len(self.records):02d}-{label}.json.gz"
        remote = self.guest_directory + "/" + filename
        stock = label in footprint.STOCK_LABELS
        if stock or label == footprint.BASELINE_LABEL:
            settle_command = ["python3", "-B", self.guest_directory + "/stock_settle.py",
                              "--locks", json.dumps(self.profile.stock_package_locks),
                              "--seconds", str(STEP_SECONDS - BOOT_SECONDS)]
            if self.profile.stock_snap_socket:
                settle_command.extend(["--snap-socket", self.profile.stock_snap_socket])
            self.guest.run("stock-package-settle" + ("-" + label if stock else ""), shlex.join(settle_command), sudo=True,
                           timeout=STEP_SECONDS)
        command = ["python3", "-B", self.guest_directory + "/footprint_collect.py",
                   "--label", label, "--output", remote, "--guest-profile", self.profile.name,
                   "--package-backend", self.profile.package_backend]
        if label in footprint.INSTALL_LABELS:
            for name in self.requested_harness_packages():
                command.extend(["--harness-package", name])
        if self.records:
            command.extend(["--previous", self.guest_directory + "/" + self.records[-1]["snapshot"]])
        self.guest.run(f"footprint-{label}", shlex.join(command), sudo=True)
        downloaded = subprocess.run(self.guest.argv(f"cat {shlex.quote(remote)}"),
                                    capture_output=True, timeout=BOOT_SECONDS)
        if downloaded.returncode:
            raise Failure(f"could not retrieve the {label} footprint: {downloaded.stderr.decode(errors='replace')}")
        atomic_file.write_bytes(self.directory / filename, downloaded.stdout)
        snapshot = json.loads(gzip.decompress(downloaded.stdout))
        if label == "running":
            self.desktop_boots.add(snapshot["boot_id"])
        snapshot["seeddesk_ran"] = snapshot["boot_id"] in self.desktop_boots
        if stock or label == footprint.BASELINE_LABEL:
            traces = footprint.seeddesk_traces(snapshot)
            if traces:
                raise Failure(f"the {label} snapshot must show the stock system, but names SeedDesk: {', '.join(traces[:20])}")
        proof = snapshot.get("installation_provenance") or {}
        if label == "after-dependencies":
            self.dependency_transaction = {"packages": snapshot["packages"], "apt_auto": snapshot.get("apt_auto", {}),
                                           "claimed_packages": proof.get("packages", [])}
        if label == "after-probe-prerequisites":
            self.probe_before = probe_packages.package_snapshot(self.latest or {})
            self.probe_transaction = probe_packages.package_snapshot(snapshot)
        if proof.get("group_records"):
            self.installer_group_records = proof["group_records"]
        if label in footprint.INSTALL_LABELS:
            owned = [path for path, owner in proof.get("owners", {}).items() if owner]
            self.apparmor_disable_purgers.update(proof.get("apparmor_disable_purgers", []))
            baseline_files = (self.baseline or {}).get("files") or {}
            for owner_map in (proof.get("owners", {}), proof.get("harness_owners", {})):
                for path in owner_map:
                    if path.startswith("/usr/share/info/") and path not in footprint.INFO_INDEX and path not in baseline_files:
                        self.installed_info_files.add(path)
            if label == "after-probe-prerequisites":
                probe = self.probe_packages()
                self.dependency_packages |= probe
                owned += [path for path, owner in snapshot.get("package_owners", {}).items()
                          if owner.get("package") in probe]
                owned += [path for path, owner in proof.get("harness_owners", {}).items() if owner]
            self.dependency_packages |= set(proof.get("packages", []))
            for path in owned:
                if snapshot["files"].get(path, {}).get("type") == "directory":
                    self.dependency_directories.add(path)
                while (path := path.rsplit("/", 1)[0]):
                    self.dependency_directories.add(path)
        diffs = []
        if self.latest is not None:
            diffs.append(self.write_diff(self.latest, snapshot))
            if self.baseline is not None and self.latest is not self.baseline:
                diffs.append(self.write_diff(self.baseline, snapshot))
        if stock:
            self.stock.append(snapshot)
        elif self.baseline is None:
            self.baseline = snapshot
            self.variation = footprint.stock_variation(snapshot, self.stock)
            self.stock = []
        provider_errors = footprint.crash_provider_errors(self.baseline or snapshot, snapshot)
        self.provider_checks.append(provider_check := {"errors": provider_errors, "verdict": "failed" if provider_errors else "passed"})
        if provider_errors:
            for error in provider_errors:
                log("Crash-handler footprint: " + error)
        atomic_file.write_text(self.directory / f"{label}-crash-handler.json", json.dumps(provider_check, indent=2) + "\n")
        self.latest = snapshot
        self.records.append({"label": label, "snapshot": filename,
                             "complete": snapshot.get("complete") is True and not snapshot.get("errors"), "diffs": diffs, "crash_handler": provider_check})
        if label in footprint.INSTALL_LABELS and self.comparison_labels == footprint.UNINSTALL_LABELS:
            result = footprint.classify_install(self.baseline, snapshot, self.probe_packages(), self.variation)
            atomic_file.write_text(self.directory / f"{label}-installation.json", json.dumps(result, indent=2) + "\n")
            self.installation_results.append(compact_comparison(result, f"{label}-installation.json"))
            atomic_file.write_text(self.directory / f"{label}-installation.txt", footprint.render_uninstall(result))
            log(f"Installation comparison {label}: {result['verdict']}; {len(result['unexpected'])} unexplained differences, "
                f"{result['measured']['count']} explained by measured stock variation.")
        if label in self.comparison_labels:
            assert self.baseline is not None
            diff = footprint.compare(self.baseline, snapshot)
            diff["expectation_context"]["dependency_leftovers"] = footprint.dependency_leftovers(
                self.baseline, snapshot, self.dependency_directories, self.dependency_packages)
            diff["expectation_context"]["apparmor_disable_purgers"] = sorted(
                name for name in self.apparmor_disable_purgers
                if self.baseline["packages"].get(name, {}).get("state") != "installed"
                and snapshot["packages"].get(name, {}).get("state") != "installed")
            diff["expectation_context"]["removed_installed_info_files"] = sorted(
                path for path in self.installed_info_files if path not in snapshot["files"])
            result = footprint.apply_measurement(footprint.classify_uninstall(diff), self.variation, snapshot)
            if label in footprint.UNINSTALL_LABELS:
                result["residue_causes"] = footprint.uninstall_residue_causes(
                    self.baseline, self.dependency_transaction, self.installer_group_records, snapshot, result["unexpected"])
            atomic_file.write_text(self.directory / f"{label}-verdict.json", json.dumps(result, indent=2) + "\n")
            self.uninstall_results.append(compact_comparison(result, f"{label}-verdict.json"))
            atomic_file.write_text(self.directory / f"{label}-verdict.txt", footprint.render_uninstall(result))
            log(f"Footprint comparison {label}: {result['verdict']}; "
                f"{len(result['unexpected'])} unexpected differences, {len(result['expected'])} expected differences, "
                f"{result['measured']['count']} of them measured stock variation.")
            for entry in result["unexpected"]:
                log("Unexpected: " + json.dumps(entry, sort_keys=True))
        atomic_file.write_text(self.directory / "index.json", json.dumps({
            "schema": footprint.SCHEMA_VERSION, "snapshots": self.records,
            "complete": self.complete, "comparisons": self.uninstall_results,
            "installation": self.installation_results,
            "uninstall": self.uninstall_results if "after-uninstall" in self.comparison_labels else None,
        }, indent=2) + "\n")
        if not snapshot["complete"]:
            log(f"Footprint {label} has {len(snapshot['errors'])} read failures; diffs explicitly mark incomplete coverage.")
        log(f"Footprint {label}: {self.directory / filename}")


def compact_comparison(result: dict, details: str) -> dict:
    """Keep only a comparison's verdict, findings, `expected_count`, and `details`; `expected` and
    `provenance` (tens of thousands of rows on rpm guests) stay in their own file because
    re-serializing them outgrew memory.
    """
    kept = {key: value for key, value in result.items() if key not in ("expected", "provenance")}
    return {**kept, "expected_count": len(result["expected"]), "details": details}


def uninstall_stages(guest: Guest, footprints: FootprintRecorder, step, reboot, profile=guest_profiles.MINT) -> None:
    controller = installed_root_controller(guest)
    account_mode = controller == runtime_probe.MAINTENANCE_CONTROLLER
    unit = "seeddesk-login@seedtest.service" if account_mode else "seeddesk.service"
    # A reboot can restart an enabled service; ensure the refusal boundary is
    # satisfied even after the required after-stop reboot.
    step("stop before uninstall", lambda: guest.run("stop-before-uninstall",
         f"if systemctl is-active --quiet {unit}; then {controller} stop; fi", sudo=True))
    try:
        step("system uninstall", lambda: guest.run("uninstall", f"{controller} uninstall --purge --yes", sudo=True))
    except CommandFailure as error:
        if error.exit_status == 1:
            # Preserve the partially changed machine before any further purge.
            # The original failed command still fails the overall run.
            step("footprint after partial uninstall", lambda: footprints.capture("after-uninstall"))
        raise
    if account_mode:
        # Preserve what the product removed before a separate user purge can
        # remove account runtime residue that the product left behind.
        step("footprint after system uninstall before user purge",
             lambda: footprints.capture("after-system-uninstall"))
    step("user purge", lambda: guest.run("user-purge", "cd SeedDesk && python3 scripts/user_footprint.py purge --yes --include-settings"))
    def clean_probes():
        try:
            probe_packages.cleanup(guest, profile, footprints.baseline or {},
                                   footprints.probe_before or {}, footprints.probe_transaction or {})
        except (KeyError, OSError, ValueError) as error:
            raise Failure("probe prerequisite cleanup failed: " + str(error)) from error
    step("probe prerequisite cleanup", clean_probes)
    # Observe native package proposals without changing the stock package set
    # or hiding residue that the product uninstaller left behind.
    for title, name, command in profile.package_review_steps:
        step(title, lambda name=name, command=command: guest.run(name, command, sudo=True))
    if profile.orphan_review:
        installed = next(record["snapshot"] for record in footprints.records
                         if record["label"] == "after-probe-prerequisites")
        baseline = next(record["snapshot"] for record in footprints.records if record["label"] == footprint.BASELINE_LABEL)
        step("native orphan review", lambda: guest.run("package-orphans", shlex.join([
            "python3", "-B", footprints.guest_directory + "/orphan_cleanup.py",
            "--baseline", footprints.guest_directory + "/" + baseline,
            "--installed", footprints.guest_directory + "/" + installed]), sudo=True))
    step("footprint after uninstall", lambda: footprints.capture("after-uninstall"))
    step("reboot after uninstall", lambda: reboot("after-uninstall-reboot"))
    step("footprint after uninstall reboot", lambda: footprints.capture("after-uninstall-reboot"))


def installed_root_controller(guest: Guest) -> str:
    try:
        return runtime_probe.root_controller(guest.output(runtime_probe.ROOT_MODE_QUERY).strip())
    except ValueError as error:
        raise Failure(str(error)) from error


def root_controller_absent(guest: Guest, controller: str) -> bool:
    return guest.privileged_output(f"if test ! -e {controller} && test ! -L {controller}; "
                                   "then echo absent; else echo present; fi").strip() == "absent"


def _upload_guest_files(guest: Guest, step_name: str, remote_dir: str, sources: Sequence[Path]) -> None:
    guest.run(step_name, f"mkdir -p {shlex.quote(remote_dir)}")
    for source in sources:
        target = f"{remote_dir}/{source.name}"
        guest.run(step_name, f'f={shlex.quote(target)}; cat > "$f.new" && mv -- "$f.new" "$f"',
                  stdin=source.read_bytes())


def _probe_missing_root_operation(guest: Guest, step, refusals: list[dict], title: str,
                                  log_name: str, operation: str, controller: str | None = None) -> bool:
    verified_absent = controller is not None
    if controller is None:
        controller = installed_root_controller(guest)
    command = f"{controller} {operation}"
    try:
        step(title, lambda: guest.run(log_name, command, sudo=True))
        return False
    except CommandFailure as error:
        if error.exit_status != 127 or (not verified_absent and (
                controller != runtime_probe.MAINTENANCE_CONTROLLER or not root_controller_absent(guest, controller))):
            raise
        refusals.append({"operation": operation, "command": "sudo " + command,
                         "exit_status": error.exit_status, "log": log_name + ".log",
                         "reason": "The documented root controller is absent on this account installation."})
        return True


def stop_for_footprint(guest: Guest, step, refusals: list[dict]) -> bool:
    if not _probe_missing_root_operation(guest, step, refusals, "stop SeedDesk", "stop", "stop"):
        return False
    step("stopped through the login unit; documented stop unavailable in account mode",
         lambda: guest.run("stop-login-unit", "systemctl stop seeddesk-login@seedtest.service", sudo=True))
    return True


def unavailable_uninstall_probe(guest: Guest, step, refusals: list[dict]) -> None:
    _probe_missing_root_operation(guest, step, refusals, "documented uninstall dry-run",
                                  "uninstall-dry-run", "uninstall --dry-run")


def capture_missing_root_operations(guest: Guest, step, refusals: list[dict]) -> None:
    """Retain refusals even when an account launch failed its display checks."""
    controller = installed_root_controller(guest)
    if controller != runtime_probe.MAINTENANCE_CONTROLLER or not root_controller_absent(guest, controller):
        return
    if not any(row["operation"] == "stop" for row in refusals):
        _probe_missing_root_operation(guest, step, refusals, "documented stop refusal", "stop", "stop", controller)
    if not any(row["operation"] == "uninstall --dry-run" for row in refusals):
        unavailable_uninstall_probe(guest, step, refusals)


def measurement_verdict(footprints: FootprintRecorder | None, uninstall: bool, expected_comparisons: int = 2) -> str:
    if footprints is not None and not footprints.complete:
        return "incomplete"
    if footprints is not None and any(result["verdict"] == "failed" for result in getattr(footprints, "provider_checks", [])):
        return "failed"
    if footprints is not None and any(result.get("available") is True and result.get("verdict") == "failed"
                                      for result in footprints.installation_results):
        return "failed"
    if uninstall and (footprints is None or len(footprints.uninstall_results) != expected_comparisons
                      or any(result["verdict"] != "passed" for result in footprints.uninstall_results)):
        return "failed"
    return "passed"


def reboot_guest(guest: Guest, label: str, *, desktop: bool = True, powered_off=None) -> None:
    """Reboot the guest. `powered_off` runs between its own shutdown and the next start, with its disk closed."""
    # -no-reboot exits QEMU. Do not accept SSH from the previous boot.
    machine = guest.machine
    with suppress(subprocess.TimeoutExpired):
        subprocess.run(guest.argv("sudo -S -p '' systemctl reboot"), input=PASSWORD.encode() + b"\n",
                       capture_output=True, timeout=60)
    machine.wait_until_off(BOOT_SECONDS)
    machine.stop()
    artifacts = machine.artifacts
    (artifacts / "serial.log").rename(artifacts / f"serial-before-{label}.log")
    if powered_off is not None:
        powered_off()
    machine.start()
    guest.wait_for_ssh(BOOT_SECONDS)
    if desktop:
        guest.wait_for_desktop(BOOT_SECONDS)
    machine.screenshot(label)


# The README's "reboot here if the script ends by asking you to". Both the
# current wording and the one older revisions print, since --revision can
# install either.
DEPENDENCY_REBOOT_REQUESTS = ("Reboot now, then start SeedDesk", "Reboot before starting the updated SeedDesk")


def dependencies_request_reboot(log: Path) -> bool:
    try:
        text = log.read_text(errors="replace")
    except FileNotFoundError:
        return False
    return any(request in text for request in DEPENDENCY_REBOOT_REQUESTS)


def terminal_text(data: bytes) -> bytes:
    """Strip complete CSI/OSC terminal controls while preserving line boundaries; OSC includes
    sudo's systemd session markers (BEL- or ST-terminated) which are metadata, not output.
    """
    return re.sub(rb"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])", b"", data)


def prompt_response(seen: bytes, pending: list, confirmations: dict) -> bytes | None:
    # Parse terminal text, not its colour controls. Keep the original bytes in
    # the step log. A marker must end the current line, never match an earlier
    # question or a substring of an unrelated decision.
    plain = terminal_text(seen)
    # A real prompt leaves the cursor on its unfinished line. Retain an empty
    # tail after a newline so ordinary completed output cannot ask a question.
    lines = plain.replace(b"\r", b"\n").split(b"\n")
    tail = lines[-1].strip() if lines else b""
    if pending and tail.endswith(pending[0][0].strip()):
        return pending.pop(0)[1]
    for marker, allowance in confirmations.items():
        if tail == marker.strip():
            reply, remaining = allowance
            if remaining <= 0:
                raise Failure("the guest asked for more package confirmations than its profile declares: "
                              + tail.decode(errors="replace"))
            allowance[1] -= 1
            return reply
    # A chunk may end in the middle of a declared prompt.
    expected = ([pending[0][0].strip()] if pending else []) + list(confirmations)
    if tail and any(marker.startswith(tail) for marker in expected):
        return None
    if (re.search(rb"\[[yYnN]/[yYnN]\]\s*$", tail)
            or re.search(rb"\bEnter\b.*:\s*$", tail)
            or tail.endswith(b"?")):
        raise Failure("the guest asked an unexpected question: " + tail.decode(errors="replace"))
    return None


def install_dependencies(guest: Guest, profile) -> None:
    command = profile.dependency_command + " --replace-crash-handler"
    if not profile.dependency_confirmations:
        guest.run("install-host-dependencies", command, sudo=True)
        return
    marker = "SeedDesk fresh-install sudo password: "
    guest.answer("install-host-dependencies", f"sudo -kS -p {shlex.quote(marker)} sh -c {shlex.quote(command)}",
                 [(marker.encode(), PASSWORD.encode() + b"\n")], confirmations=profile.dependency_confirmations)


def launch_from_prompt(guest: Guest, launch: str, step, reboot, profile=guest_profiles.MINT, *, installed=None) -> None:
    step(f"install from sudo make {launch} prompt", lambda: guest.answer(
        "install-from-prompt", f"cd SeedDesk && sudo -kS -p 'SeedDesk fresh-install sudo password: ' make {launch} REPLACE_CRASH_HANDLER=1",
        [(b"SeedDesk fresh-install sudo password: ", PASSWORD.encode() + b"\n"),
         (b"Install SeedDesk's package claims and any missing requirements now? [Y/n]", b"y\n")],
        confirmations=profile.dependency_confirmations))

    def stopped_for_reboot() -> None:
        text = (guest.machine.artifacts / "install-from-prompt.log").read_text(errors="replace")
        expected = (
            "Requirements were installed successfully. SeedDesk has not started.",
            "The new group memberships take effect only after a reboot or a new login.",
            f"Reboot now so every login and user service acquires them, then run sudo make {launch}.",
        )
        if not all(message in text for message in expected):
            raise Failure("the installation offer did not stop with the expected reboot instruction; "
                          "see install-from-prompt.log")

    step("launch stopped for reboot", stopped_for_reboot)
    if installed is not None:
        installed()
    step("reboot after dependencies", lambda: reboot("dependencies-reboot"))
    step(f"sudo make {launch}", lambda: guest.run("launch", profile.launch_command.format(launch=launch), sudo=True))


def stock_holds_command(action: str, holds: guest_profiles.StockHolds) -> str:
    program = (ROOT / "tools/fresh-install/stock_holds.py").read_text()
    assert "\nSEEDDESK_HOLDS\n" not in program
    return f"python3 -B - {action} {shlex.quote(json.dumps(asdict(holds)))} <<'SEEDDESK_HOLDS'\n{program}SEEDDESK_HOLDS\n"


def prepare_stock(guest: Guest, step, reboot, profile=guest_profiles.MINT, *, holds: dict | None = None) -> None:
    """Prepare the overlay through the guest's manager, never the host's.

    With `holds`, stop the stock system's own scheduled jobs (`profile.stock_holds`), prove it after the reboot and
    record there what was held and what may still run.
    """
    for title, log_name, command in profile.stock_steps:
        step(title, lambda name=log_name, cmd=command: guest.run(name, cmd, sudo=True))
    if holds is not None:
        holds.update(verified=False, **{group: [{key: job[key] for key in ("name", "manager", "reason")} for job in jobs]
                                        for group, jobs in asdict(profile.stock_holds).items()})
        step("hold the stock system's scheduled jobs",
             lambda: guest.run("stock-holds", stock_holds_command("apply", profile.stock_holds), sudo=True))
    step("reboot updated stock", lambda: reboot("updated-stock"))
    if holds is not None:
        def prove() -> None:
            guest.run("stock-holds-check", stock_holds_command("verify", profile.stock_holds), sudo=True)
            holds.update(json.loads((guest.machine.artifacts / "stock-holds-check.log").read_text().splitlines()[-1]), verified=True)
        step("the stock system stands still", prove)


def stock_session_command(tools: str, first_writes: tuple[str, ...]) -> str:
    """Let a stock session finish starting, then give it the time and the first writes its measurement needs."""
    user = ("runuser --user seedtest -- env XDG_RUNTIME_DIR=/run/user/$(id -u seedtest) "
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u seedtest)/bus ")
    # A degraded manager has finished starting too, and a first write may stay away: the snapshot shows both.
    return "; ".join([
        f"timeout {BOOT_SECONDS} systemctl --system is-system-running --wait || true",
        f"timeout {BOOT_SECONDS} {user}systemctl --user is-system-running --wait || true",
        f"sleep {STOCK_SESSION_SECONDS}",
        *(f"python3 -B {tools}/wait_until.py --exists {shlex.quote('/home/seedtest/' + path)} --timeout {STOCK_FIRST_WRITE_SECONDS} || true"
          for path in first_writes)])


def stock_sessions(guest: Guest, footprints: FootprintRecorder, step, reboot, profile=guest_profiles.MINT) -> dict:
    """
    Measure the stock guest in three desktop sessions, each in its own boot, before SeedDesk touches it. The last
    snapshot is the baseline; what the others showed differently is the guest's measured stock variation.
    """
    step("footprint stock session 1", lambda: footprints.capture(footprint.STOCK_LABELS[0]))
    labels = (*footprint.STOCK_LABELS[1:], footprint.BASELINE_LABEL)
    for number, label in enumerate(labels, 2):
        last = label == footprint.BASELINE_LABEL
        step(f"reboot stock session {number}", lambda number=number: reboot(f"stock-session-{number}"))
        step(f"stock session {number} settles", lambda number=number, last=last: guest.run(
            f"stock-session-{number}-settle",
            stock_session_command(footprints.guest_directory, profile.stock_first_writes if last else ()), sudo=True))
        step("footprint before dependencies" if last else f"footprint stock session {number}",
             lambda label=label: footprints.capture(label))
    files = (footprints.baseline or {}).get("files", {})
    return {"snapshots": [*footprint.STOCK_LABELS, footprint.BASELINE_LABEL], "session_seconds": STOCK_SESSION_SECONDS,
            "first_writes": {path: "/home/seedtest/" + path in files for path in profile.stock_first_writes}}


def control_stages(guest: Guest, footprints: FootprintRecorder, step, reboot, idle_seconds: int, profile=guest_profiles.MINT) -> None:
    for title, name, command in profile.stock_control_steps:
        step(title, lambda name=name, command=command: guest.run(name, command))
    step("stock idle", lambda: guest.run("stock-idle", f"sleep {idle_seconds}",
                                       timeout=max(STEP_SECONDS, idle_seconds + BOOT_SECONDS)))
    step("footprint after stock idle", lambda: footprints.capture(CONTROL_LABELS[0]))
    for label in CONTROL_LABELS[1:]:
        step("reboot " + label, lambda: reboot(label))
        step("footprint " + label, lambda: footprints.capture(label))




# Typing into a login screen that has not taken the keyboard yet loses the
# keys; the greeter clears a mistyped password, so the next attempt is whole.
LOGIN_ATTEMPTS = 3


def wait_until(machine: Machine, what: str, probe, seconds: float, screen: str) -> None:
    deadline = time.monotonic() + seconds
    while True:
        problem = probe()
        if problem is None:
            return
        if time.monotonic() >= deadline:
            machine.screenshot(screen)
            raise Failure(f"{what} within {seconds / 60:.0f} minutes: {problem}; "
                          f"see {machine.artifacts / (screen + '.png')}")
        # sleep: exempt the guest announces none of this to the host, so the question is repeated after a pause
        time.sleep(2)


def require_drawn(machine: Machine, name: str, what: str) -> None:
    picture = machine.screenshot(name)
    if picture is None or machine.screen_state is None or not machine.screen_state.drawn:
        raise Failure(f"{what}, but the screen shows nothing drawn; see {machine.artifacts / (name + '.png')}")


def seeddesk_journal(guest: Guest) -> str:
    events = "|".join(desktop_checks.JOURNAL_EVENTS)
    journal = guest.privileged_output(
        f"journalctl -b -t seeddesk --no-pager -o cat | grep -E '\"event\":\"({events})\"' || true")
    # PAM use deliberately makes the broker's proc entries unreadable to its
    # account. The reader runs controller queries through that account only.
    raw = guest.privileged_output("python3 -B -c " + shlex.quote(runtime_probe.session_events_program(desktop_checks.JOURNAL_EVENTS)))
    source = json.loads(raw)
    atomic_file.write_text(guest.machine.artifacts / "broker-event-source.json", raw)
    return journal + "\n" + "\n".join(source["events"])


def installed_probe_controller(guest: Guest) -> dict | None:
    # Keep discovery independent of the installed revision, just like the
    # footprint collector, while using that revision's product location helper.
    return json.loads(guest.output("python3 -B -c " + shlex.quote(runtime_probe.discovery_program())))


def observe_desktop(guest: Guest, controller: dict | None = None) -> str:
    controller = controller or installed_probe_controller(guest)
    if controller is None:
        return "The installed controller is absent."
    return guest.output(shlex.join(runtime_probe.command(controller, "observe-desktop")) + " 2>&1 || true")


def capture_desktop_failure(guest: Guest) -> None:
    guest_harness.collect_optional_artifacts(sys.modules[__name__], guest.machine.artifacts, (
        ("desktop-failure.json", lambda: observe_desktop(guest)),
        ("seeddesk-journal-failure.txt", lambda: guest.privileged_output(
            "journalctl -b -t seeddesk --no-pager | tail -n 400 || true")),
        ("display-manager-journal-failure.txt", lambda: guest.privileged_output(
            'unit=$(systemctl show display-manager.service -p Id --value); '
            'test -n "$unit" && journalctl -b -u "$unit" --no-pager -n 400 || true')),
        ("login-sessions-failure.json", lambda: json.dumps(logins(guest), indent=2)),
    ), verb="capture", errors=(Failure, subprocess.TimeoutExpired, OSError))


def seeddesk_readiness(guest: Guest, expected_vt: str | None) -> str | None:
    controller = installed_probe_controller(guest)
    if controller is None:
        return "The installed controller is absent."
    service = guest.output("systemctl show seeddesk.service -p ActiveState -p StatusText")
    active_vt = guest.output("cat /sys/class/tty/tty0/active").strip()
    observed = observe_desktop(guest, controller)
    # A display-manager login exists before the broker publishes its endpoint.
    # Keep that ordinary startup state inside the existing readiness wait.
    if desktop_checks.observation(observed) is None:
        return f"seeddeskctl observe-desktop gave no observation: {observed.strip()[:300] or 'nothing'}"
    return desktop_checks.readiness_problem(service, observed, seeddesk_journal(guest),
                                            active_vt=active_vt, expected_vt=expected_vt,
                                            account_controller=controller["account_controller"])


def logins(guest: Guest) -> list[dict[str, str]]:
    script = ("for id in $(loginctl list-sessions --no-legend | awk '{print $1}'); do "
              "loginctl show-session \"$id\" -p Name -p Class -p Desktop -p Service -p Type -p Active -p LockedHint "
              "| tr '\\n' ' '; echo; done")
    return [dict(part.split("=", 1) for part in line.split() if "=" in part)
            for line in guest.output(script).splitlines() if line.strip()]


def seeddesk_login(guest: Guest) -> dict[str, str] | None:
    """The account's SeedDesk login. A login reporting Desktop=SeedDesk comes
    first: GDM reports no Desktop for any login, so its rule also matches
    another desktop's GDM login, such as footprint mode's automatic GNOME login."""
    candidates = [login for login in logins(guest) if login.get("Name") == ACCOUNT and login.get("Class") == "user"
                  and desktop_checks.seeddesk_desktop_login(login)]
    reported = [login for login in candidates if desktop_checks.reports_seeddesk_desktop(login)]
    return (reported or candidates or [None])[0]


def seeddesk_ready_on_vt9(guest: Guest) -> None:
    """SeedDesk's own word that it is up — ready, a desktop generation active,
    a frame on every display — on VT9, and a screen with something on it."""
    machine = guest.machine
    try:
        wait_until(machine, "SeedDesk did not come up on VT9", lambda: seeddesk_readiness(guest, "tty9"),
                   READY_SECONDS, "not-ready")
        require_drawn(machine, "seeddesk", "SeedDesk reported ready on VT9")
    finally:
        with suppress(Failure, subprocess.TimeoutExpired):
            atomic_file.write_text(machine.artifacts / "seeddesk-journal.txt", guest.output(
                "journalctl -b -t seeddesk --no-pager | tail -n 400 || true"))


def lock_and_unlock(guest: Guest) -> None:
    """Lock with Super+L and unlock with the password; `LockedHint` is emitted atomically with
    handing the keyboard to the lock screen
    (`a_password_typed_as_soon_as_super_l_reports_the_lock_unlocks_it`), and the first key starts
    the check while Return waits for its prompt.
    """
    machine = guest.machine

    def lock_state(expected: str):
        def probe() -> str | None:
            login = seeddesk_login(guest)
            if login is None:
                return f"{ACCOUNT} has no SeedDesk login"
            return None if login.get("LockedHint") == expected else f"logind reports LockedHint={login.get('LockedHint')}"
        return probe

    def events(name: str, **fields: str) -> int:
        return sum(all(event.get(key) == value for key, value in fields.items())
                   for event in desktop_checks.journal_events(seeddesk_journal(guest), name))

    wait_until(machine, f"{ACCOUNT}'s SeedDesk login did not appear unlocked", lock_state("no"),
               ACTION_SECONDS, "no-seeddesk-login")
    machine.send_keys(["meta_l", "l"])
    wait_until(machine, "Super+L did not lock the session", lock_state("yes"), ACTION_SECONDS, "not-locked")
    prompts = events("session_authentication_prompt", style="masked")
    accepted = events("session_authentication_answered", outcome="accepted")
    machine.screenshot("locked")
    machine.send_keys(*desktop_checks.key_chords(PASSWORD), ["ret"])

    def unlocked() -> str | None:
        if events("session_authentication_prompt", style="masked") <= prompts:
            return "SeedDesk recorded no password prompt"
        if events("session_authentication_answered", outcome="accepted") <= accepted:
            return "SeedDesk recorded no accepted password"
        return lock_state("no")()

    wait_until(machine, "the password did not unlock the session", unlocked, ACTION_SECONDS, "not-unlocked")
    require_drawn(machine, "unlocked", "the session unlocked")


def open_terminal(guest: Guest) -> set[int]:
    terminal = desktop_checks.TERMINAL_APPLICATION_ID
    before = desktop_checks.mapped_windows(observe_desktop(guest), terminal)
    guest.machine.send_keys(["meta_l", "q"])
    wait_until(guest.machine, "Super+Q opened no terminal window",
               lambda: None if desktop_checks.mapped_windows(observe_desktop(guest), terminal) - before
               else "SeedDesk lists no new terminal window", ACTION_SECONDS, "no-terminal")
    guest.machine.screenshot("terminal")
    return desktop_checks.mapped_windows(observe_desktop(guest), terminal) - before


def log_in_at_login_screen(guest: Guest, profile) -> None:
    machine = guest.machine
    # desktop_checks.py imports both helpers from beside itself.
    _upload_guest_files(guest, "desktop-tools", DESKTOP_TOOLS, (
        ROOT / "tools/fresh-install/desktop_checks.py", ROOT / "scripts/atomic_file.py",
        ROOT / "scripts/private_directories.py"))
    configuration = (() if profile.display_manager_configuration is None
                     else ("--configuration", profile.display_manager_configuration))
    guest.run("prepare-login-screen", shlex.join([
        "python3", "-B", f"{DESKTOP_TOOLS}/desktop_checks.py", "prepare-greeter",
        "--display-manager", profile.display_manager, "--account", ACCOUNT, *configuration]), sudo=True)
    reboot_guest(guest, "login-screen", desktop=False)

    def login_screen() -> str | None:
        if not any(login.get("Class") == "greeter" and login.get("Active") == "yes" for login in logins(guest)):
            return "no login screen is active"
        machine.screenshot("login-screen")
        return None if machine.screen_state is not None and machine.screen_state.drawn else "the login screen has not drawn"

    wait_until(machine, "no login screen appeared after the reboot", login_screen, BOOT_SECONDS, "no-login-screen")
    if profile.login_screen_keys:
        machine.send_keys(*profile.login_screen_keys)

    def account_login() -> str | None:
        return None if any(login.get("Name") == ACCOUNT and login.get("Class") == "user" for login in logins(guest)) \
            else f"{ACCOUNT} is not logged in"

    for attempt in range(1, LOGIN_ATTEMPTS + 1):
        machine.send_keys(*desktop_checks.key_chords(PASSWORD), ["ret"])
        try:
            wait_until(machine, "the password typed at the login screen opened no login", account_login,
                       ACTION_SECONDS, f"login-attempt-{attempt}")
            break
        except Failure:
            if attempt == LOGIN_ATTEMPTS:
                raise
            log(f"Login attempt {attempt} opened no login; typing the password again.")

    def seeddesk_in_login() -> str | None:
        login = seeddesk_login(guest)
        if login is None or login.get("Active") != "yes":
            return f"{ACCOUNT}'s login is not an active SeedDesk session"
        return seeddesk_readiness(guest, None)

    wait_until(machine, "SeedDesk did not come up in the login", seeddesk_in_login, READY_SECONDS,
               "no-seeddesk-after-login")
    require_drawn(machine, "seeddesk-after-login", "SeedDesk reported ready after the login")


def prepare_service_tools(guest: Guest) -> None:
    _upload_guest_files(guest, "service-tools", DESKTOP_TOOLS, (
        ROOT / "tools/fresh-install/service_probe.py", ROOT / "tests/vm/portal_client.py",
        ROOT / "tests/vm/capture_marker.py"))


def application_services(guest: Guest, windows: set[int]) -> dict:
    processes = []
    def process_ready():
        process = desktop_checks.launched_process(observe_desktop(guest), windows)
        if process is None:
            return "the newly mapped terminal has no exact live client process"
        processes.append(process)
    wait_until(guest.machine, "the new application had no process", process_ready, ACTION_SECONDS, "no-app-process")
    process = processes[-1]
    command = ["python3", "-B", f"{DESKTOP_TOOLS}/service_probe.py", "environment",
               "--pid", str(process["pid"]), "--start-ticks", str(process["start_ticks"])]
    guest.run("application-environment", shlex.join(command), timeout=ACTION_SECONDS)
    environment = json.loads((guest.machine.artifacts / "application-environment.log").read_text())
    address = environment["DBUS_SESSION_BUS_ADDRESS"]
    evidence = {"window_ids": sorted(windows), "process": process, "environment": environment, "documents": "pending"}
    atomic_file.write_text(guest.machine.artifacts / "application-services.json", json.dumps(evidence, indent=2) + "\n")
    # The document FUSE mount lives in the app's mount namespace and does not propagate to SSH;
    # `nsenter` into that PID's mount namespace then drop root via `runuser` (probe verifies process
    # birth and namespace before `Add`).
    guest.run("document-services", shlex.join([
              "nsenter", "--target", str(process["pid"]), "--mount", "--",
              "runuser", "--user", ACCOUNT, "--",
              "python3", "-B", f"{DESKTOP_TOOLS}/service_probe.py", "documents",
              "--pid", str(process["pid"]), "--start-ticks", str(process["start_ticks"]),
              "--address", address, "--runtime", environment["XDG_RUNTIME_DIR"],
              "--state", f"{DESKTOP_TOOLS}/document.json"]), sudo=True, timeout=ACTION_SECONDS)
    evidence["documents"] = "passed"
    atomic_file.write_text(guest.machine.artifacts / "application-services.json", json.dumps(evidence, indent=2) + "\n")
    return environment


def screen_sharing(guest: Guest, environment: dict) -> None:
    machine = guest.machine
    identity = uuid.uuid4().hex
    unit = "seeddesk-fresh-stream-" + identity
    state_path = f"{DESKTOP_TOOLS}/stream-{identity}.json"
    log_path = state_path + ".log"
    uid = guest.output("id -u").strip()
    manager = f"env XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus"
    def state():
        value = desktop_checks.observation(guest.output(f"cat {shlex.quote(state_path)} 2>/dev/null || true")) or {}
        if value.get("phase") == "failed":
            raise Failure("screen-sharing consumer failed: " + str(value.get("error")))
        if not value:
            details = desktop_checks.properties(guest.output(manager + " systemctl --user show " + shlex.quote(unit)
                                                             + " -p Result -p SubState"))
            if details.get("SubState") == "failed" or details.get("Result") not in (None, "success"):
                output = guest.output(f"tail -c 2000 {shlex.quote(log_path)} 2>/dev/null || true")
                raise Failure("screen-sharing consumer could not start: " + output.strip() + " " + str(details))
        return value
    def click(point):
        guest_harness.click_tablet_point(machine, point[0], point[1])
    try:
        command = ["systemd-run", "--user", "--unit=" + unit, "--property=RuntimeMaxSec=600", "--property=RemainAfterExit=yes",
                   "--property=StandardOutput=append:" + log_path, "--property=StandardError=append:" + log_path,
                   "env", "XDG_RUNTIME_DIR=" + environment["XDG_RUNTIME_DIR"],
                   "DBUS_SESSION_BUS_ADDRESS=" + environment["DBUS_SESSION_BUS_ADDRESS"],
                   "python3", "-B", f"{DESKTOP_TOOLS}/service_probe.py", "screencast", "--address",
                   environment["DBUS_SESSION_BUS_ADDRESS"], "--state", state_path]
        guest.run("screen-sharing-start", manager + " " + shlex.join(command), timeout=ACTION_SECONDS)
        wait_until(machine, "the portal opened no screen-sharing picker",
                   lambda: None if state().get("phase") == "picker" else "no public Start request reached its picker",
                   ACTION_SECONDS, "no-sharing-picker")
        # Wait for the picker to paint before a single source click. Its public
        # request can precede scanout; no fixed sleep or repeated click guesses.
        def source_card_color(expected: bytes, missing: str):
            def check():
                state()
                machine.screenshot("sharing-picker")
                if not getattr(machine, "screen_pixels", None):
                    return "no picker screenshot"
                width, height = machine.screen_width, machine.screen_height
                source, _ = desktop_checks.picker_points(width, height)
                # The card edge is solid color; the center contains text.
                edge = (width - min(width - 24, 620)) // 2 + 14
                offset = (source[1] * width + edge) * 3
                return None if machine.screen_pixels[offset:offset + 3] == expected else missing
            return check
        wait_until(machine, "the screen-sharing picker did not draw",
                   source_card_color(source_card_edge(), "the source card has not painted"),
                   ACTION_SECONDS, "no-sharing-picker-frame")
        source, _ = desktop_checks.picker_points(machine.screen_width, machine.screen_height)
        click(source)
        wait_until(machine, "the screen-sharing source was not selected",
                   source_card_color(bytes((70, 156, 92)), "the source card has not painted its selection"),
                   ACTION_SECONDS, "no-sharing-selection")
        _, confirm = desktop_checks.picker_points(machine.screen_width, machine.screen_height)
        click(confirm)
        wait_until(machine, "the portal produced no screen-sharing stream",
                   lambda: desktop_checks.stream_problem(state()), ACTION_SECONDS, "no-sharing-stream")
        atomic_file.write_text(machine.artifacts / "screen-sharing.json", json.dumps(state(), indent=2) + "\n")
        guest.run("screen-sharing-drain", f"touch {shlex.quote(state_path + '.drain')}")
        wait_until(machine, "the consumer could not drain before closure", lambda: None if state().get("draining") is True
                   else "no drain acknowledgment", ACTION_SECONDS, "no-sharing-drain")
        guest.run("screen-sharing-close", f"touch {shlex.quote(state_path + '.close')}")
        wait_until(machine, "the screen-sharing session did not close", lambda: None if state().get("phase") == "closed"
                   else "no Session.Closed acknowledgment", ACTION_SECONDS, "no-sharing-close")
        def consumer_exited():
            details = desktop_checks.properties(guest.output(manager + " systemctl --user show " + shlex.quote(unit)
                                                             + " -p SubState -p Result -p ExecMainStatus"))
            if details.get("Result") not in (None, "success"):
                raise Failure("screen-sharing consumer failed during cleanup: " + str(details))
            return None if details.get("SubState") == "exited" and details.get("ExecMainStatus") == "0" else "consumer has not exited successfully"
        wait_until(machine, "the stream consumer did not finish cleanup", consumer_exited,
                   ACTION_SECONDS, "sharing-consumer-still-running")
    finally:
        original_error = sys.exc_info()[1]
        stop_error = None
        # These files live under /run and disappear with the guest. Retain
        # their bounded tails while the launch is alive, even on Start refusal.
        try:
            guest.run("screen-sharing-media", shlex.join([
                      "python3", "-B", f"{DESKTOP_TOOLS}/service_probe.py", "media-evidence",
                      "--runtime", environment["XDG_RUNTIME_DIR"]]), timeout=60)
        except (Failure, subprocess.TimeoutExpired, OSError) as error:
            log(f"Could not retain the screen-sharing helper logs: {error}")
        try:
            guest.run("screen-sharing-stop", manager + " systemctl --user stop " + shlex.quote(unit), timeout=60)
        except (Failure, subprocess.TimeoutExpired, OSError) as error:
            stop_error = error
            log(f"Could not stop the screen-sharing consumer: {error}")
        for remote, local in ((state_path, "screen-sharing-final.json"), (log_path, "screen-sharing.log")):
            with suppress(Failure, subprocess.TimeoutExpired, OSError):
                atomic_file.write_text(machine.artifacts / local, guest.output(f"cat {shlex.quote(remote)} 2>/dev/null || true"))
        if stop_error is not None and original_error is None:
            raise stop_error


# Silent host audio backend providing a playback monitor (system sound) and mic; added only to the
# guest that records, never to a measured one, so stock and footprint guests keep matching hardware.
RECORDING_AUDIO_DEVICES = ("-audiodev", "none,id=recording-audio", "-device", "ich9-intel-hda",
                           "-device", "hda-duplex,audiodev=recording-audio")
RECORDING_SECONDS = 6
RECORDING_TONE = "/tmp/seeddesk-fresh-install-tone.wav"
RECORDING_TONE_UNIT = "seeddesk-fresh-install-tone"
# 440 Hz at about -9 dBFS; anything recorded from it stands far above silence.
RECORDING_AUDIBLE_DB = -40.0
RECORDING_FILES = "find /home/seedtest -maxdepth 2 -name 'SeedDesk-*.mp4' -type f | sort"


def recording_problem(streams: dict, volumes: dict[int, float | None], encoders: str) -> str | None:
    """Validate an H.264 recording with audible sound from `libopenh264`; the recorder prefers
    `libx264` and falls back to `libopenh264` only after a trial encode, so `libx264` must be absent
    from FFmpeg encoders.
    """
    names = {fields[1] for fields in (line.split() for line in encoders.splitlines()) if len(fields) > 1}
    if "libx264" in names:
        return "FFmpeg offers libx264, so this recording does not show the libopenh264 path"
    if "libopenh264" not in names:
        return "FFmpeg lists no libopenh264 encoder"
    kinds = [(stream.get("codec_type"), stream.get("codec_name")) for stream in streams.get("streams", [])]
    if ("video", "h264") not in kinds:
        return f"the recording has no H.264 video stream: {kinds}"
    if not any(kind == "audio" for kind, _ in kinds):
        return "the recording has no audio stream"
    if not any(level is not None and level > RECORDING_AUDIBLE_DB for level in volumes.values()):
        return f"no audio stream carries the played tone: peak levels {volumes}"
    return None


def record_screen_with_sound(guest: Guest) -> None:
    """Record screen and audio via the snipping tool (`Print`, `6`/`3` screen video, `m`/`s` mic and
    system sound, `Return` start, `Print` stop) while playing a tone as system sound; analyses then
    deletes the file.
    """
    machine = guest.machine
    started_events = ("journalctl -b -t seeddesk -o cat | grep '\"event\":\"capture_stream_started\"' "
                      "| grep -c '\"application_id\":\"screen-recorder\"' || true")
    saved_events = ("journalctl -b -t seeddesk -o cat | grep '\"event\":\"background_job_ended\"' "
                    "| grep '\"application_id\":\"recording-saver\"' | grep -c '\"outcome\":\"completed\"' || true")
    before_files = set(guest.output(RECORDING_FILES).split())
    before_started = int(guest.privileged_output(started_events).strip() or 0)
    before_saved = int(guest.privileged_output(saved_events).strip() or 0)
    encoders = guest.output("ffmpeg -hide_banner -loglevel error -encoders | grep -E ' lib(x264|openh264) ' || true")
    guest.output("python3 -c " + shlex.quote(
        "import math, struct, wave\n"
        f"tone = wave.open({RECORDING_TONE!r}, 'wb')\n"  # atomic-write: exempt a disposable tone in the guest's /tmp, read only after this program exits
        "tone.setnchannels(2); tone.setsampwidth(2); tone.setframerate(48000)\n"
        "tone.writeframes(b''.join(struct.pack('<hh', value, value) for value in "
        "(round(12000 * math.sin(2 * math.pi * 440 * i / 48000)) for i in range(48000 * 60))))\n"
        "tone.close()\n"))
    guest.output(f"systemd-run --user --collect --unit={RECORDING_TONE_UNIT} pw-play {RECORDING_TONE}")
    result: dict = {"encoders": encoders}
    try:
        machine.screenshot("before-recording")
        unopened = machine.screen_state.digest if machine.screen_state else None
        machine.send_keys(["print"])
        # The snipping tool's veil changes the screen; the keys that follow
        # are handled in order once it is open.
        wait_until(machine, "Print opened no snipping tool",
                   lambda: None if machine.screenshot("snipping-tool") and machine.screen_state
                   and machine.screen_state.digest != unopened else "the screen did not change",
                   ACTION_SECONDS, "no-snipping-tool")
        machine.send_keys(["6"], ["3"], ["m"], ["s"], ["ret"])
        wait_until(machine, "the screen recording did not start",
                   lambda: None if int(guest.privileged_output(started_events).strip() or 0) > before_started
                   else "SeedDesk logged no new screen-recorder capture stream", ACTION_SECONDS, "recording-not-started")
        # sleep: exempt this is the recording's length, not a wait for a result
        time.sleep(RECORDING_SECONDS)
        machine.screenshot("recording")
        machine.send_keys(["print"])
        wait_until(machine, "the stopped recording was not saved",
                   lambda: None if int(guest.privileged_output(saved_events).strip() or 0) > before_saved
                   and set(guest.output(RECORDING_FILES).split()) - before_files
                   else "no completed recording-saver job and new recording yet", ACTION_SECONDS, "recording-not-saved")
    finally:
        with suppress(Failure, subprocess.TimeoutExpired):
            result["tone_player"] = guest.output(
                f"systemctl --user show -p ActiveState -p SubState -p Result {RECORDING_TONE_UNIT} || true")
        with suppress(Failure, subprocess.TimeoutExpired):
            guest.output(f"systemctl --user stop {RECORDING_TONE_UNIT} 2>/dev/null; rm -f {RECORDING_TONE}")
    created = sorted(set(guest.output(RECORDING_FILES).split()) - before_files)
    if len(created) != 1:
        raise Failure(f"the recording produced {len(created)} new files: {created}")
    path = shlex.quote(created[0])
    streams = json.loads(guest.output(
        f"ffprobe -v error -show_entries stream=index,codec_type,codec_name,profile,width,height,sample_rate,channels"
        f":format=duration,size -of json {path}"))
    volumes: dict[int, float | None] = {}
    audio = [stream for stream in streams.get("streams", []) if stream.get("codec_type") == "audio"]
    for number, stream in enumerate(audio):
        detected = guest.output(f"ffmpeg -nostdin -hide_banner -i {path} -map 0:a:{number} -af volumedetect -f null - 2>&1 "
                                "| grep -E 'max_volume|mean_volume' || true")
        result.setdefault("volumedetect", {})[str(stream.get("index"))] = detected
        match = re.search(r"max_volume: (-?[0-9.]+|-inf) dB", detected)
        volumes[stream.get("index")] = None if match is None or match[1] == "-inf" else float(match[1])
    result.update(file=created[0], streams=streams, peak_db=volumes, problem=recording_problem(streams, volumes, encoders))
    atomic_file.write_text(machine.artifacts / "recording.json", json.dumps(result, indent=2) + "\n")
    guest.output(f"rm -f {path}")
    if result["problem"]:
        raise Failure("the screen recording with sound is unusable: " + result["problem"] + "; see recording.json")


def post_install_stages(guest: Guest, step) -> None:
    step("lock and unlock with the password", lambda: lock_and_unlock(guest))
    step("portal consumer tools", lambda: prepare_service_tools(guest))
    windows = []
    step("Super+Q opens a terminal", lambda: windows.extend(open_terminal(guest)))
    environments = []
    step("application private bus and document services", lambda: environments.append(application_services(guest, set(windows))))
    step("screen-sharing portal delivers frames", lambda: screen_sharing(guest, environments[-1]))
    # Close the focused terminal through its ordinary window shortcut. It wrote
    # no user document; the synthetic exported document was deleted by the probe.
    def close_terminal():
        guest.machine.send_keys(["alt", "f4"])
        wait_until(guest.machine, "the probe terminal did not close",
               lambda: None if not desktop_checks.mapped_windows(observe_desktop(guest), desktop_checks.TERMINAL_APPLICATION_ID) & set(windows)
               else "the newly launched terminal is still mapped", ACTION_SECONDS, "terminal-did-not-close")
    step("close the probe terminal", close_terminal)


def evidence_stages(guest: Guest, step, stages) -> None:
    for title, name, command, sudo in stages:
        step(title, lambda name=name, command=command, sudo=sudo: guest.run(name, command, sudo=sudo))


def login_screen_stages(guest: Guest, step, profile) -> None:
    step("log in to SeedDesk at the login screen after a reboot", lambda: log_in_at_login_screen(guest, profile))
    evidence_stages(guest, step, profile.login_evidence_steps)


def desktop_stages(guest: Guest, step, profile) -> None:
    post_install_stages(guest, step)
    evidence_stages(guest, step, profile.installed_evidence_steps)
    if profile.recording_evidence:
        step("screen recording with sound", lambda: record_screen_with_sound(guest))
    if profile.display_manager is None:
        log(f"The {profile.description} guest profile names no display-manager login recipe, "
            "so the login at the login screen after a reboot is not checked.")
        return
    login_screen_stages(guest, step, profile)


def desktop_checks_branch(guest: Guest, step, profile) -> None:
    """The checks that would change what a footprint run measures, on that run's own forked disk."""
    machine = guest.machine

    def boot() -> None:
        machine.start()
        guest.wait_for_ssh(BOOT_SECONDS)
        guest.wait_for_desktop(BOOT_SECONDS)

    try:
        step("boot the desktop-checks branch", boot)
        login_screen_stages(guest, step, profile)
        evidence_stages(guest, step, profile.installed_evidence_steps)
        if profile.recording_evidence:
            step("screen recording with sound", lambda: record_screen_with_sound(guest))
    except (Failure, ValueError, OSError, subprocess.SubprocessError):
        machine.screenshot("failure")
        capture_desktop_failure(guest)
        raise
    finally:
        try:
            if profile.access_denials_command:
                with suppress(Failure, subprocess.TimeoutExpired, OSError):
                    guest.run("access-denials-desktop-checks", profile.access_denials_command, sudo=True,
                              timeout=BOOT_SECONDS)
        finally:
            machine.stop()


def collect_install_report(guest: Guest) -> None:
    directory = shlex.quote(INSTALL_REPORT_DIRECTORY)
    completed = subprocess.run(guest.argv(
        f"cd SeedDesk && test -f scripts/install_report.py && rm -rf {directory} && "
        f"python3 -B scripts/install_report.py --output {directory} >/dev/null && cat {directory}/*.tar.gz"),
        capture_output=True, timeout=BOOT_SECONDS)
    if completed.returncode == 0 and completed.stdout:
        atomic_file.write_bytes(guest.machine.artifacts / "install-report.tar.gz", completed.stdout)
        log(f"The guest's installation report: {guest.machine.artifacts / 'install-report.tar.gz'}")
    else:
        log("No installation report from the guest: the revision has no scripts/install_report.py, "
            "or it could not run.")


def run(arguments: argparse.Namespace) -> int:
    control = arguments.command == "control"
    package_mode = arguments.command == "packages"
    package_prepared = False
    recovery_prepared = False
    update_prepared = False
    profile = guest_profiles.selected(arguments)
    if not control and not profile.run_expected:
        log(f"{profile.description} run is experimental and is not yet expected to pass; a host-terminal run must prove it.")
    cache: Path = arguments.cache
    require_host(cache, 1, profile)
    installed = (cache / profile.base_name).absolute()
    if not installed.exists():
        raise Failure(f"there is no installed {profile.install_description} image yet; "
                      f"run `{Path(__file__).name} {profile.base_command}` first")
    revision = tree = None
    if not control or getattr(arguments, "revision", None) is not None:
        revision = subprocess.run([host_tool("git"), "-C", os.fspath(ROOT), "rev-parse", "--verify", f"{arguments.revision}^{{commit}}"],
                                  capture_output=True, text=True, check=True).stdout.strip()
        tree = subprocess.run([host_tool("git"), "-C", os.fspath(ROOT), "rev-parse", f"{revision}^{{tree}}"],
                              capture_output=True, text=True, check=True).stdout.strip()
    artifacts = getattr(arguments, "artifact_directory", None) or artifacts_for(profile.artifact_prefix + arguments.command)
    with execution.cache_lock(cache, "iso-and-key"):
        key = ensure_key(cache)
    overlay = (getattr(arguments, "working_directory", None) or artifacts) / execution.GUEST_DISK
    branches: dict[str, DiskBranch] = {}
    if getattr(arguments, "desktop_checks_after_footprint", False):
        branches = {FOOTPRINT_BRANCH: DiskBranch(overlay.with_name(execution.FOOTPRINT_DISK)),
                    DESKTOP_CHECKS_BRANCH: DiskBranch(overlay.with_name(execution.DESKTOP_CHECKS_DISK),
                                                      artifacts=DESKTOP_CHECKS_BRANCH,
                                                      extra=RECORDING_AUDIO_DEVICES if profile.recording_evidence else ())}
    active_branch: str | None = None
    # Whether this guest's part came to its own end, passed or failed, instead of being interrupted.
    settled = False
    firmware = guest_harness.create_overlay(sys.modules[__name__], installed, overlay, profile, require_template=True)
    recording = profile.recording_evidence and not control and not getattr(arguments, "footprint", False)
    machine = Machine(overlay, artifacts, arguments.memory_mib, arguments.cpus, arguments.display, firmware=firmware,
                      extra=list(RECORDING_AUDIO_DEVICES) if recording else [])
    guest = Guest(machine, key)
    steps: list[Step] = []
    footprints = FootprintRecorder(guest, CONTROL_LABELS, profile) if control else (FootprintRecorder(guest, profile=profile) if arguments.footprint else None)
    verdict = "failed"
    failure_detail = None
    root_operation_refusals: list[dict] = []
    stock_holds: dict | None = None if package_mode else {}
    stock_measurement: dict = {}
    checked_out: list[str] = []
    launch = "run" if arguments.validated else "run-fast"

    def step(name: str, action) -> None:
        record = Step(name, branch=active_branch)
        steps.append(record)
        log(f"Step: {name}")
        began = time.monotonic()
        try:
            action()
            record.outcome = "passed"
        except BaseException:
            record.outcome = "failed"
            raise
        finally:
            record.seconds = time.monotonic() - began

    def check_out() -> None:
        # The tree of the exact revision, committed as a person's clone would
        # be, and proved to be that tree.
        archive = subprocess.Popen([host_tool("git"), "-C", os.fspath(ROOT), "archive", "--format=tar", revision],
                                   stdout=subprocess.PIPE)
        assert archive.stdout is not None
        unpack = subprocess.run(guest.argv("mkdir SeedDesk && tar -x -C SeedDesk"), stdin=archive.stdout)
        archive.stdout.close()
        if archive.wait() != 0 or unpack.returncode != 0:
            raise Failure("the checkout could not be copied into the guest")
        committed = guest.output(
            "cd SeedDesk && git init -q -b main && git add -A -f && "
            f"git -c user.name='SeedDesk fresh install' -c user.email=fresh-install@invalid commit -q "
            f"-m {shlex.quote('Fresh-install test of ' + revision)} && git rev-parse HEAD^{{tree}}").strip()
        if committed != tree:
            raise Failure(f"the guest's checkout has tree {committed}, not {tree}")
        checked_out.append(revision)

    def reboot(label: str, **options) -> None:
        reboot_guest(guest, label, **options)

    def fork() -> None:
        nonlocal active_branch
        fork_disk(overlay, branches, profile)
        # This guest goes on with the footprint; its hardware stays what every earlier snapshot saw.
        machine.disk, machine.firmware = branches[FOOTPRINT_BRANCH].disk, branches[FOOTPRINT_BRANCH].firmware
        active_branch = FOOTPRINT_BRANCH

    def check_desktop_branch() -> None:
        nonlocal active_branch, verdict, failure_detail
        branch = branches[DESKTOP_CHECKS_BRANCH]
        active_branch, branch.outcome = DESKTOP_CHECKS_BRANCH, "failed"
        branch_artifacts = artifacts / DESKTOP_CHECKS_BRANCH
        branch_artifacts.mkdir()
        branch_guest = Guest(Machine(branch.disk, branch_artifacts, arguments.memory_mib, arguments.cpus, arguments.display,
                                     firmware=branch.firmware, extra=list(branch.extra)), key)
        branch.commands = branch_guest.command_results
        try:
            desktop_checks_branch(branch_guest, step, profile)
            branch.outcome = "passed"
        except (Failure, ValueError, OSError, subprocess.SubprocessError) as error:
            branch.error = str(error)
            verdict = "failed"
            failure_detail = (failure_detail + "; " if failure_detail else "") + "desktop checks: " + branch.error
            log(f"Desktop checks failed: {error}")

    def probes() -> None:
        def prepare():
            try:
                probe_packages.prepare(guest, profile)
            except ValueError as error:
                raise Failure(str(error)) from error
        step("portal consumer prerequisites", prepare)

    def installer_proved() -> None:
        step("installer requirements before probes", lambda: guest.run("installer-requirements",
             "cd SeedDesk && python3 -B scripts/host_requirements.py check --tier development --no-toolchain"))
        step("packages after installer", lambda: guest.run("packages-after-installer", profile.package_inventory))
        if not package_mode:
            probes()
        if footprints:
            step("footprint after probe prerequisites", lambda: footprints.capture("after-probe-prerequisites"))

    try:
        log(f"Booting a copy of {installed.name}; artifacts go to {artifacts}")
        machine.start()
        step("boot", lambda: (guest.wait_for_ssh(BOOT_SECONDS), guest.wait_for_desktop(BOOT_SECONDS)))
        machine.screenshot("before")
        if not control:
            evidence_stages(guest, step, profile.pre_upgrade_evidence_steps)
        prepare_stock(guest, step, reboot, profile, holds=stock_holds)
        if control:
            probes()
        if revision is not None:
            step("checkout", check_out)
        if getattr(arguments, "update_notices", False):
            for name, label, program in profile.update_prepare_steps:
                step(name, lambda label=label, program=program: guest.run(label, program, sudo=True))
        if not control:
            step("packages before installer", lambda: guest.run("packages-before-installer", profile.package_inventory))
        if package_mode:
            import package_scenarios
            # Cleanup remains responsible even if preparation only partly ran.
            package_prepared = True
            step("native transaction fixtures", lambda: package_scenarios.prepare(sys.modules[__name__], guest, arguments))
        if footprints:
            step("footprint tools", footprints.prepare)
            stock_measurement.update(stock_sessions(guest, footprints, step, reboot, profile))
        if control:
            assert footprints is not None
            control_stages(guest, footprints, step, reboot, arguments.idle_seconds, profile)
        elif arguments.answer_prompt:
            launch_from_prompt(guest, launch, step, reboot, profile, installed=installer_proved)
        else:
            step("install-host-dependencies", lambda: install_dependencies(guest, profile))
            if footprints:
                step("footprint after dependencies", lambda: footprints.capture("after-dependencies"))
            installer_proved()
            if dependencies_request_reboot(artifacts / "install-host-dependencies.log"):
                step("reboot after dependencies", lambda: reboot("dependencies-reboot"))
            if package_mode:
                package_scenarios.run(sys.modules[__name__], guest, step)
            else:
                step(f"sudo make {launch}", lambda: guest.run("launch", profile.launch_command.format(launch=launch), sudo=True))
        if not control and not package_mode:
            step("SeedDesk on VT9", lambda: seeddesk_ready_on_vt9(guest))
        if not control and not package_mode:
            if footprints:
                post_install_stages(guest, step)
                evidence_stages(guest, step, profile.running_evidence_steps)
            else:
                desktop_stages(guest, step, profile)
            if getattr(arguments, "installed_recovery", False):
                import recovery_scenarios
                recovery_prepared = True
                step("installed recovery fixtures", lambda: recovery_scenarios.prepare(sys.modules[__name__], guest))
                recovery_scenarios.run(sys.modules[__name__], guest, step, profile)
            if getattr(arguments, "update_notices", False):
                import update_scenarios
                update_prepared = True
                step("live rolling-mirror update fixtures", lambda: update_scenarios.prepare(sys.modules[__name__], guest, profile))
                update_scenarios.run(sys.modules[__name__], guest, step, profile)
        if footprints and not control:
            step("footprint running", lambda: footprints.capture("running"))
            login_unit_stop = stop_for_footprint(guest, step, root_operation_refusals)
            stop_label = "after-stop-via-login-unit" if login_unit_stop else "after-stop"
            step("footprint " + stop_label, lambda: footprints.capture(stop_label))
            if arguments.footprint_reboot:
                step("reboot after stop", lambda: reboot("after-reboot", **({"powered_off": fork} if branches else {})))
                reboot_label = "after-reboot-via-login-unit" if login_unit_stop else "after-reboot"
                step("footprint " + reboot_label, lambda: footprints.capture(reboot_label))
            if arguments.uninstall:
                if login_unit_stop:
                    unavailable_uninstall_probe(guest, step, root_operation_refusals)
                else:
                    uninstall_stages(guest, footprints, step, reboot, profile)
        verdict = measurement_verdict(footprints, control or arguments.uninstall,
                                      len(CONTROL_LABELS) if control else 2)
        if verdict == "failed" and footprints is not None and any(
                row.get("available") is True and row.get("verdict") == "failed"
                for row in footprints.installation_results):
            failure_detail = ("The installation comparison found unexplained changes; "
                              "see the retained per-stage footprint evidence.")
            log(failure_detail)
        if root_operation_refusals:
            verdict = "failed"
            failure_detail = "Account-mode root operations are unavailable on this fresh host; the documented controller is absent."
        settled = True
    except Failure as error:
        failure_detail = str(error)
        log(f"Failed: {error}")
        machine.screenshot("failure")
        if checked_out:
            capture_desktop_failure(guest)
            if footprints and arguments.uninstall:
                try:
                    capture_missing_root_operations(guest, step, root_operation_refusals)
                except (Failure, ValueError, OSError, subprocess.TimeoutExpired) as probe_error:
                    log(f"Could not capture root-operation refusals: {probe_error}")
        settled = True
    finally:
        def finish_scenario(title: str, label: str, action) -> None:
            nonlocal verdict, failure_detail
            try:
                step(title, action)
            except (Failure, ValueError, OSError, subprocess.SubprocessError) as cleanup_error:
                verdict = "failed"
                failure_detail = (failure_detail + "; " if failure_detail else "") + str(cleanup_error)
                log(f"{label} cleanup failed: {cleanup_error}")
        if update_prepared:
            finish_scenario("restore rolling-update fixtures", "Rolling-update",
                            lambda: update_scenarios.finish(sys.modules[__name__], guest))
        if recovery_prepared:
            finish_scenario("restore installed recovery fixtures", "Installed recovery",
                            lambda: recovery_scenarios.finish(sys.modules[__name__], guest))
        if package_prepared:
            finish_scenario("restore native transaction fixtures", "Native transaction",
                            lambda: package_scenarios.finish(sys.modules[__name__], guest, required_proxy=arguments.required_proxy))
        if checked_out:
            with suppress(Failure, subprocess.TimeoutExpired, OSError):
                collect_install_report(guest)
        if profile.access_denials_command:
            with suppress(Failure, subprocess.TimeoutExpired, OSError):
                guest.run("access-denials", profile.access_denials_command, sudo=True, timeout=BOOT_SECONDS)
        with suppress(Failure, subprocess.TimeoutExpired, OSError):
            atomic_file.write_text(artifacts / "disk.txt", guest.output("df -h /" if control else "df -h / && du -sh SeedDesk/target || true"))
        machine.stop()
        try:
            if branches and branches[FOOTPRINT_BRANCH].forked:
                # This guest's QEMU has exited, so the second one never runs beside it.
                branches[FOOTPRINT_BRANCH].outcome = verdict
                if settled:
                    check_desktop_branch()
        finally:
            summary = {
                "error": failure_detail, "verdict": verdict, "mode": arguments.command, "revision": revision, "launch": None if control or package_mode else launch,
                "required_proxy": getattr(arguments, "required_proxy", False),
                "installed_recovery": getattr(arguments, "installed_recovery", False),
                "update_notices": getattr(arguments, "update_notices", False),
                "answer_prompt": arguments.answer_prompt, "idle_seconds": arguments.idle_seconds if control else None,
                "image": installed.name, "memory_mib": arguments.memory_mib, "cpus": arguments.cpus,
                "footprint": footprints.records if footprints else None,
                "footprint_complete": footprints.complete if footprints else None,
                "installation": footprints.installation_results if footprints and not control else None,
                "uninstall": footprints.uninstall_results if arguments.uninstall and footprints else None,
                "control": footprints.uninstall_results if control and footprints else None,
                "stock_holds": stock_holds, "stock_measurement": stock_measurement or None,
                "commands": guest.command_results,
                "root_operation_refusals": root_operation_refusals,
                "steps": [{"name": record.name, "outcome": record.outcome, "seconds": round(record.seconds)}
                          for record in steps],
            }
            if branches:
                try:
                    usage = execution.disk_usage({"parent": overlay, **{name: branch.disk for name, branch in branches.items()}})
                except OSError as error:
                    log(f"Could not measure the branch disks: {error}")
                    usage = {}
                for record, entry in zip(steps, summary["steps"]):
                    if record.branch is not None:
                        entry["branch"] = record.branch
                summary["branches"] = {name: {
                    "outcome": branch.outcome, "error": branch.error, "forked": branch.forked,
                    "seconds": round(sum(record.seconds for record in steps if record.branch == name)),
                    "sound_card": bool(branch.extra), "artifacts": branch.artifacts, "commands": branch.commands,
                    "disk": branch.disk.name, "disk_usage": usage.get(name)} for name, branch in branches.items()}
                summary["branch_parent_disk_usage"] = usage.get("parent")
            if profile.record_recipe:
                summary.update(profile=profile.name, medium_date=profile.medium_date, package_snapshot=profile.package_snapshot, run_expected=profile.run_expected)
            arguments.measurement_verdict = verdict
            if getattr(arguments, "artifact_directory", None) is not None:
                # Preserve the lifecycle fields until the outer owner records the
                # final exit status; a kill between these writes is not a pass.
                previous = json.loads((artifacts / "summary.json").read_text())
                previous.update(summary)
                previous["verdict"] = "running"
                summary = previous
            atomic_file.write_text(artifacts / "summary.json", json.dumps(summary, indent=2) + "\n")
            if arguments.keep:
                log(f"Kept the guest's disk {machine.disk}; {artifacts / 'qemu-command.txt'} starts it again.")
                if machine.disk != overlay:
                    log(f"Kept {overlay} too, which the branch disks need, and {branches[DESKTOP_CHECKS_BRANCH].disk}; "
                        f"{DESKTOP_CHECKS_BRANCH}/qemu-command.txt starts that one if its checks ran.")
            else:
                for disk in (overlay, *(branch.disk for branch in branches.values())):
                    disk.unlink(missing_ok=True)
                    disk.with_suffix(disk.suffix + execution.FIRMWARE_SUFFIX).unlink(missing_ok=True)
            log(f"Stock control: {verdict}." if control else f"Fresh install of {revision[:12]} with sudo make {launch}: {verdict}.")
            for record in steps:
                log(f"  {record.name}: {record.outcome} after {record.seconds / 60:.1f} min")
            log(f"Artifacts: {artifacts}")
    return 0 if verdict == "passed" else 1


def diagnostic_job_ids(selections: Sequence[str]) -> list[str]:
    jobs = []
    for selection in selections:
        if not selection.startswith("@"):
            jobs.extend(selection.split(","))
            continue
        if selection == "@":
            raise ValueError("--diagnostic-job @file needs a job-list path")
        path = (ROOT / selection[1:]).resolve(strict=True)
        if not path.is_relative_to(ROOT.resolve()) or not path.is_file():
            raise ValueError("a diagnostic job-list file must lie inside this worktree")
        with path.open("rb") as stream:
            contents = stream.read(65537)
        if len(contents) > 65536:
            raise ValueError("a diagnostic job-list file exceeds 64 KiB")
        identifiers = contents.decode("utf-8").split()
        if not identifiers:
            raise ValueError("a diagnostic job-list file must contain job IDs")
        jobs.extend(identifiers)
    return jobs


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--distro", choices=tuple(guest_profiles.PROFILES), default="mint",
                        help="guest profile (default: mint; independent of the host distribution)")
    parser.add_argument("--audio-provider", choices=("stock", *sorted({audio for profile in guest_profiles.PROFILES.values()
                        for audio in profile.audio_variants})), default="stock",
                        help="separately installed audio variant, where declared (default: stock)")
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE,
                        help="where the ISO and installed base live")
    parser.add_argument("--display", action="store_true", help="show the guest's screen in a window")
    parser.add_argument("--artifacts", type=Path, help="exact new directory for this attempt; refuses an existing directory")
    parser.add_argument("--working-directory", type=Path, help="exact new disposable directory for disks and installer boot files (default: artifacts)")
    parser.add_argument("--admitted", action="store_true", help="already admitted by the Test Worker Pool (requires its live lease)")
    def add_guest_options(subparser, *, free_gib: int = 150, free_help: str | None = None,
                          keep_help: str | None = None) -> None:
        subparser.add_argument("--cpus", type=int, default=4)
        subparser.add_argument("--memory-mib", type=int, default=8 * 1024)
        subparser.add_argument("--free-gib", type=int, default=free_gib, help=free_help)
        subparser.add_argument("--keep", action="store_true", help=keep_help)

    commands = parser.add_subparsers(dest="command", required=True)
    base_parser = commands.add_parser("base", help="install the selected guest profile into the cached image")
    base_parser.add_argument("--iso", type=Path, help="a local copy of the pinned ISO instead of downloading it")
    base_parser.add_argument("--disk-gib", type=int, default=256, help="the installed disk's size")
    base_parser.add_argument("--rebuild", action="store_true", help="install again over an existing image")
    run_parser = commands.add_parser("run", help="follow the README on a copy of the installed image")
    run_parser.add_argument("--revision", default="HEAD", help="the commit to install (default: HEAD)")
    run_parser.add_argument("--validated", action="store_true",
                            help="use make run instead of make run-fast "
                                 "(needs nested virtualization for the tests' own VMs)")
    run_parser.add_argument("--answer-prompt", action="store_true",
                            help="skip the install script and answer the launch's own offer to install")
    run_parser.add_argument("--installed-recovery", action="store_true",
                            help="manual account Restart, unknown-identity and multi-manager uninstall scenarios")
    run_parser.add_argument("--update-notices", action="store_true",
                            help="manual live rolling-mirror update/cache/failure scenarios, including a real hourly refresh")
    run_parser.add_argument("--footprint", action="store_true",
                            help="snapshot system state before dependencies, after dependencies, running and stopped")
    run_parser.add_argument("--footprint-reboot", action="store_true",
                            help="with --footprint, reboot after stop and snapshot the persistent state")
    run_parser.add_argument("--desktop-checks-after-footprint", action="store_true",
                            help="with --footprint --footprint-reboot, also check the login at the login screen and the "
                                 "profile's desktop evidence, on a separate copy of the disk forked when the guest shut "
                                 "down after the stop; the measured guest never sees them")
    run_parser.add_argument("--uninstall", action="store_true",
                            help="with --footprint --footprint-reboot, purge system/user state including settings, review package removal without applying it, then compare before/after reboot to stock")
    add_guest_options(run_parser, free_help="GiB required on the working filesystem (minimum/default: 150), plus 1 GiB in cache; requirements add when both share a filesystem",
                      keep_help="keep the guest's disk afterwards")
    inspect_parser = commands.add_parser("inspect", help="recover previous logs from a disposable overlay of an own kept guest")
    inspect_parser.add_argument("--source-artifacts", type=Path, required=True)
    add_guest_options(inspect_parser)
    inspect_parser.add_argument("--authorization-probe", action="store_true",
                                help="on the disposable overlay only, log polkit's view of each subject and try the "
                                     "account console login's stop from SSH, from a root-dropped process and from "
                                     "the account's user manager")
    inspect_parser.add_argument("--guest-command", action="append", metavar="COMMAND",
                                help="on the disposable overlay only, run this shell command as root and retain its "
                                     "output and exit status as guest-command-N.log; repeatable")
    packages_parser = commands.add_parser("packages", help="manual native package prompt, metadata and recovery scenarios; no desktop build")
    packages_parser.set_defaults(validated=False, answer_prompt=False, footprint=False, footprint_reboot=False, uninstall=False)
    packages_parser.add_argument("--revision", default="HEAD", help="exact committed source to install and diagnose")
    packages_parser.add_argument("--required-proxy", action="store_true", help="require a local CONNECT proxy for every pacman HTTPS download")
    add_guest_options(packages_parser)
    control_parser = commands.add_parser("control", help="measure stock idle/reboot churn without SeedDesk")
    control_parser.set_defaults(validated=False, answer_prompt=False, footprint=True, footprint_reboot=True, uninstall=False)
    control_parser.add_argument("--revision", help="copy this exact source before the stock baseline, without installing or launching SeedDesk")
    control_parser.add_argument("--idle-seconds", type=int, default=1800,
                                help="stock desktop idle period (default: 1800 seconds; total run roughly an hour)")
    add_guest_options(control_parser, free_gib=40,
                      free_help="GiB required on the working filesystem (minimum/default: 40), plus 1 GiB in cache; requirements add when both share a filesystem",
                      keep_help="keep the control guest's disk afterwards")
    upgrade_parser = commands.add_parser("upgrade", help="install a baseline, then use SeedDesk's own Restart path")
    upgrade_parser.add_argument("--revision", default="HEAD", help="exact candidate revision")
    upgrade_parser.add_argument("--baseline-revision", help="baseline revision (default: candidate's first parent)")
    upgrade_parser.add_argument("--baseline-reason", help="why this baseline was selected, retained in the report")
    add_guest_options(upgrade_parser, free_gib=200, keep_help="keep the disposable guest disk")
    develop_parser = commands.add_parser("develop", help="run the native development gate inside an installed guest")
    develop_parser.add_argument("--revision", default="HEAD", help="exact committed checkout (default: HEAD)")
    develop_parser.add_argument("--resume", type=Path, help="copy a stopped, kept develop artifact's guest and reuse its native proofs/caches")
    develop_parser.add_argument("--reuse-stopped-overlay", action="store_true",
                                help="with --resume, transfer its stopped disk under both attempt leases instead of making a full copy")
    # Retained native runs used 72 GiB in the filesystem and allocated up to
    # 85.05 GiB in qcow2: 128 GiB gives growth room, 100 GiB admits a copy and
    # its evidence. Existing larger filesystems are retained, never shrunk.
    develop_parser.add_argument("--disk-gib", type=int, default=128, help="minimum overlay capacity; preserve larger source disks (default: 128 GiB)")
    add_guest_options(develop_parser, free_gib=100,
                      free_help="working-filesystem admission budget (minimum: 90, default: 100 GiB)",
                      keep_help="keep the development guest disk")
    develop_parser.add_argument("--stall-seconds", type=int, default=1800, help="silence without process CPU/I/O progress, never an overall run limit (default: 1800)")
    develop_parser.add_argument("--session-budget-seconds", type=int, default=None,
                                help="optional clean checkpoint budget in seconds for the guest gate session (default: none)")
    develop_parser.add_argument("--discovery", action="store_true", help="keep-going Full Repository diagnostic instead of acceptance; still accepts nothing")
    develop_parser.add_argument("--diagnostic-job", action="append",
                                help="run existing Test Jobs as the guest account; comma-separate IDs, repeat, or use @worktree-file (whitespace-separated IDs), observing startup only in the first")
    develop_parser.add_argument("--diagnostic-parallelism", type=int, default=1, help="maximum ordinary make job requesters alive at once (default: 1)")
    develop_parser.add_argument("--diagnostic-stop-on-failure", action="store_true", help="stop the diagnostic cohort after a failed job, retaining every result")
    develop_parser.add_argument("--reverse-distro", choices=tuple(guest_profiles.PROFILES), help="also run this guest's manual base/run tool for another profile")
    clean_parser = commands.add_parser("clean", help="reclaim stopped working disks (and optionally cached base images) from this cache")
    clean_parser.add_argument("--include-base", action="store_true", help="also remove cached base images and ISOs from this cache")
    clean_parser.add_argument("--keep-run", action="append", default=[],
                              help="keep the named stopped working directory (repeatable, basename only)")
    arguments = parser.parse_args(argv)
    try:
        guest_profiles.selected(arguments)
    except ValueError as error:
        parser.error(str(error))
    if arguments.command == "develop":
        if arguments.reuse_stopped_overlay and arguments.resume is None:
            parser.error("--reuse-stopped-overlay requires --resume")
        if arguments.free_gib < 90 or arguments.disk_gib < 96:
            parser.error("develop needs --free-gib of at least 90 and --disk-gib of at least 96")
        if arguments.cpus < 2 or arguments.memory_mib < 2048 or arguments.stall_seconds < 60:
            parser.error("develop needs at least 2 CPUs, 2048 MiB and a stall observation window of at least 60 seconds")
        if arguments.session_budget_seconds is not None and arguments.session_budget_seconds < 300:
            parser.error("--session-budget-seconds must be at least 300")
        if arguments.diagnostic_parallelism < 1:
            parser.error("--diagnostic-parallelism must be positive")
        if arguments.diagnostic_job is not None:
            try:
                arguments.diagnostic_job = diagnostic_job_ids(arguments.diagnostic_job)
            except (OSError, ValueError) as error:
                parser.error(str(error))
            import test_job_model
            # The native checkout has SeedDesk's built-in apps, without the
            # host's configured repositories. Use the central job expansion.
            definitions, problems = test_job_model.parse_definitions(
                (ROOT / "TestJobDefinitions.json").read_bytes(),
                {path.relative_to(ROOT).as_posix(): path.read_bytes()
                 for path in ROOT.glob("apps/*/TestJobDefinitions.json")})
            if definitions is None or problems:
                parser.error("cannot read the native Test Job definitions")
            if any(identifier not in {job.id for job in definitions.jobs} for identifier in arguments.diagnostic_job):
                parser.error("each --diagnostic-job must name an existing Test Job")
            if len(set(arguments.diagnostic_job)) != len(arguments.diagnostic_job):
                parser.error("--diagnostic-job must not repeat the same job")
            if arguments.discovery or arguments.reverse_distro:
                parser.error("--diagnostic-job requires a separate run from discovery and reverse distribution checks")
    unsupported = guest_profiles.selected(arguments).seeddesk_unsupported
    if unsupported and arguments.command in ("run", "develop", "packages", "upgrade"):
        parser.error(f"{arguments.command} installs SeedDesk in the guest; {unsupported}")
    development_unsupported = guest_profiles.selected(arguments).development_unsupported
    if development_unsupported and arguments.command == "develop":
        parser.error(f"develop cannot prepare this guest: {development_unsupported}")
    if getattr(arguments, "reverse_distro", None) and guest_profiles.PROFILES[arguments.reverse_distro].seeddesk_unsupported:
        parser.error("--reverse-distro runs SeedDesk in that guest; "
                     + guest_profiles.PROFILES[arguments.reverse_distro].seeddesk_unsupported)
    if arguments.command == "packages" and guest_profiles.selected(arguments).package_scenario_backend != "pacman":
        parser.error("this guest recipe declares no native package transaction scenario driver")
    if arguments.command not in ("base", "develop", "clean") and arguments.free_gib < (40 if arguments.command == "control" else 150):
        parser.error("--free-gib must be at least 40 for control or 150 for run")
    if arguments.command == "control" and not 0 <= arguments.idle_seconds <= 24 * 60 * 60:
        parser.error("--idle-seconds must be between 0 and 86400")
    if arguments.command == "base" and arguments.disk_gib < guest_profiles.selected(arguments).minimum_disk_gib:
        parser.error(f"this profile needs --disk-gib of at least {guest_profiles.selected(arguments).minimum_disk_gib}")
    if arguments.command == "run":
        if arguments.update_notices:
            profile = guest_profiles.selected(arguments)
            if (profile.update_scenario_backend != "pacman" or not profile.update_mirror
                    or not re.fullmatch(r"https://[a-z0-9.-]+(?::[0-9]+)?", profile.update_mirror)
                    or not profile.update_prepare_steps):
                parser.error("update notices need a declared native driver, live mirror and optional-tool preparation")
            if arguments.footprint or arguments.answer_prompt or arguments.validated or arguments.installed_recovery:
                parser.error("--update-notices requires its own ordinary separate-install run without footprint, prompt, recovery or development scenarios")
        if arguments.installed_recovery:
            if guest_profiles.selected(arguments).package_scenario_backend != "pacman" or guest_profiles.selected(arguments).display_manager is None:
                parser.error("installed recovery needs a declared pacman scenario driver and a password-login recipe")
            if arguments.footprint or arguments.answer_prompt or arguments.validated:
                parser.error("--installed-recovery requires an ordinary separate-install run without footprint changes or a development gate")
        if not guest_profiles.selected(arguments).supports_uninstall and arguments.uninstall:
            parser.error("this guest profile does not support uninstall measurements")
        if arguments.footprint_reboot and not arguments.footprint:
            parser.error("--footprint-reboot requires --footprint")
        if arguments.desktop_checks_after_footprint:
            if not arguments.footprint_reboot:
                parser.error("--desktop-checks-after-footprint requires --footprint --footprint-reboot; "
                             "its disk is forked at that reboot")
            if guest_profiles.selected(arguments).display_manager is None:
                parser.error("--desktop-checks-after-footprint needs a guest recipe with a password-login recipe")
        if arguments.uninstall and not arguments.footprint:
            parser.error("--uninstall requires --footprint")
        if arguments.uninstall and not arguments.footprint_reboot:
            parser.error("--uninstall requires --footprint-reboot; reboot restores the kernel limits that uninstall deliberately never lowers")
        if arguments.footprint and arguments.answer_prompt:
            parser.error("--footprint requires the separate dependency-script step; omit --answer-prompt")

    forwarded = list(argv if argv is not None else sys.argv[1:])
    worktree = os.environ.get("SEEDDESK_MUTATOR_WORKTREE")
    active = os.environ.get("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE")
    if worktree and not active:
        if Path(worktree).resolve() != ROOT:
            parser.error("SEEDDESK_MUTATOR_WORKTREE must name this exact checkout")
        if arguments.admitted:
            parser.error("a chat hands this tool to its broker; --admitted is for a pool-owned caller")
        client = os.environ.get("SEEDDESK_MUTATOR_BUILD_CLIENT")
        if not client or not os.environ.get("SEEDDESK_MUTATOR_BUILD_SOCKET") or not os.environ.get("SEEDDESK_MUTATOR_BUILD_CREDENTIAL"):
            parser.error("fresh-install requires this chat's complete authenticated build broker environment")
        return subprocess.call([client, "--seeddesk-mutator-fresh-install-client", *forwarded], cwd=ROOT)
    if worktree and arguments.artifacts is not None:
        chosen = arguments.artifacts.resolve()
        if chosen.parent != ROOT / ".artifacts" / "fresh-install":
            parser.error("a chat's --artifacts must name a new directory directly below .artifacts/fresh-install")
    if worktree and arguments.working_directory is not None:
        if not arguments.working_directory.resolve().is_relative_to(ROOT / ".artifacts" / "fresh-install"):
            parser.error("a chat's --working-directory must lie below .artifacts/fresh-install")
    if worktree and getattr(arguments, "resume", None) is not None:
        if not arguments.resume.resolve().is_relative_to(ROOT / ".artifacts" / "fresh-install"):
            parser.error("a chat's --resume must lie below its own .artifacts/fresh-install")
    if active and (active != "1" or os.environ.get("SEEDDESK_ISOLATED_VALIDATION") != "1"):
        parser.error("the internal fresh-install broker marker is inconsistent with an isolated trusted run")
    if not arguments.admitted:
        # Heavy runs start through SDScheduler as an ad-hoc command; callers setting their own
        # priority (such as Release Gate checks) keep it, while interactive terminal runs request
        # Priority.
        priority = (
            (execution.sds.APP_TIER_MUTATOR, execution.sds.TIER_HIGH_PRIORITY)
            if not (worktree or active or os.environ.get("SEEDDESK_ISOLATED_VALIDATION")
                    or os.environ.get(execution.sds.PRIORITY_ENV)
                    or execution.sds.inside_scheduler_job())
            else None
        )
        cache_name = _sds_cache_name(arguments.cache)
        if arguments.command == "clean":
            command = [
                sys.executable, "-B", "tools/fresh-install/fresh_install.py", "--admitted", *forwarded,
            ]
            run_kwargs: dict[str, object] = {
                "kind": "check",
                "priority": priority,
                "memory_mib": 512,
                "label": "fresh-install-clean",
                "cache": cache_name,
                "local_only": True,
                "root": ROOT,
            }
        else:
            profile = guest_profiles.selected(arguments)
            guest_memory = BASE_MEMORY_MIB if arguments.command == "base" else arguments.memory_mib
            rel_artifacts = _planned_relative_artifacts(profile, arguments)
            inner_forwarded = (
                _rewrite_artifacts_option(forwarded, rel_artifacts) if rel_artifacts is not None else forwarded
            )
            command = [
                sys.executable, "-B", "tools/fresh-install/fresh_install.py", "--admitted", *inner_forwarded,
            ]
            time_limit_seconds = 8 * 3600 if arguments.command in ("develop", "run", "upgrade") else 4 * 3600
            run_kwargs = {
                "kind": "vm",
                "priority": priority,
                "memory_mib": guest_memory + 2048,
                "time_limit_seconds": time_limit_seconds,
                "label": f"fresh-install-{arguments.command}",
                "cache": cache_name,
                "local_only": True,
                "root": ROOT,
            }
            history_key = _sds_history_key(profile, arguments)
            if history_key is not None:
                run_kwargs["history_key"] = history_key
            if rel_artifacts is not None:
                run_kwargs["export_paths"] = [rel_artifacts]
                run_kwargs["export_dir"] = ROOT
                run_kwargs["export_evidence_only"] = True
        try:
            reply = execution.sds.run_adhoc(ROOT, shlex.join(command), **run_kwargs)
            request_id = int(reply["id"])
            outcome = execution.sds.follow_wait(
                request_id,
                on_line=lambda text: print(text, flush=True),
                root=ROOT,
            )
        except execution.sds.SchedulerError as error:
            print(f"fresh-install: {error}", file=sys.stderr)
            return 2
        if outcome.state != "passed" and outcome.signal_number is None and run_kwargs.get("export_paths"):
            _keep_failure_evidence(request_id, ROOT / str(run_kwargs["export_paths"][0]))
        if outcome.signal_number is not None:
            return 128 + outcome.signal_number
        if outcome.state == "cancelled":
            return 130
        if outcome.state == "passed":
            return 0
        for code in outcome.failed_exits.values():
            return code
        return 1
    return admitted_run(arguments)


#: Most of a failed run's job log kept beside its evidence: what SDScheduler
#: answers through its socket at once.
FAILED_JOB_LOG_MAX_BYTES = 512 * 1024
FAILED_JOB_LOG_PRINTED_LINES = 200


def _keep_failure_evidence(request_id: int, run_directory: Path) -> None:
    """Copy a failed or cancelled run's job log and VM artifacts into `run_directory`: SDScheduler
    stores both outside a chat's sandbox, so only this copy lets the chat read the tool's step
    output.
    """
    sds = execution.sds
    try:
        record = sds.status(request_id, root=ROOT, auto_start=False)
    except sds.SchedulerError as error:
        print(f"fresh-install: could not read the run's SDScheduler record, so its job log stays there: {error}",
              flush=True)
        return
    for entry in record.get("jobs") or ():
        job = str(entry.get("id") or "") if isinstance(entry, dict) else ""
        if not job:
            continue
        kept, text = sds.read_failed_log_text(
            ROOT, job, req_id=request_id, entry=entry,
            dest_dir=run_directory / "sdscheduler-jobs", max_bytes=FAILED_JOB_LOG_MAX_BYTES,
        )
        if text:
            print(f"The end of {job}'s log:", flush=True)
            for line in text.splitlines()[-FAILED_JOB_LOG_PRINTED_LINES:]:
                print(f"    {line}", flush=True)
        if kept is not None:
            shown = kept.relative_to(ROOT) if kept.is_relative_to(ROOT) else kept
            print(f"{job}'s log is kept at {shown}.", flush=True)
    sds.fetch_failed_vm_artifacts(
        request_id, record, run_directory / "vm-failures",
        bounded=sds.supports_feature(sds.EVIDENCE_EXPORTS_FEATURE, root=ROOT), root=ROOT,
    )


def _sds_cache_name(cache: Path) -> str:
    resolved = cache.resolve()
    if resolved == DEFAULT_CACHE.resolve():
        return "fresh-install"
    digest = hashlib.sha256(os.fspath(resolved).encode("utf-8")).hexdigest()[:16]
    return f"fresh-install-{digest}"


def _sds_history_key(profile: guest_profiles.GuestProfile, arguments: argparse.Namespace) -> str | None:
    """Stable SDScheduler history key for repeatable fresh-install workloads.

    Distinguishes distro, audio variant, subcommand and runtime-shaping flags so
    Release Gate checks and matching chat/terminal runs share history without
    mixing distinct distros, bimodal cache-hit base checks, or one-off flags.
    """
    command = arguments.command
    if command in ("clean", "inspect"):
        return None
    parts = ["fresh-install", profile.name]
    audio = getattr(arguments, "audio_provider", "stock")
    if audio != "stock":
        parts.append(audio)
    if command == "base":
        # Without --rebuild a standing base exits in ~1 s, which would distort full installs.
        if not getattr(arguments, "rebuild", False):
            return None
        parts.append("base")
    else:
        if getattr(arguments, "cpus", 4) != 4 or getattr(arguments, "memory_mib", 8 * 1024) != 8 * 1024:
            return None
        if command == "run":
            parts.append("run")
            if getattr(arguments, "validated", False):
                parts.append("validated")
            if getattr(arguments, "answer_prompt", False):
                parts.append("prompt")
            if getattr(arguments, "installed_recovery", False):
                parts.append("recovery")
            if getattr(arguments, "update_notices", False):
                parts.append("updates")
            if getattr(arguments, "uninstall", False):
                parts.append("uninstall")
            elif getattr(arguments, "footprint_reboot", False):
                parts.append("footprint-reboot")
            elif getattr(arguments, "footprint", False):
                parts.append("footprint")
            if getattr(arguments, "desktop_checks_after_footprint", False):
                parts.append("desktop")
        elif command == "packages":
            parts.append("packages")
            if getattr(arguments, "required_proxy", False):
                parts.append("proxy")
        elif command == "control":
            if getattr(arguments, "idle_seconds", 1800) != 1800:
                return None
            parts.append("control")
        elif command == "upgrade":
            parts.append("upgrade")
        elif command == "develop":
            if (getattr(arguments, "resume", None) is not None
                    or getattr(arguments, "diagnostic_job", None) is not None
                    or getattr(arguments, "session_budget_seconds", None) is not None):
                return None
            parts.append("develop")
            if getattr(arguments, "discovery", False):
                parts.append("discovery")
            reverse = getattr(arguments, "reverse_distro", None)
            if reverse:
                parts.append(f"reverse-{reverse}")
        else:
            return None
    key = "-".join(parts)
    return key if re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", key) else None


def _planned_relative_artifacts(profile: guest_profiles.GuestProfile, arguments: argparse.Namespace) -> str | None:
    if arguments.artifacts is not None:
        resolved = arguments.artifacts.resolve()
        if resolved.is_relative_to(ROOT):
            return resolved.relative_to(ROOT).as_posix()
        return None
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    return f".artifacts/fresh-install/{stamp}-{profile.artifact_prefix}{arguments.command}-{uuid.uuid4().hex[:8]}"


def _rewrite_artifacts_option(forwarded: Sequence[str], rel_artifacts: str) -> list[str]:
    cleaned: list[str] = []
    skip_next = False
    for word in forwarded:
        if skip_next:
            skip_next = False
            continue
        if word == "--artifacts":
            skip_next = True
            continue
        if word.startswith("--artifacts="):
            continue
        cleaned.append(word)
    return ["--artifacts", rel_artifacts, *cleaned]


_EVIDENCE_SKIP_SUFFIXES = frozenset({".qcow2", ".iso", ".img", ".raw", ".fd"})
_EVIDENCE_SKIP_NAMES = frozenset({".run.lock", ".attempt.json"})


def _mirror_evidence(source: Path, destination: Path) -> None:
    if source.is_symlink() or not source.is_dir():
        return
    destination.mkdir(parents=True, exist_ok=True)
    for path in sorted(source.rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        if path.name in _EVIDENCE_SKIP_NAMES or path.suffix.lower() in _EVIDENCE_SKIP_SUFFIXES:
            continue
        rel = path.relative_to(source)
        target = destination / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(target, path.read_bytes())


def _prune_sds_cache(
    sds_cache_root: Path,
    *,
    include_base: bool = False,
    keep_runs: tuple[str, ...] = (),
    working_roots: Sequence[Path] | None = None,
) -> None:
    kept = set(keep_runs)
    roots = list(working_roots) if working_roots is not None else execution.sds_cache_working_roots(sds_cache_root)
    reclaimed = 0
    seen_roots: set[Path] = set()
    for working_parent in roots:
        if working_parent.is_symlink() or not working_parent.is_dir():
            continue
        resolved_parent = working_parent.resolve()
        if resolved_parent in seen_roots:
            continue
        seen_roots.add(resolved_parent)
        for entry in sorted(working_parent.iterdir()):
            if entry.is_symlink() or not entry.is_dir() or entry.name in kept:
                continue
            with execution.run_lease(entry, blocking=False) as held:
                if not held:
                    continue
                for boot in entry.glob("seeddesk-fresh-boot-*"):
                    if boot.is_dir() and not boot.is_symlink():
                        shutil.rmtree(boot)
                for name in (*execution.WORKING_DISK_FILES, ".attempt.json"):
                    target = entry / name
                    if target.is_file() and not target.is_symlink():
                        target.unlink()
                        reclaimed += 1
            with suppress(OSError):
                (entry / ".run.lock").unlink()
            holders = entry / "..run.lock.holders"
            if holders.is_dir() and not holders.is_symlink():
                with suppress(OSError):
                    shutil.rmtree(holders)
            with suppress(OSError):
                entry.rmdir()
    removed_images = 0
    if include_base:
        images = sds_cache_root / "images"
        if images.is_dir() and not images.is_symlink():
            for profile in guest_profiles.PROFILES.values():
                with execution.cache_lock(images, profile.base_name):
                    for name in (profile.base_name, profile.base_name + ".vars.fd",
                                 profile.base_name + ".building", profile.iso_name):
                        target = images / name
                        if target.is_file() and not target.is_symlink():
                            target.unlink()
                            removed_images += 1
        artifacts = sds_cache_root / "artifacts"
        if artifacts.is_dir() and not artifacts.is_symlink():
            shutil.rmtree(artifacts)
    log(f"Reclaimed {reclaimed} working disk file(s) and {removed_images} cached base file(s) from {sds_cache_root}")


def admitted_run(arguments: argparse.Namespace) -> int:
    sds_cache_root = execution.sds_cache_dir()
    if arguments.command == "clean":
        execution.require_admission()
        keep_runs = tuple(Path(name).name for name in getattr(arguments, "keep_run", ()) if name)
        if sds_cache_root is not None:
            _prune_sds_cache(sds_cache_root, include_base=arguments.include_base, keep_runs=keep_runs)
        else:
            execution.cleanup_stopped(ROOT)
        return 0
    profile = guest_profiles.selected(arguments)
    directory = working = None
    started = datetime.datetime.now(datetime.timezone.utc).isoformat()
    status, verdict, error = 1, "failed", None
    owned = ExitStack()
    measured = []
    storage = {}
    prior_term = signal.getsignal(signal.SIGTERM)

    def interrupted(signum, frame):
        raise KeyboardInterrupt("fresh-install was cancelled")

    try:
        execution.require_admission()
        execution.cleanup_stopped(ROOT)
        working_parent: Path | None = None
        if sds_cache_root is not None:
            arguments.cache = sds_cache_root / "images"
            arguments.cache.mkdir(parents=True, exist_ok=True)
            working_parent = execution.sds_cache_working_root(sds_cache_root)
            assert working_parent is not None
            working_parent.mkdir(parents=True, exist_ok=True)
            for root_dir in execution.sds_cache_working_roots(sds_cache_root):
                if root_dir.is_dir() and not root_dir.is_symlink():
                    execution.cleanup_working(root_dir)
            for attr in ("resume", "source_artifacts"):
                candidate_ref = getattr(arguments, attr, None)
                if candidate_ref is not None and not candidate_ref.exists():
                    cached_ref = sds_cache_root / "artifacts" / candidate_ref.name
                    if cached_ref.is_dir():
                        if attr == "resume":
                            arguments.resume_display = candidate_ref
                        setattr(arguments, attr, cached_ref)
        directory = artifacts_for(profile.artifact_prefix + arguments.command, arguments.artifacts)
        arguments.artifact_directory = directory
        requested_working = arguments.working_directory
        if requested_working is None and working_parent is not None:
            requested_working = working_parent / directory.name
        working = execution.working_for(directory, requested_working, keep=getattr(arguments, "keep", False))
        arguments.working_directory = working
        log(f"Working directory: {working}")
        owned.enter_context(execution.run_lease(working))
        execution.report(directory / "summary.json", mode=arguments.command, profile=profile.name,
                         verdict="running", status=None, started=started, keep=getattr(arguments, "keep", False),
                         working_directory=str(working), image=profile.base_name,
                         differs_from_stock=list(profile.differs_from_stock))
        signal.signal(signal.SIGTERM, interrupted)
        required = 40 if arguments.command == "base" else arguments.free_gib
        measured = execution.disk_preflight(arguments.cache, directory, arguments.command, required, working=working)
        execution.report(directory / "summary.json", mode=arguments.command, profile=profile.name,
                         verdict="running", status=None, started=started, disk_admission=measured)
        # An installed base must remain unchanged throughout every overlay's
        # use. Base publication is exclusive; independent control/run guests
        # hold shared leases. ISO downloads and key creation have their own lock.
        with execution.cache_lock(arguments.cache, profile.base_name, shared=arguments.command != "base"):
            try:
                if arguments.command == "upgrade":
                    import upgrade_guest
                    status = upgrade_guest.run(arguments)
                elif arguments.command == "develop":
                    import develop_guest
                    status = develop_guest.run(arguments)
                elif arguments.command == "inspect":
                    import inspect_guest
                    status = inspect_guest.run(sys.modules[__name__], arguments)
                else:
                    status = base(arguments) if arguments.command == "base" else run(arguments)
            finally:
                # base()/run() have stopped their QEMU processes on every exit.
                # The cache lease still protects the base while it is measured.
                image = arguments.cache / profile.base_name
                try:
                    storage = execution.disk_usage({
                        "iso": getattr(arguments, "iso", None) or arguments.cache / profile.iso_name,
                        "base_image": image,
                        "base_firmware": image.with_suffix(image.suffix + ".vars.fd"),
                        "building_image": image.with_suffix(image.suffix + ".building"),
                        "guest_image": working / execution.GUEST_DISK,
                        "guest_firmware": working / (execution.GUEST_DISK + execution.FIRMWARE_SUFFIX),
                    })
                except OSError as caught:
                    storage = {"error": str(caught)}
        verdict = "passed" if status == 0 else getattr(arguments, "measurement_verdict", "failed")
    except KeyboardInterrupt as caught:
        status, verdict, error = 130, "interrupted", str(caught) or "interrupted"
    except Exception as caught:
        error = str(caught)
        if isinstance(caught, execution.HostUnavailable) or (
                isinstance(caught, OSError) and caught.errno in (errno.ENOSPC, errno.EDQUOT)):
            status = 78
            error = "SeedDesk host unusable: " + error
        print(f"Fresh-install test: {error}", file=sys.stderr)
    finally:
        try:
            signal.signal(signal.SIGTERM, prior_term)
            if directory is not None:
                execution.report(directory / "summary.json", mode=arguments.command, profile=profile.name,
                                 verdict=verdict, status=status, started=started, error=error,
                                 disk_admission=measured, disk_usage=storage, keep=getattr(arguments, "keep", False))
                if sds_cache_root is not None:
                    with suppress(OSError):
                        _mirror_evidence(directory, sds_cache_root / "artifacts" / directory.name)
                if status != 0 and os.environ.get("SEEDDESK_JOB_ID"):
                    vm_artifacts = ROOT / "tests" / "vm" / "artifacts"
                    if vm_artifacts.is_dir() and not vm_artifacts.is_symlink():
                        with suppress(OSError):
                            _mirror_evidence(directory, vm_artifacts / directory.name)
                log(f"Artifacts: {directory}")
        finally:
            owned.close()
            if working is not None:
                execution.cleanup_working(working)
    return status



if __name__ == "__main__":
    raise SystemExit(main())
