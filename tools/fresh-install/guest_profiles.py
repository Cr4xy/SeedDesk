"""
Pinned guest recipes, independent of host distro (Mint's names/commands are deliberately original).
Each recipe writes SSHD_LOGIN_DROP_IN before sshd starts so forwarded loopback SSH accepts only the
tool's key.
"""

import base64
from dataclasses import dataclass, replace
from pathlib import Path, PurePosixPath
import shlex
import sys

_VM_HARNESS = str(Path(__file__).resolve().parents[2] / "tests/vm")
if _VM_HARNESS not in sys.path:
    sys.path.append(_VM_HARNESS)

from vm_acceptance.guest_facts import (  # noqa: E402
    SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT, SSHD_REFUSED_LOGINS,
)


def sshd_login_drop_in_command(root: str = "") -> str:
    """
    Shell command run as root to atomically install SSHD_LOGIN_DROP_IN below root (creating
    sshd_config.d if needed).
    sshd reads it on first start, and every booted check verifies effective settings via sshd -T.
    """
    path = root + SSHD_LOGIN_DROP_IN
    directory = root + str(PurePosixPath(SSHD_LOGIN_DROP_IN).parent)
    encoded = base64.b64encode(SSHD_LOGIN_DROP_IN_TEXT.encode()).decode("ascii")
    return (f"mkdir -p {directory} && printf %s {encoded} | base64 -d > {path}.new && "
            f"chmod 0644 {path}.new && mv -f -- {path}.new {path}")


def sshd_refuses_passwords(effective: str) -> bool:
    names = {line.split()[0] for line in SSHD_REFUSED_LOGINS}
    observed = sorted(line.strip().lower() for line in effective.splitlines()
                      if line.strip() and line.split()[0].lower() in names)
    return observed == sorted(SSHD_REFUSED_LOGINS)


@dataclass(frozen=True)
class StockJob:
    """A job the stock system runs on its own clock, and why the test holds it or leaves it alone.

    `manager` is the systemd manager of a unit, or "setting" for a program's own documented setting, which `apply`
    sets and `check` reads; an answer in `refused` means it is not in effect.
    """
    name: str
    reason: str
    manager: str = "system"
    apply: tuple[str, ...] = ()
    check: tuple[str, ...] = ()
    refused: tuple[str, ...] = ()
    account: bool = False


@dataclass(frozen=True)
class StockHolds:
    """What stands still between the snapshots. SeedDesk may use a stock service, so only what starts one by the
    clock is held, never the service itself."""
    held: tuple[StockJob, ...]
    left_alone: tuple[StockJob, ...]


TEMPORARY_FILES = "systemd clears old temporary files with it; SeedDesk keeps session files there, so the check must see this run."
EVERYWHERE_LEFT_ALONE = (
    StockJob("systemd-tmpfiles-clean.timer", TEMPORARY_FILES),
    StockJob("systemd-tmpfiles-clean.timer", TEMPORARY_FILES, "user"),
    StockJob("fwupd.service", "SeedDesk's Settings asks this service about firmware; only its refresh timer is held."),
    StockJob("packagekit.service", "Package transactions, the installer's among them, start it through stock hooks."),
)
DEBIAN_HELD = (
    StockJob("apt-daily.timer", "Refreshes the package lists."),
    StockJob("apt-daily-upgrade.timer", "Runs unattended-upgrades, which installs packages."),
    StockJob("anacron.timer", "Starts anacron every hour."),
    StockJob("anacron.service", "Starts at boot and runs the daily, weekly and monthly jobs that are due."),
    StockJob("dpkg-db-backup.timer", "Copies the package database."),
    StockJob("e2scrub_all.timer", "Checks file systems and may create snapshots."),
    StockJob("fstrim.timer", "Trims file systems."),
    StockJob("fwupd-refresh.timer", "Downloads firmware metadata."),
    StockJob("logrotate.timer", "Rotates logs and records it."),
    StockJob("man-db.timer", "Rebuilds the manual page index."),
    StockJob("motd-news.timer", "Downloads the login message."),
)
DEBIAN_LEFT_ALONE = (
    *EVERYWHERE_LEFT_ALONE,
    StockJob("cron.service", "Its stock entries do nothing while systemd and anacron are installed."),
)
LAUNCHPADLIB = StockJob("launchpadlib-cache-clean.timer", "Deletes old files from the account's cache.", "user")


# Stock systems let SysRq do little: Fedora and Arch set 16, Ubuntu and Mint
# 176. This adds only the log level (2) and the task dumps (8) to those. Not 1,
# everything, because a SeedDesk that set 1 would then leave no difference.
# systemd (252 and later) reads the setting from the virtual firmware, so no
# installed file changes.
TASK_STATE_CREDENTIAL = "io.systemd.credential:sysctl.extra=kernel.sysrq=186"
TASK_STATE_DIFFERENCE = ("kernel.sysrq is 186, set through the virtual firmware, so that a guest that does not finish "
                         "booting can still be asked what its tasks wait for.")


@dataclass(frozen=True)
class GuestProfile:
    name: str
    description: str
    iso_name: str
    iso_url: str
    iso_sha256: str
    base_name: str
    package_backend: str
    installer: str
    stock_steps: tuple[tuple[str, str, str], ...]
    package_inventory: str
    first_installation: tuple[str, ...]
    boot_members: tuple[str, ...]
    boot_kernel: str
    boot_initrd: str
    first_boot_message: str
    missing_setup_message: str
    first_boot_script: str = ""
    wait_first_boot_marker: bool = True
    base_checks: tuple[tuple[str, str, bool], ...] = ()
    dependency_command: str = "cd SeedDesk && /bin/sh root/setup.sh --install-only --development"
    launch_command: str = "cd SeedDesk && make {launch}"
    dependency_confirmations: tuple[tuple[bytes, bytes, int], ...] = ()
    package_review_steps: tuple[tuple[str, str, str], ...] = ()
    supports_uninstall: bool = True
    uefi: bool = False
    installer_prepare_command: str = "true"
    medium_date: str | None = None
    package_snapshot: str | None = None
    artifact_prefix: str = ""
    install_description: str = "Linux Mint"
    iso_size_gib: int = 3
    base_command: str = "base"
    # What the harness changed in this guest that a person's computer does
    # not have, beyond its account, SSH and serial console.
    differs_from_stock: tuple[str, ...] = (TASK_STATE_DIFFERENCE,)
    record_recipe: bool = False
    probe_packages: tuple[str, ...] = ()
    orphan_review: bool = False
    minimum_disk_gib: int = 1
    run_expected: bool = True
    # Whose login screen desktop_checks.py prepares for the login after a
    # reboot; None skips that check, naming why.
    display_manager: str | None = None
    # That display manager's configuration file, where its location differs
    # by distribution: GDM's is /etc/gdm3/custom.conf on Debian and Ubuntu,
    # /etc/gdm/custom.conf on Fedora.
    display_manager_configuration: str | None = None
    installer_source: str | None = None
    login_screen_keys: tuple[tuple[str, ...], ...] = ()
    stock_package_locks: tuple[str, ...] = ()
    stock_snap_socket: str | None = None
    stock_control_steps: tuple[tuple[str, str, str], ...] = ()
    stock_holds: StockHolds = StockHolds((), ())
    # Files below the account's home that the stock desktop writes once, some time after a login. The session
    # measured as the baseline waits for them: a later first write would look like SeedDesk's.
    stock_first_writes: tuple[str, ...] = ()
    installer_audio: str | None = None
    audio_variants: tuple[str, ...] = ()
    development_steps: tuple[tuple[str, str, str], ...] = (
        ("development overlay tools", "development-overlay-tools",
         "DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 install --yes cloud-guest-utils e2fsprogs"),
    )
    # Manual transaction diagnostics require a native driver declared by the
    # recipe. An absent driver refuses the mode before a guest is started.
    package_scenario_backend: str | None = None
    # Manual rolling-update diagnostics require live mirror and preparation
    # facts. They change only a disposable run, never the pinned installed base.
    update_scenario_backend: str | None = None
    update_mirror: str | None = None
    update_prepare_steps: tuple[tuple[str, str, str], ...] = ()
    # Why modes that install SeedDesk refuse this guest: SeedDesk has no host
    # profile for it yet. None where SeedDesk supports the distribution.
    seeddesk_unsupported: str | None = None
    # Read-only command whose output retains every mandatory access-control
    # denial the guest recorded across all its boots. It runs as root at the
    # end of every run, failed or not; None where the recipe has no such policy.
    access_denials_command: str | None = None
    # Read-only native evidence (title, log_name, command, as_root), never recorded by control.
    # Pre-upgrade steps run while the pinned base still has pending upgrades. Installed steps run after
    # the desktop checks outside footprint mode, and on the desktop-checks branch of a footprint run:
    # some leave package-manager caches in the account's home.
    pre_upgrade_evidence_steps: tuple[tuple[str, str, str, bool], ...] = ()
    installed_evidence_steps: tuple[tuple[str, str, str, bool], ...] = ()
    # What a footprint run reads from SeedDesk running on VT9 before it measures that state: only
    # commands that write nothing in the guest.
    running_evidence_steps: tuple[tuple[str, str, str, bool], ...] = ()
    # The same kind of evidence, read in the display manager's login after
    # the reboot.
    login_evidence_steps: tuple[tuple[str, str, str, bool], ...] = ()
    # Record the screen with sound through SeedDesk's snipping tool, in the
    # non-footprint run or on a footprint run's desktop-checks branch; only
    # that guest then gets a sound card. See fresh_install.py.
    recording_evidence: bool = False
    # Why develop alone refuses this guest before admission. None where the
    # development overlay can grow the recipe's installed root.
    development_unsupported: str | None = None
    # Where the installer medium's upstream keeps the same bytes once it moves
    # them out of `iso_url`'s tree; tried in order when that tree no longer has it.
    iso_archive_urls: tuple[str, ...] = ()


APT_MIRROR_SYNC_ATTEMPTS = 12
APT_MIRROR_SYNC_WAIT_SECONDS = 30
APT_MIRROR_SYNC_MARKER = "Mirror sync in progress?"
APT_STALE_INDEX_ATTEMPTS = 4


def apt_update_waiting_for_mirror_sync(
    wait_seconds: int = APT_MIRROR_SYNC_WAIT_SECONDS,
    attempts: int = APT_MIRROR_SYNC_ATTEMPTS,
) -> str:
    """
    Refresh apt lists, retrying up to attempts (default 12, pause 30 s) while APT exits 100 with a
    mirror-sync size/hash mismatch.
    Any other apt-get error fails immediately with its exit status.
    """
    return (
        f"for attempt in $(seq {attempts}); do "
        "LC_ALL=C apt-get -o DPkg::Lock::Timeout=600 update > /tmp/seeddesk-apt-update.log 2>&1; "
        "status=$?; cat /tmp/seeddesk-apt-update.log; "
        "if [ \"$status\" -eq 0 ]; then rm -f /tmp/seeddesk-apt-update.log; exit 0; fi; "
        f"if ! grep -qF {shlex.quote(APT_MIRROR_SYNC_MARKER)} /tmp/seeddesk-apt-update.log; then "
        "rm -f /tmp/seeddesk-apt-update.log; exit \"$status\"; fi; "
        f"if [ \"$attempt\" -eq {attempts} ]; then rm -f /tmp/seeddesk-apt-update.log; exit \"$status\"; fi; "
        f"echo \"APT mirror sync in progress (attempt $attempt of {attempts}); trying again in {wait_seconds} s.\"; "
        f"sleep {wait_seconds}; done"  # sleep: exempt an apt mirror sync announces nothing; wait briefly and retry
    )


def _apt_retrying_stale_index(arguments: str, operation: str, log: str, wait_seconds: int, attempts: int) -> str:
    """
    Run one apt-get transaction, refreshing lists and retrying up to attempts times if a mirror rotated
    packages after the lists were read (APT's 404 for an archive together with its "Unable to fetch some archives").
    Any other apt-get failure, and a failed refresh, exits immediately with its status.
    """
    refresh = apt_update_waiting_for_mirror_sync(wait_seconds=wait_seconds)
    return (
        f"for stale_attempt in $(seq {attempts}); do "
        f"LC_ALL=C DEBIAN_FRONTEND=noninteractive apt-get {arguments} > {log} 2>&1; "
        f"status=$?; cat {log}; "
        f"if [ \"$status\" -eq 0 ]; then rm -f {log}; exit 0; fi; "
        f"if ! grep -qE '^E: Failed to fetch .* 404([[:space:]]|$)' {log} "
        f"|| ! grep -qF 'E: Unable to fetch some archives' {log}; then "
        f"rm -f {log}; exit \"$status\"; fi; "
        f"rm -f {log}; "
        f"if [ \"$stale_attempt\" -eq {attempts} ]; then exit \"$status\"; fi; "
        f"echo \"APT archive vanished (404) during {operation} (attempt $stale_attempt of {attempts}); "
        f"refreshing package lists in {wait_seconds} s.\"; "
        f"sleep {wait_seconds}; "  # sleep: exempt a mirror archive rotation announces nothing; wait briefly before refreshing lists
        f"({refresh}) || exit $?; done"
    )


def apt_full_upgrade_retrying_stale_index(
    wait_seconds: int = APT_MIRROR_SYNC_WAIT_SECONDS,
    attempts: int = APT_STALE_INDEX_ATTEMPTS,
) -> str:
    return _apt_retrying_stale_index(
        "-o DPkg::Lock::Timeout=600 -o Acquire::Retries=5 -o Dpkg::Options::=--force-confdef "
        "-o Dpkg::Options::=--force-confold full-upgrade --yes",
        "full-upgrade", "/tmp/seeddesk-apt-upgrade.log", wait_seconds, attempts)


# Ubuntu's apt-daily-upgrade.timer can start unattended-upgrades as soon as the guest boots, which then holds dpkg's
# lock for longer than any package step waits. A runtime mask lasts until the reboot that ends the stock steps; the
# profile's stock_holds keep these timers off after it. A run already under way is never killed, since dpkg may be in
# the middle of a package: both services are oneshots, so a unit ordered after them starts when their run has ended.
APT_BACKGROUND_JOBS = ("apt-daily", "apt-daily-upgrade")
QUIET_APT_BACKGROUND_JOBS = (
    f"systemctl mask --runtime --now {' '.join(job + '.timer' for job in APT_BACKGROUND_JOBS)} && "
    f"systemd-run --quiet --wait {' '.join(f'--property=After={job}.service' for job in APT_BACKGROUND_JOBS)} true")


def apt_install_retrying_stale_index(
    *packages: str,
    options: str = "-o DPkg::Lock::Timeout=600",
    wait_seconds: int = APT_MIRROR_SYNC_WAIT_SECONDS,
    attempts: int = APT_STALE_INDEX_ATTEMPTS,
) -> str:
    return _apt_retrying_stale_index(f"{options} install --yes {shlex.join(packages)}", "install",
                                     "/tmp/seeddesk-apt-install.log", wait_seconds, attempts)


# Evolution's data server writes its two empty lists in the first or a later session; kept runs hold them in the
# baseline or one to three boots after it.
EVOLUTION_FIRST_WRITES = tuple(f".local/share/evolution/{kind}/system/{kind}.ics" for kind in ("calendar", "tasks"))

MINT = GuestProfile(
    name="mint", description="Linux Mint 22.3 Cinnamon", stock_first_writes=EVOLUTION_FIRST_WRITES,
    stock_holds=StockHolds((
        *DEBIAN_HELD, LAUNCHPADLIB,
        StockJob("plocate-updatedb.timer", "Rebuilds the file search database."),
        StockJob("com.linuxmint.updates refresh-schedule-enabled", "Mint Update Manager refreshes the package lists every two hours.",
                 "setting", account=True, refused=("true",),
                 apply=("gsettings", "set", "com.linuxmint.updates", "refresh-schedule-enabled", "false"),
                 check=("gsettings", "get", "com.linuxmint.updates", "refresh-schedule-enabled")),
    ), DEBIAN_LEFT_ALONE),
    stock_control_steps=(("stock GStreamer registry", "stock-gstreamer-registry",
        "umask; python3 -B -c \"import gi; gi.require_version('Gst', '1.0'); from gi.repository import Gst; Gst.init(None); print(len(Gst.Registry.get().get_plugin_list()))\""),),
    iso_name="linuxmint-22.3-cinnamon-64bit.iso",
    # rolling by design: Linux Mint keeps installers only for supported releases, on its own server and every
    # mirror; when this one disappears, pin the current release (docs/agents/reference/FRESH_INSTALL.md).
    iso_url="https://mirrors.edge.kernel.org/linuxmint/stable/22.3/linuxmint-22.3-cinnamon-64bit.iso",
    iso_sha256="a081ab202cfda17f6924128dbd2de8b63518ac0531bcfe3f1a1b88097c459bd4",
    base_name="linuxmint-22.3-cinnamon-key-ssh-installed.qcow2",
    package_backend="dpkg", installer="ubiquity", display_manager="lightdm",
    stock_package_locks=("/var/lib/dpkg/lock", "/var/lib/dpkg/lock-frontend",
                         "/var/lib/apt/lists/lock", "/var/cache/apt/archives/lock"),
    first_boot_script="""#!/bin/sh
set -eu
stage='starting SSH setup'
trap 'status=$?; if [ "$status" -ne 0 ]; then printf "{serial_failure}first-boot: %s (exit %s)\\n" "$stage" "$status"; fi' EXIT
# This runs once, before the cached image is sealed. The unit sends all output
# to ttyS0, including apt's reason for a failure.
stage='refreshing package lists'
printf 'First boot: %s\\n' "$stage"
updated=false
for attempt in 1 2 3 4 5 6; do
    if apt-get -o DPkg::Lock::Timeout=600 -o Acquire::Retries=5 -o APT::Update::Error-Mode=any update; then
        updated=true
        break
    fi
    if [ "$attempt" -lt 6 ]; then
        sleep 10  # sleep: exempt a package mirror that refused the update announces nothing; ask again
    fi
done
[ "$updated" = true ]
stage='refusing SSH passwords'
printf 'First boot: %s\\n' "$stage"
{sshd_login_drop_in}
stage='installing openssh-server'
printf 'First boot: %s\\n' "$stage"
DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 -o Acquire::Retries=5 install --yes openssh-server
stage='starting SSH'
printf 'First boot: %s\\n' "$stage"
systemctl enable --now ssh.service
systemctl is-active --quiet ssh.service
stage='disabling the one-time setup service'
systemctl disable {first_boot_unit}
printf '{first_boot_ready}\\n'
""",
    stock_steps=(
        ("quiet apt's background jobs", "stock-package-service", QUIET_APT_BACKGROUND_JOBS),
        ("apt update", "apt-update", apt_update_waiting_for_mirror_sync()),
        ("apt full upgrade", "apt-full-upgrade", apt_full_upgrade_retrying_stale_index()),
        ("git and make", "git-and-make", apt_install_retrying_stale_index("git", "make")),
    ),
    package_inventory="dpkg-query -W -f='${Package}\\t${Version}\\n'",
    first_installation=("sudo apt update", "sudo apt install git make", "git clone <repository> SeedDesk && cd SeedDesk",
                        "sudo make run-fast ARGS=--install-only", "sudo make run-fast"),
    boot_members=("casper/vmlinuz", "casper/initrd.lz", "boot/grub/grub.cfg"),
    boot_kernel="vmlinuz", boot_initrd="initrd.lz",
    first_boot_message="Starting the installed system once, which installs the SSH server.",
    missing_setup_message="the installer finished, but its setup step never reported completion: Ubiquity did "
                          "not run ubiquity/success_command, or the command could not start. "
                          "See {serial_log} and the kept disk's /var/log/installer",
    probe_packages=("python3-dbus", "python3-gi", "python3-gst-1.0", "gir1.2-gstreamer-1.0", "gir1.2-gst-plugins-base-1.0",
                    "gstreamer1.0-pipewire", "gstreamer1.0-plugins-base"),
    package_review_steps=(("apt autoremove simulation", "apt-autoremove",
                           "DEBIAN_FRONTEND=noninteractive apt-get -s -o DPkg::Lock::Timeout=600 autoremove --purge"),),
)

# Published checksum: https://archive.archlinux.org/iso/2025.09.01/sha256sums.txt
# The ISO's arch/pkglist.x86_64.txt pins archinstall 3.0.9-1. Its JSON schema
# and KDE/SDDM selections were checked against upstream's 3.0.9 sources.
ARCH = GuestProfile(
    name="arch", description="Arch Linux (2025.09.01 ISO, 2026.10.05 packages) KDE Plasma / SDDM",
    iso_name="archlinux-2025.09.01-x86_64.iso",
    iso_url="https://archive.archlinux.org/iso/2025.09.01/archlinux-2025.09.01-x86_64.iso",
    iso_sha256="961002fab836819b599e770aa25ff02bff1697d1d051140062066a5ff47d6712",
    base_name="archlinux-2025.09.01-packages-2026.10.05-plasma-key-ssh-installed.qcow2",
    package_backend="pacman", installer="archinstall", uefi=True, display_manager="sddm",
    installer_audio="pipewire", audio_variants=("pulseaudio",),
    development_steps=(("development overlay tools", "development-overlay-tools",
        "pacman --color never -Syu --needed --noconfirm cloud-guest-utils e2fsprogs"),),
    package_scenario_backend="pacman",
    # rolling by design: the update scenario installs whatever Arch publishes today.
    update_scenario_backend="pacman", update_mirror="https://geo.mirror.pkgbuild.com",
    update_prepare_steps=(("optional native update tools", "update-tools",
        "pacman --color never -Syu --needed --noconfirm pacman-contrib fakeroot"),),
    medium_date="2025.09.01", package_snapshot="2026/10/05", run_expected=True,
    installer_prepare_command="pacman --color never -Sy --needed --noconfirm archlinux-keyring",
    dependency_confirmations=((b":: Proceed with installation? [Y/n]", b"y\n", 2),),
    artifact_prefix="arch-", install_description="Arch Linux", iso_size_gib=1,
    # Plasma counts its starts: half a minute into the fifth one (the base's, this guest's first boot, the updated
    # stock and the two more stock sessions) KUserFeedback records its reminder. Bluetooth's settings come by the fourth.
    stock_first_writes=(".config/KDE/UserFeedback.conf", ".config/bluedevilglobalrc"),
    base_command="--distro arch base", record_recipe=True, orphan_review=True, minimum_disk_gib=32,
    probe_packages=("python-dbus", "python-gobject", "gst-python", "gstreamer", "gst-plugins-base-libs",
                    "gst-plugin-pipewire", "gst-plugins-base"),
    stock_holds=StockHolds((
        StockJob("archlinux-keyring-wkd-sync.timer", "Refreshes the package signing keys."),
        StockJob("fstrim.timer", "Trims file systems."),
        StockJob("shadow.timer", "Checks the account databases daily."),
    ), (
        *EVERYWHERE_LEFT_ALONE,
        StockJob("drkonqi-coredump-cleanup.timer", "Plasma tidies its records of crashes, which the check itself watches.", "user"),
        StockJob("org.kde.discover.notifier.desktop", "Starts at login, not by a clock, and only tells the person about updates.", "autostart"),
    )),
    stock_steps=(("pacman upgrade, git and make", "pacman-upgrade", "pacman --color never -Syu --needed --noconfirm git make"),),
    package_inventory="pacman --color never -Q",
    first_installation=("sudo pacman --color never -Syu --needed --noconfirm git make", "git clone <repository> SeedDesk && cd SeedDesk",
                        "sudo make run-fast ARGS=--install-only", "sudo make run-fast"),
    boot_members=("arch/boot/x86_64/vmlinuz-linux", "arch/boot/x86_64/initramfs-linux.img"),
    boot_kernel="vmlinuz-linux", boot_initrd="initramfs-linux.img",
    first_boot_message="Starting the installed system once, which verifies SSH, sudo and its graphical session.",
    missing_setup_message="the installer finished, but its setup step never reported completion: "
                          "see {serial_log} and the kept disk's /var/log/installer",
    wait_first_boot_marker=False, supports_uninstall=True,
    base_checks=(("verify-sudo", "true", True),
                 ("verify-wheel", "id -nG | tr ' ' '\\n' | grep -qx wheel", False),
                 ("verify-display-manager", "systemctl is-active --quiet sddm.service", False)),
)

# Published checksum: https://old-releases.ubuntu.com/releases/24.04.2/SHA256SUMS
# The desktop source is selected explicitly, never a server image with a
# desktop added later. Package operations use the existing Noble dpkg recipe.
UBUNTU = replace(
    MINT, name="ubuntu", description="Ubuntu 24.04.2 GNOME / GDM",
    iso_name="ubuntu-24.04.2-desktop-amd64.iso",
    iso_url="https://old-releases.ubuntu.com/releases/24.04.2/ubuntu-24.04.2-desktop-amd64.iso",
    iso_sha256="d7fe3d6a0419667d2f8eff12796996328daa2d4f90cd9f87aa9371b362f987bf",
    base_name="ubuntu-24.04.2-gnome-gdm-key-ssh-installed.qcow2",
    installer="subiquity", installer_source="ubuntu-desktop", display_manager="gdm",
    display_manager_configuration="/etc/gdm3/custom.conf",
    login_screen_keys=(("ret",),), stock_snap_socket="/run/snapd.socket",
    stock_holds=StockHolds((
        *DEBIAN_HELD, LAUNCHPADLIB,
        # https://snapcraft.io/docs/managing-updates: installed snaps keep their revision; a week outlasts any run.
        StockJob("snap refresh --hold", "snapd updates installed snaps within every six-hour window.", "setting",
                 apply=("sh", "-c", "snap wait system seed.loaded && snap refresh --hold=168h"),
                 check=("snap", "get", "system", "refresh.hold"), refused=("",)),
        StockJob("snapd.snap-repair.timer", "Downloads and runs repairs for snapd."),
        # snapd enables its timer for every account and again in this one, and this command undoes both.
        StockJob("snap stop --disable firmware-updater.firmware-notifier", "Its timer starts a snap that then creates its data folder.", "setting",
                 refused=("enabled", "enabled-runtime", ""),
                 apply=("snap", "stop", "--disable", "--users=all", "firmware-updater.firmware-notifier"),
                 check=("sh", "-c", "systemctl --user --machine=seedtest@.host is-enabled snap.firmware-updater.firmware-notifier.timer || true")),
        StockJob("apport-autoreport.timer", "Uploads crash reports."),
        StockJob("sysstat-collect.timer", "Records activity every ten minutes."),
        StockJob("sysstat-summary.timer", "Summarizes that record daily."),
        StockJob("ua-timer.timer", "Updates Ubuntu Pro's state and messages."),
        StockJob("update-notifier-download.timer", "Retries failed package data downloads."),
        StockJob("update-notifier-motd.timer", "Updates the release message."),
    ), (
        *DEBIAN_LEFT_ALONE,
        StockJob("update-notifier.desktop", "Starts at login, not by a clock, and only tells the person about updates.", "autostart"),
    )),
    uefi=True, record_recipe=True, medium_date="24.04.2", artifact_prefix="ubuntu-",
    install_description="Ubuntu", iso_size_gib=6, minimum_disk_gib=32,
    boot_members=("casper/vmlinuz", "casper/initrd", "casper/install-sources.yaml"),
    boot_kernel="vmlinuz", boot_initrd="initrd", first_boot_script="",
    wait_first_boot_marker=False, base_command="--distro ubuntu base",
    first_boot_message="Starting the installed Ubuntu desktop to verify SSH, sudo and GDM.",
    missing_setup_message="the installer finished without its setup completion marker; see {serial_log} and /var/log/installer",
    base_checks=(("verify-sudo", "true", True),
                 ("verify-display-manager", "systemctl is-active --quiet gdm.service", False),
                 ("verify-desktop-packages", "dpkg-query -W gdm3 gnome-shell ubuntu-desktop", False)),
    stock_steps=MINT.stock_steps + (("initialize stock firmware service", "stock-fwupd",
                                    "systemctl start fwupd.service && systemctl is-active --quiet fwupd.service"),),
)

# Signed checksum: https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/iso/Fedora-Everything-44-1.7-x86_64-CHECKSUM
# Its signature verifies against the Fedora 44 key 36F6 12DC F27F 7D1A 48A8
# 35E4 DBFC F71C 6D9F 90A6 that https://fedoraproject.org/security publishes.
# The Workstation Live ISO's installer reads no kickstart, so the unmodified
# Everything netinstall ISO installs the Workstation environment group instead.
# SeedDesk's login gives the account's programs its default context, as
# pam_selinux would, not the service domain its units start in. Fedora's
# targeted policy maps every account to unconfined_u, whose logins run in
# unconfined_t.
SELINUX_ACCOUNT_CONTEXT_CHECK = (
    "ps -u seedtest -o label=,pid=,args=; ps -u seedtest -o label=,comm= | awk '$2 ~ /^seeddesk/ "
    "{ count++; if ($1 !~ /^unconfined_u:unconfined_r:unconfined_t:/) outside++ } END "
    "{ print count + 0 \" SeedDesk programs, \" outside + 0 \" outside unconfined_t\"; exit !(count > 0 && outside == 0) }'")
SELINUX_ACCOUNT_CONTEXT_STEP = ("SeedDesk's programs run in the account's SELinux context", "seeddesk-selinux-context",
                                SELINUX_ACCOUNT_CONTEXT_CHECK, False)


def dnf_waiting_for_lock(arguments: str, wait_seconds: int = 60, attempts: int = 30) -> str:
    """
    Run a stock dnf transaction, retrying up to attempts (default 30, 60 s apart) on "Failed to
    obtain rpm transaction lock" (e.g., from PackageKit).
    dnf keeps downloaded packages across failed transactions; any other failure exits immediately.
    """
    return (f"for attempt in $(seq {attempts}); do dnf --assumeyes {arguments} > /tmp/seeddesk-dnf.log 2>&1; "
            "status=$?; cat /tmp/seeddesk-dnf.log; test $status -eq 0 && exit 0; "
            "grep -q 'Failed to obtain rpm transaction lock' /tmp/seeddesk-dnf.log || exit $status; "
            f"echo \"Another rpm transaction holds the lock; trying again in {wait_seconds} s.\"; sleep {wait_seconds}; done; exit 1")


FEDORA = GuestProfile(
    name="fedora", description="Fedora Workstation 44 GNOME / GDM", stock_first_writes=EVOLUTION_FIRST_WRITES,
    iso_name="Fedora-Everything-netinst-x86_64-44-1.7.iso",
    iso_url="https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/iso/Fedora-Everything-netinst-x86_64-44-1.7.iso",
    # Fedora moves releases/44 here, unchanged, after Fedora 44's end of life.
    iso_archive_urls=("https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Everything/x86_64/iso/Fedora-Everything-netinst-x86_64-44-1.7.iso",),
    iso_sha256="bd285201494dd0ba09b54d05ac707de1401668b8512a573edb5922dcf9d7067e",
    base_name="fedora-44-workstation-gdm-console-size-key-ssh-installed.qcow2",
    differs_from_stock=(TASK_STATE_DIFFERENCE,
        "The kernel command line gives systemd the console's size, so systemd never asks the terminal for it. "
        "Stock Fedora asks, and with a serial console that can hang its boot."),
    package_backend="rpm", installer="anaconda", uefi=True, display_manager="gdm",
    display_manager_configuration="/etc/gdm/custom.conf",
    login_screen_keys=(("ret",),),
    # auditd keeps /var/log/audit across reboots, so one search at the end
    # covers installation, every session, reboot and uninstall. ausearch exits
    # 1 when nothing matches; the log keeps its status and SELinux's mode.
    access_denials_command="getenforce && { ausearch --input-logs -m AVC,USER_AVC,SELINUX_ERR,USER_SELINUX_ERR -i; "
                           "status=$?; echo \"ausearch exit status $status\"; test $status -le 1; }",
    # check-upgrade exits 100 with pending upgrades, as SeedDesk's update
    # scan reads it; the real reply keeps its exact layout for the backend.
    pre_upgrade_evidence_steps=(("dnf upgrade scan before the stock upgrade", "dnf-check-upgrade",
        "dnf --quiet check-upgrade; status=$?; echo \"check-upgrade exit status $status\"; test $status -eq 100", True),),
    recording_evidence=True,
    installed_evidence_steps=(
        ("OpenH264 replaces the noopenh264 placeholder", "openh264-provider",
         "rpm -q --whatprovides 'libopenh264.so.7()(64bit)'; dnf --quiet --cacheonly repoquery --installed "
         "--queryformat='%{name} %{evr} %{reason} %{from_repo}\\n' openh264 noopenh264; "
         "rpm -q openh264 && ! rpm -q noopenh264", False),
        ("Rust toolchain selector runs Fedora's rustup-init as rustup", "rustup-selector",
         "cd SeedDesk && python3 -B -c 'import subprocess, sys; sys.path.insert(0, \"scripts\"); import rust_toolchain; "
         "command = rust_toolchain.rustup_command(\"--version\"); print(command, flush=True); "
         "version = subprocess.run(command, check=True, capture_output=True, text=True); print(version.stdout + version.stderr); "
         "sys.exit(0 if version.stdout.startswith(\"rustup \") else \"the selector did not run rustup\")'", False),
        ("claim scriptlets and payload under rpm", "claim-scriptlets",
         "rpm -q --scripts seeddesk-host-install && rpm -V seeddesk-host-install", False),
        # Whether the account has a dnf cache yet is itself evidence, so
        # this records the reply and its status without judging them.
        ("SeedDesk's dnf update scan from the account cache", "dnf-account-check-upgrade",
         "dnf --quiet check-upgrade --cacheonly; echo \"check-upgrade exit status $?\"", False),
        SELINUX_ACCOUNT_CONTEXT_STEP,
    ),
    running_evidence_steps=(SELINUX_ACCOUNT_CONTEXT_STEP,),
    login_evidence_steps=(
        ("SeedDesk's programs in the login screen's login run in the account's SELinux context",
         "seeddesk-selinux-context-display-manager", SELINUX_ACCOUNT_CONTEXT_CHECK, False),
    ),
    medium_date="44-1.7", record_recipe=True, artifact_prefix="fedora-",
    install_description="Fedora Workstation", iso_size_gib=2, minimum_disk_gib=32,
    base_command="--distro fedora base",
    boot_members=("images/pxeboot/vmlinuz", "images/pxeboot/initrd.img", "EFI/BOOT/grub.cfg"),
    boot_kernel="vmlinuz", boot_initrd="initrd.img",
    wait_first_boot_marker=False,
    first_boot_message="Starting the installed Fedora Workstation to verify SSH, sudo and GDM.",
    missing_setup_message="the installer finished without its setup completion marker; see {serial_log} and the kept disk's /var/log/anaconda",
    base_checks=(("verify-sudo", "true", True),
                 ("verify-wheel", "id -nG | tr ' ' '\\n' | grep -qx wheel", False),
                 ("verify-display-manager", "systemctl is-active --quiet gdm.service", False),
                 ("verify-graphical-target", "test \"$(systemctl get-default)\" = graphical.target", False),
                 ("verify-desktop-packages", "rpm -q gdm gnome-shell fedora-release-workstation", False)),
    stock_package_locks=("/usr/lib/sysimage/rpm/.rpm.lock", "/run/dnf/rpmtransaction.lock"),
    # Runtime-mask dnf5daemon-server.service until the post-step reboot because GNOME Software's
    # dnf5 service races the stock upgrade on the rpm DB (held locks/failed transactions).
    # PackageKit is intentionally left unmasked so it creates its own DB before the baseline.
    stock_holds=StockHolds((
        StockJob("fstrim.timer", "Trims file systems."),
        StockJob("logrotate.timer", "Rotates logs and records it."),
        StockJob("plocate-updatedb.timer", "Rebuilds the file search database."),
        StockJob("raid-check.timer", "Checks software RAID arrays."),
        StockJob("unbound-anchor.timer", "Updates the DNS root key."),
        StockJob("org.gnome.software allow-updates", "GNOME Software downloads and installs updates in the background.",
                 "setting", account=True, refused=("true",),
                 apply=("gsettings", "set", "org.gnome.software", "allow-updates", "false"),
                 check=("gsettings", "get", "org.gnome.software", "allow-updates")),
    ), (
        *EVERYWHERE_LEFT_ALONE,
        StockJob("dnf-makecache.timer", "Its unit brings network-online.target up at every boot, as on every Fedora; it refreshes only dnf's own cache, whose content the check does not judge."),
        StockJob("grub-boot-success.timer", "Records two minutes after login that the boot worked; without it the next boot stops at a menu.", "user"),
    )),
    stock_steps=(("quiet GNOME Software's package service", "stock-package-service",
                  "systemctl mask --runtime --now dnf5daemon-server.service"),
                 ("dnf upgrade", "dnf-upgrade", dnf_waiting_for_lock("--refresh upgrade")),
                 ("git and make", "git-and-make", dnf_waiting_for_lock("install git make"))),
    package_inventory="rpm -qa --qf '%{NAME}\\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\\n' | sort",
    first_installation=("sudo dnf upgrade --refresh", "sudo dnf install git make", "git clone <repository> SeedDesk && cd SeedDesk",
                        "sudo make run-fast ARGS=--install-only", "sudo make run-fast"),
    probe_packages=("python3-dbus", "python3-gobject", "python3-gstreamer1", "gstreamer1",
                    "gstreamer1-plugins-base", "pipewire-gstreamer"),
    # Workstation's root is a Btrfs subvolume; growpart enlarges its partition
    # and btrfs-progs, installed with Workstation, the file system.
    development_steps=(("development overlay tools", "development-overlay-tools",
        "dnf --assumeyes install cloud-utils-growpart btrfs-progs"),),
)

PROFILES = {profile.name: profile for profile in (MINT, ARCH, UBUNTU, FEDORA)}


def selected(arguments) -> GuestProfile:
    profile = PROFILES[getattr(arguments, "distro", "mint")]
    audio = getattr(arguments, "audio_provider", "stock")
    if audio == "stock":
        return profile
    if audio not in profile.audio_variants:
        raise ValueError(f"{profile.name} has no declared {audio} installer variant")
    return replace(profile, installer_audio=audio,
        description=profile.description + " / " + audio,
        base_name=profile.base_name.removesuffix(".qcow2") + "-" + audio + ".qcow2",
        base_command=f"--distro {profile.name} --audio-provider {audio} base")
