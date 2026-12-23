"""Pure snapshot policy and comparison; no machine reads or subprocesses.

Schema 6 keeps each measured category as an absolute-path/name keyed map.
Capture diagnostics and hash-cache hints are evidence, not system state.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import asdict, dataclass
from fnmatch import fnmatchcase
import datetime
import errno
import hashlib
import json
import re

SCHEMA_VERSION = 6
FILE_ROOTS = ("/etc", "/usr", "/var/lib", "/opt", "/var/log", "/var/cache/apt",
              "/var/cache/debconf", "/var/spool/anacron", "/home/seedtest", "/root", "/boot")
RUNTIME_ROOTS = ("/run/seeddesk*", "/run/lock/seeddesk*")
CGROUP_ROOTS = ("/sys/fs/cgroup/seeddesk*",)
EXCLUDED_SYSCTL_TREES = {
    "fs/binfmt_misc": "binfmt_misc is a separate automounted filesystem, not sysctl state; listing it triggers the mount and its register action is write-only.",
}
ACCOUNT_DATABASES = tuple("/etc/" + name + suffix
                          for name in ("passwd", "group", "shadow", "gshadow") for suffix in ("", "-"))
# The locked system account root/package/spawner/sysusers-seeddesk-x11-guard.conf
# declares. The root FOOTPRINT keeps it after uninstall (NeverUndo), so its
# number is never reused for another owner.
X11_GUARD_ACCOUNT = "seeddesk-x11-guard"
X11_GUARD_IDENTITY = {"description": "SeedDesk session X11 guard", "home": "/", "shell": "/usr/sbin/nologin"}
# Rows the neutral account-database hashes leave out: system identities that
# outlive uninstall. No stock database holds a guard row, so hashes recorded
# before the guard existed stay valid.
RETAINED_IDENTITY_ROWS = (b"systemd-coredump:", X11_GUARD_ACCOUNT.encode() + b":")
SYSUSERS_NOLOGIN_SHELLS = ("/usr/bin/nologin", "/usr/sbin/nologin", "/sbin/nologin", "/bin/false", "/usr/bin/false")
PRIVILEGED_ADMIN_GROUPS = frozenset({"root", "wheel", "sudo", "adm"})
COREDUMP_SYSCTLS = {
    "kernel.core_pattern": "|/usr/lib/systemd/systemd-coredump %P %u %g %s %t %c %h",
    "kernel.core_pipe_limit": "16",
    "fs.suid_dumpable": "2",
}
# Boot-time host kernel limits persist until reboot because uninstall never lowers live limits;
# values mirror delay_accounting and inotify_instances_floor in config/host-kernel-settings.json
# (enforced by tests).
HOST_KERNEL_LIVE = {
    ("sysctl", "kernel.task_delayacct"): "1",
    ("sysctl", "fs.inotify.max_user_instances"): "1024",
    ("sysctl", "user.max_inotify_instances"): "1024",
    ("kernel_files", "/proc/sys/kernel/task_delayacct"): "1",
    ("kernel_files", "/proc/sys/fs/inotify/max_user_instances"): "1024",
}
# SeedDesk's DynamicUser=yes units (root/package/privileged); systemd names
# each unit's synthesized user and group after it while the unit runs, with
# an identity from its dynamic range (systemd.exec(5), DynamicUser=).
DYNAMIC_SERVICE_USERS = ("seeddesk-privileged-io", "seeddesk-privileged-priority")
DYNAMIC_IDENTITIES = range(61184, 65520)
DCONF_EVIDENCE_PROFILES = ("fedora",)
DCONF_DATABASE = "/home/seedtest/.config/dconf/user"


def dconf_keys(dump: str) -> dict[str, str]:
    """`dconf dump /` as {"/section/key": value}."""
    keys, section = {}, None
    for line in dump.splitlines():
        if line.startswith("[") and line.endswith("]"):
            section = "/" if line == "[/]" else "/" + line[1:-1].strip("/") + "/"
        elif section is not None and "=" in line:
            name, value = line.split("=", 1)
            keys[section + name] = value
    return keys


def dconf_changed_keys(before: dict, after: dict) -> list[str] | None:
    if not isinstance(before.get("dconf_user"), str) or not isinstance(after.get("dconf_user"), str):
        return None
    old, new = dconf_keys(before["dconf_user"]), dconf_keys(after["dconf_user"])
    return sorted(key for key in old.keys() | new.keys() if old.get(key) != new.get(key))


# The limits that program only raises, never lowers, to these floors.
HOST_KERNEL_FLOORS = {key: value for key, value in HOST_KERNEL_LIVE.items() if "inotify" in key[1]}
PROVIDER_RECORD = "/var/lib/seeddesk/host-provider-replacements-v1.json"
OLD_CRASH_PROVIDER = "apport-core-dump-handler"
CRASH_PROVIDER = "systemd-coredump"
RUNTIME_INSTALL_LABELS = ("running", "after-stop", "after-reboot",
                          "after-stop-via-login-unit", "after-reboot-via-login-unit")
INSTALL_LABELS = ("after-dependencies", "after-probe-prerequisites") + RUNTIME_INSTALL_LABELS
UNINSTALL_LABELS = ("after-uninstall", "after-uninstall-reboot")
BASELINE_LABEL = "before-dependencies"
# Snapshots of earlier desktop sessions of the same guest, each in its own boot, before SeedDesk touches it.
STOCK_LABELS = ("stock-session-1", "stock-session-2")
PYTHON_BYTECODE = re.compile(r"(/usr/lib/python3/dist-packages/.+)/__pycache__(?:/([A-Za-z0-9_]+)\.cpython-[0-9]+\.pyc)?")
INFO_INDEX = ("/usr/share/info/dir", "/usr/share/info/dir.old")
HICOLOR_ICON_CACHE = "/usr/share/icons/hicolor/icon-theme.cache"
FPRINTD_UNIT = "/usr/lib/systemd/system/fprintd.service"
FPRINT_STATE_DIR = "/var/lib/fprint"
APPARMOR_DISABLE_DIR = "/etc/apparmor.d/disable"
HOST_CLAIMS = ("seeddesk-host-install", "seeddesk-host-development")
# The DDC access package's removal records itself disabled, so a queued udev
# event cannot grant an adapter again before reboot (root/package/ddc/access.py).
DDC_TOMBSTONE = {
    "/run/seeddesk-ddc-access": ("directory", "0700"),
    "/run/seeddesk-ddc-access/lock": ("file", "0600"),
    "/run/seeddesk-ddc-access/grants.json": ("file", "0600"),
}
# gpasswd keeps the database as it stood before its last change, so removing
# the test account's sound/render membership leaves these backups holding it.
GROUP_BACKUPS = ("/etc/group-", "/etc/gshadow-")
DEVICE_GROUPS = ("audio", "render")
FWUPD_PENDING = "/var/lib/fwupd/pending.db"
# Tables that would record firmware SeedDesk had anything to do with; fwupd's
# own security-score history (hsi_history) is left out.
FWUPD_PENDING_TABLES = ("history", "approved_firmware", "blocked_firmware")
FWUPD_REMOTE_ROOTS = ("/etc/fwupd/remotes.d/", "/usr/share/fwupd/remotes.d/", "/var/lib/fwupd/remotes.d/")
FWUPD_METADATA_LEAF = r"(?:metadata|firmware)\.xml\.(?:gz|xz|zst)(?:\.jcat)?"
HEALTHY_SCOPE = {"load": "loaded", "active": "active", "sub": "running"}
# Stock units that start and stop on their own (timers, D-Bus activation at
# login, boot-time fsck), with the unit-file listing and exact unit-file state
# the baseline must show for their runtime state changes to be expected.
STOCK_UNITS = {
    "fwupd.service": ("system_units", "static"),
    "fwupd-refresh.service": ("system_units", "static"),
    "fwupd-refresh.timer": ("system_units", "enabled"),
    "anacron.service": ("system_units", "enabled"),
    "systemd-hostnamed.service": ("system_units", "static"),
    "systemd-localed.service": ("system_units", "static"),
    "blueman-mechanism.service": ("system_units", "enabled"),
    "systemd-fsckd.service": ("system_units", "static"),
    "systemd-fsckd.socket": ("system_units", "static"),
    "at-spi-dbus-bus.service": ("global_user_units", "static"),
    "gvfs-metadata.service": ("global_user_units", "static"),
    "packagekit.service": ("system_units", "static"),
}
DISK_SEQUENCE_UNIT = re.compile(r"dev-disk-by\\x2ddiskseq-[0-9]+\.device")
DISK_UNIT = re.compile(r"dev-(?:loop[0-9]+|sr[0-9]+|[sv]d[a-z]+|nvme[0-9]+n[0-9]+)\.device")
# Stock template instances loaded without running, mapped to their required static baseline
# template;
# restricted to exact instances (sd_mod appeared while Cinnamon idled beside six baseline modprobe@
# instances).
STOCK_TEMPLATE_INSTANCES = {
    "modprobe@sd_mod.service": "modprobe@.service",
}
# touchegg's per-display client lock. SeedDesk's session runs touchegg's stock
# autostart entry, which Cinnamon's own session skips; SeedDesk's maintainer
# decided that this third-party file is accepted here.
TOUCHEGG_DIRECTORY = "/home/seedtest/.config/touchegg"
TOUCHEGG_LOCK = re.compile(re.escape(TOUCHEGG_DIRECTORY) + r"/\.touchegg:[0-9]+\.lock")
IBUS_SOCKET = re.compile(r"/home/seedtest/\.cache/ibus/dbus-[A-Za-z0-9]{8}")
STOCK_UNIT_STATES = {
    "service": ({"load": "loaded", "active": "active", "sub": "running"}, {"load": "loaded", "active": "inactive", "sub": "dead"}),
    "socket": ({"load": "loaded", "active": "active", "sub": "listening"}, {"load": "loaded", "active": "active", "sub": "running"}),
    "timer": ({"load": "loaded", "active": "active", "sub": "waiting"}, {"load": "loaded", "active": "active", "sub": "running"}),
}
# The metadata refresh and the daemon it asks take long enough to start that a capture can meet them starting.
STOCK_SLOW_STARTERS = ("fwupd.service", "fwupd-refresh.service")
# Observed stock Arch/Plasma effects, not SeedDesk installation writes. Each
# activation must still have its unchanged baseline unit/activation file.
ARCH_STOCK_UNITS = {
    "systemd-hostnamed.socket": "static",
    "NetworkManager-dispatcher.service": "enabled",
    **{name: "static" for name in ("ldconfig.service", "systemd-journal-catalog-update.service",
                                  "systemd-sysusers.service", "systemd-update-done.service")},
}
ARCH_DBUS_HELPERS = ("org.kde.kameleon.qmk.helper", "org.kde.kded.smart",
                     "org.kde.powerdevil.backlighthelper", "org.kde.powerdevil.chargethresholdhelper",
                     "org.kde.powerdevil.discretegpuhelper")
DRKONQI_UNIT = "/usr/lib/systemd/user/drkonqi-coredump-pickup.service"
BLUEDEVIL_KDED_PLUGIN = "/usr/lib/qt6/plugins/kf6/kded/bluedevil.so"
BLUEDEVIL_CONFIG = "/home/seedtest/.config/bluedevilglobalrc"
PLASMA_FEEDBACK_DIRECTORY = "/home/seedtest/.config/KDE"
PLASMA_FEEDBACK_FILE = PLASMA_FEEDBACK_DIRECTORY + "/UserFeedback.conf"
PLASMA_FEEDBACK_AUTOSTART = "/etc/xdg/autostart/org.kde.plasmashell.desktop"
# Qt writes the QDateTime as a 4-byte type and 14 bytes of null flag, day, milliseconds and time
# specification. It escapes a hexadecimal digit that follows "\0" or "\x", and quotes the value
# exactly when one of its bytes is a literal ";", "," or "=":
# https://github.com/qt/qtbase/blob/v6.11.2/src/corelib/io/qsettings.cpp (iniEscapedString)
PLASMA_FEEDBACK_CONTENT = re.compile(
    r'\[UserFeedback\]\nLastEncouragement=(?P<quote>"?)@DateTime\(\\0\\0\\0\\x10'
    r'(?P<value>(?:\\(?:(?:0|x[0-9a-f]{1,2})(?![0-9A-Fa-f])|[abfnrtv"\\])|[ !#-\[\]-~]){14})\)(?P=quote)\n')
PLASMA_FEEDBACK_PACKAGES = {"kuserfeedback": "6.30.0-1", "plasma-workspace": "6.7.5-1"}
# Kernel read-only monotonically accumulated quota activity stats
# (https://github.com/torvalds/linux/blob/v6.16/fs/quota/dquot.c#L2930);
# keep measured and accept only nonnegative decimal changes, including boot resets.
QUOTA_ACTIVITY_COUNTERS = tuple("fs.quota." + name for name in
                                ("lookups", "drops", "reads", "writes", "cache_hits", "syncs"))
# zram-generator's configuration: Arch's administrator file, Fedora's vendor default.
ZRAM_GENERATOR_CONFIGS = ("/etc/systemd/zram-generator.conf", "/usr/lib/systemd/zram-generator.conf")
# Fedora Workstation stock state measured by the stock control
# 20261020-005304-fedora-control-aysxrmwx, with no SeedDesk installed. Files
# name the account that owns them in the baseline and their unchanged mode.
FEDORA_STOCK_FILES = {
    "/boot/grub2/grubenv": ("root", "0600", "GRUB clears and grub-boot-success.service sets Fedora's boot_success flag in this fixed 1024-byte environment block at every boot and login."),
    **{"/var/lib/abrt/abrt-dump-journal-" + kind + ".state": ("root", "0600", "The enabled stock abrt-journal-" + kind + " watcher records its journal cursor here as the journal advances.")
       for kind in ("core", "oops", "xorg")},
    "/var/lib/chrony/drift": ("chrony", "0644", "chronyd rewrites its measured clock drift periodically and when it stops."),
    "/var/lib/sss/db/config_kcm.ldb": ("sssd", "0600", "Socket-activated sssd-kcm rewrites its configuration database each time it starts."),
    "/var/lib/malcontent-timerd/store/seedtest.gvdb": ("malcontent-timerd", "0600", "GNOME Shell reports the test account's session time to D-Bus-activated malcontent-timerd, which keeps it in this per-user store."),
}
FEDORA_USER_FILES = {
    **{"/home/seedtest/.cache/tracker3/files/meta.db" + suffix: "The stock LocalSearch file indexer updates its database at login." for suffix in ("", "-shm", "-wal")},
    "/home/seedtest/.local/share/gvfs-metadata/root": "GVfs's metadata daemon rewrites its existing root metadata file.",
    "/home/seedtest/.local/share/gvfs-metadata/home": "GVfs's metadata daemon rewrites its existing home metadata file.",
    "/home/seedtest/.local/share/gnome-shell/session-active-history.json": "GNOME Shell's time-limits manager records when each session was active.",
    "/home/seedtest/.local/share/ibus-typing-booster/debug.log": "Fedora's default IBus Typing Booster engine rewrites its log whenever the session starts it.",
}
# Stock units whose runtime state comes and goes on its own: listing, the
# baseline unit-file state required, and the unit states that qualify.
SOCKET_STATES = ({"load": "loaded", "active": "active", "sub": "listening"}, {"load": "loaded", "active": "active", "sub": "running"})
SERVICE_STATES = ({"load": "loaded", "active": "active", "sub": "running"}, {"load": "loaded", "active": "inactive", "sub": "dead"})
TIMER_STATES = ({"load": "loaded", "active": "active", "sub": "waiting"}, {"load": "loaded", "active": "active", "sub": "running"},
                {"load": "loaded", "active": "active", "sub": "elapsed"})
FEDORA_STOCK_UNITS = {
    "systemd-hostnamed.socket": ("system_units", "static", SOCKET_STATES),
    **{name: ("system_units", "enabled", SOCKET_STATES) for name in ("virtqemud.socket", "virtqemud-ro.socket", "virtqemud-admin.socket")},
    "virtqemud.service": ("system_units", "enabled", SERVICE_STATES),
    "packagekit.service": ("system_units", "static", SERVICE_STATES),
    "malcontent-timerd.service": ("system_units", "disabled", SERVICE_STATES),
    "dconf.service": ("global_user_units", "static", SERVICE_STATES),
    "grub-boot-success.timer": ("global_user_units", "enabled", TIMER_STATES),
    "systemd-tmpfiles-clean.timer": ("global_user_units", "enabled", TIMER_STATES),
    "unbound-anchor.timer": ("system_units", "enabled", TIMER_STATES),
    "logrotate.timer": ("system_units", "enabled", TIMER_STATES),
    "plocate-updatedb.timer": ("system_units", "enabled", TIMER_STATES),
    "plocate-updatedb.service": ("system_units", "static", (*SERVICE_STATES, {"load": "loaded", "active": "activating", "sub": "start"})),
    "unbound-anchor.service": ("system_units", "static", (*SERVICE_STATES, {"load": "loaded", "active": "activating", "sub": "start"})),
    "grub-boot-success.service": ("global_user_units", "static", (*SERVICE_STATES, {"load": "loaded", "active": "activating", "sub": "start"})),
    "systemd-tmpfiles-clean.service": ("global_user_units", "static", (*SERVICE_STATES, {"load": "loaded", "active": "activating", "sub": "start"})),
}
FEDORA_STOCK_UNIT_REASONS = {
    "systemd-hostnamed.socket": "The stock hostnamed socket shows running while GNOME's on-demand hostnamed serves it.",
    "virtqemud.service": "Fedora enables virtqemud at boot with a 120-second idle timeout, after which its sockets reactivate it on demand.",
    "packagekit.service": "GNOME Software starts the stock PackageKit daemon at login for metadata refreshes; it exits after its idle timeout.",
    "malcontent-timerd.service": "GNOME Shell D-Bus-activates the stock malcontent session-time daemon at login.",
    "dconf.service": "GNOME starts the stock per-user dconf D-Bus writer on demand and stops it after its idle timeout.",
    "grub-boot-success.timer": "Fedora's stock per-session timer elapses once, two minutes into the session, after marking the boot successful.",
    "systemd-tmpfiles-clean.timer": "Fedora's enabled stock per-user tmpfiles timer periodically triggers temporary-file cleanup.",
    "unbound-anchor.timer": "Fedora's enabled daily unbound-anchor timer refreshes the DNSSEC root trust anchor.",
    "logrotate.timer": "Fedora's enabled daily logrotate timer runs ordinary log maintenance.",
    "plocate-updatedb.timer": "Fedora's enabled daily plocate timer refreshes the file-search database.",
    "plocate-updatedb.service": "The daily plocate run starts from its timer, rebuilds the file-search database and exits.",
    "unbound-anchor.service": "The daily unbound-anchor run starts, fetches the DNSSEC root trust anchor and exits.",
    "grub-boot-success.service": "Fedora's stock per-session timer starts this one-shot two minutes into the session; it marks the boot successful and exits.",
    "systemd-tmpfiles-clean.service": "Fedora's stock per-user tmpfiles cleanup one-shot starts from its timer and exits.",
}
# The daily stock unbound-anchor run replaces this packaged link to the
# shipped trust anchor with the fetched anchor, owned by the unbound account.
UNBOUND_ROOT_KEY = "/var/lib/unbound/root.key"
UNBOUND_PACKAGED_TARGET = "../../../etc/unbound/dnssec-root.key"
# rpm-owned files a stock timer first creates, with their owning package.
FEDORA_PACKAGE_FILES = {"/var/lib/plocate/plocate.db": "plocate", "/var/lib/logrotate/logrotate.status": "logrotate"}
# Root-owned state an enabled daily stock timer writes: the timer and mode.
FEDORA_TIMER_FILES = {"/var/lib/logrotate/logrotate.status": ("logrotate.timer", "0640")}
TYPING_BOOSTER_LOG = "/home/seedtest/.local/share/ibus-typing-booster/debug.log"
# GNOME session D-Bus services activated through systemd under a transient
# bus-connection name; each needs its unchanged packaged activation file.
FEDORA_USER_DBUS_SERVICES = ("org.gnome.Epiphany.WebAppProvider", "org.gnome.Settings.GlobalShortcutsProvider")
FEDORA_EVIDENCE_PATHS = (*("/usr/share/dbus-1/services/" + name + ".service" for name in FEDORA_USER_DBUS_SERVICES),)
# at-spi2-core's accessibility Registry. dbus-broker names its transient unit after
# the connection number of whichever client first asked for it on the
# accessibility bus, which differs between logins.
A11Y_REGISTRY_ACTIVATION = "/usr/share/dbus-1/accessibility-services/org.a11y.atspi.Registry.service"
A11Y_REGISTRY_UNIT = re.compile(r"dbus-:[0-9]+\.[0-9]+-org\.a11y\.atspi\.Registry@0\.service")
GVFS_JOURNAL_MODES = {"mint": "0664", "ubuntu": "0664", "fedora": "0600"}
GVFS_JOURNAL_SIZE = 32768
GVFS_METADATA_DAEMON = "/usr/libexec/gvfsd-metadata"
EVOLUTION_SYSTEM_CALENDAR = "/home/seedtest/.local/share/evolution/calendar/system/calendar.ics"
EVOLUTION_SYSTEM_TASKS = "/home/seedtest/.local/share/evolution/tasks/system/tasks.ics"
EVOLUTION_CALENDAR_FACTORY = "/usr/libexec/evolution-calendar-factory"
EVOLUTION_EMPTY_CALENDAR = re.compile(
    r"BEGIN:VCALENDAR\r\nCALSCALE:GREGORIAN\r\nPRODID:-//Ximian//NONSGML Evolution Calendar//EN\r\nVERSION:2\.0\r\n"
    r"X-EVOLUTION-DATA-REVISION:(?P<created>[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{6}Z)\([0-9]+\)\r\n"
    r"END:VCALENDAR\r\n")
EVOLUTION_CALENDAR_MODES = {"mint": "0664", "ubuntu": "0664", "fedora": "0644"}
ARCH_EVIDENCE_PATHS = (DRKONQI_UNIT, BLUEDEVIL_KDED_PLUGIN, *ZRAM_GENERATOR_CONFIGS,
                       PLASMA_FEEDBACK_AUTOSTART,
                       *("/usr/lib/systemd/system/" + name for name in ARCH_STOCK_UNITS),
                       *("/usr/share/dbus-1/system-services/" + name + ".service" for name in ARCH_DBUS_HELPERS))
ARCH_EXISTING_DESKTOP_FILES = (
    "/home/seedtest/.cache/ksvg-elements", "/home/seedtest/.cache/plasma_theme_default.kcache",
    "/home/seedtest/.config/kwinoutputconfig.json", "/home/seedtest/.config/gtkrc", "/home/seedtest/.config/gtkrc-2.0",
    "/home/seedtest/.config/gtk-3.0/gtk.css", "/home/seedtest/.config/gtk-4.0/gtk.css",
    "/home/seedtest/.config/kglobalshortcutsrc",
    "/home/seedtest/.local/share/baloo/index", "/home/seedtest/.local/share/baloo/index-lock",
    "/home/seedtest/.local/share/kactivitymanagerd/resources/test-backup/database-shm",
    "/home/seedtest/.local/share/kactivitymanagerd/resources/working-backup/database-shm",
    "/home/seedtest/.local/share/kactivitymanagerd/resources/working-backup/database-wal",
    "/home/seedtest/.local/state/kglobalshortcutsstaterc",
    "/home/seedtest/.local/state/kickerstaterc",
    "/home/seedtest/.local/state/UserFeedback.org.kde.plasmashell",
)
# Baloo's mmap'd LMDB index mutates continuously while indexing
# (https://github.com/KDE/baloo/blob/v6.30.0/src/engine/database.cpp),
# preventing coherent hashes; keep metadata/size measured, exclude no subtree, and still hash
# index-lock and other files.
METADATA_ONLY_CONTENT = {
    "arch": {"/home/seedtest/.local/share/baloo/index":
             "Stock Baloo continuously updates its LMDB index while indexing the retained checkout; content is volatile, metadata remains measured."},
}
ARCH_QT_CACHE = re.compile(r"/home/seedtest/\.cache/(kscreenlocker_greet|ksplash|plasmashell)"
                           r"(?:/_qt_QGfxShaderBuilder_[0-9]+\.[0-9]+\.[0-9]+(?:/[0-9a-f]{40}\.qsb)?"
                           r"|/qtpipelinecache-x86_64-little_endian-lp64(?:/qqpc_opengl)?)?")
SECTIONS = ("files", "filtered_entries", "cgroup_entries", "system_units", "global_user_units",
            "runtime_system_units", "runtime_user_units", "packages", "apt_manual", "apt_auto",
            "apt_holds", "users", "groups", "sysctl", "kernel_files")


@dataclass(frozen=True)
class NoiseFilter:
    section: str
    pattern: str
    reason: str
    subtree: bool = False

    def matches(self, key: str) -> bool:
        if self.subtree:
            return key == self.pattern or key.startswith(self.pattern + "/")
        return fnmatchcase(key, self.pattern)


# The only noise-filter list. File names remain measured even when their
# contents are excluded; additions/removals never disappear into a count.
NOISE_FILTERS = (
    NoiseFilter("files", "/var/log", "Logs and journals advance during ordinary system activity.", True),
    NoiseFilter("files", "/var/cache/apt", "Downloaded package archives and apt caches are disposable.", True),
    NoiseFilter("files", "/var/lib/apt/lists", "Mirror indexes change on apt update independently of installed packages.", True),
    NoiseFilter("files", "/var/lib/apt/periodic", "Apt maintenance stamps record when background timers ran.", True),
    NoiseFilter("files", "/var/lib/systemd/random-seed", "The random seed is rewritten at boot and shutdown."),
    NoiseFilter("files", "/var/lib/systemd/timers", "Persistent timer stamps advance when unrelated timers fire.", True),
    NoiseFilter("files", "/var/lib/systemd/timesync", "Time synchronization stamps advance with the clock.", True),
    NoiseFilter("files", "/var/lib/NetworkManager/timestamps", "Network connection timestamps advance across boots."),
    NoiseFilter("files", "/var/lib/logrotate/status", "Stock logrotate records rotation times during ordinary log maintenance."),
    *(NoiseFilter("files", home + suffix, reason, subtree)
      for home in ("/home/seedtest", "/root")
      for suffix, reason, subtree in (
          ("/.Xauthority", "Graphical login cookies change across sessions.", False),
          ("/.ICEauthority", "Session-manager cookies change across sessions.", False),
          ("/.xsession-errors", "LightDM and Cinnamon append stock-session diagnostics at every graphical login.", False),
          ("/.xsession-errors.old", "LightDM backs up the previous graphical session's diagnostic log under this exact name.", False),
          ("/.bash_history", "Interactive shell history advances with use.", False),
          ("/.local/share/recently-used.xbel", "The stock desktop records recently opened files.", False),
          ("/.cache/fontconfig", "Font caches are regenerated as fonts are installed.", True),
          ("/.cache/mesa_shader_cache", "Graphics drivers regenerate shader caches.", True),
          ("/.cache/mesa_shader_cache_db", "Graphics drivers regenerate shader caches.", True),
      )),
    NoiseFilter("sysctl", "kernel.random.entropy_avail", "The entropy counter changes during ordinary system activity."),
    NoiseFilter("sysctl", "kernel.random.boot_id", "The boot identity changes on reboot."),
    NoiseFilter("sysctl", "kernel.random.uuid", "A new random identity is generated on every read."),
    NoiseFilter("sysctl", "kernel.ns_last_pid", "The last allocated process ID advances during collection."),
    NoiseFilter("sysctl", "fs.file-nr", "Open-file counters change as processes run."),
    NoiseFilter("sysctl", "fs.dentry-state", "Dentry cache counters change during filesystem reads."),
    NoiseFilter("sysctl", "fs.inode-state", "Inode cache counters change during filesystem reads."),
    NoiseFilter("sysctl", "fs.inode-nr", "Inode cache counters change during filesystem reads."),
    NoiseFilter("sysctl", "net.netfilter.nf_conntrack_count", "Active connection counts change with network traffic."),
    NoiseFilter("sysctl", "net.ipv4.tcp_fastopen_key", "TCP Fast Open keys are generated anew across boots."),
    *(NoiseFilter("runtime_system_units", "proc-sys-fs-binfmt_misc." + suffix,
                  "The binfmt_misc automount is outside sysctl coverage and may activate independently of SeedDesk.")
      for suffix in ("mount", "automount")),
)


# Arch retains all common coverage, but does not inherit Debian or Cinnamon
# exceptions. Cache names are measured even where their contents are noisy.
ARCH_FILE_ROOTS = tuple(root for root in FILE_ROOTS if root not in (
    "/var/cache/apt", "/var/cache/debconf", "/var/spool/anacron")) + ("/var/cache/pacman",)
ARCH_NOISE_FILTERS = tuple(rule for rule in NOISE_FILTERS if not rule.pattern.startswith((
    "/var/cache/apt", "/var/lib/apt/")) and ".xsession-errors" not in rule.pattern) + (
    NoiseFilter("files", "/var/cache/pacman/pkg", "Pacman package downloads are disposable; every cache name remains measured.", True),
)
ARCH_SECTIONS = tuple(section for section in SECTIONS if not section.startswith("apt_")) + (
    "pacman_explicit", "pacman_dependencies", "package_owners")


# Fedora measures dnf5's cache names instead of Debian's caches and spool.
# Anacron's spool stays measured: cronie-anacron keeps its daily stamps there.
RPM_FILE_ROOTS = tuple(root for root in FILE_ROOTS if root not in (
    "/var/cache/apt", "/var/cache/debconf")) + ("/var/cache/libdnf5",)
RPM_NOISE_FILTERS = tuple(rule for rule in NOISE_FILTERS if not rule.pattern.startswith((
    "/var/cache/apt", "/var/lib/apt/")) and ".xsession-errors" not in rule.pattern) + (
    NoiseFilter("files", "/var/cache/libdnf5", "dnf5 repository metadata and package downloads are disposable; every cache name remains measured.", True),
    NoiseFilter("files", "/usr/lib/sysimage/rpm/rpmdb.sqlite-shm", "Every read of the rpm database, including this collector's own queries, rewrites SQLite's shared-memory index; the database itself stays hashed."),
)
RPM_SECTIONS = tuple(section for section in SECTIONS if not section.startswith("apt_")) + (
    "dnf_reasons", "package_owners")


@dataclass(frozen=True)
class PackagePolicy:
    sections: tuple[str, ...]
    roots: tuple[str, ...]
    filters: tuple[NoiseFilter, ...]
    evidence: dict


PACKAGE_POLICIES = {
    "dpkg": PackagePolicy(SECTIONS, FILE_ROOTS, NOISE_FILTERS, {
        "baseline_autoremove": "apt-get -s autoremove --purge; exact package records and owned paths",
    }),
    "pacman": PackagePolicy(ARCH_SECTIONS, ARCH_FILE_ROOTS, ARCH_NOISE_FILTERS, {
        "package_backend": "pacman",
        "package_ownership": "one pacman -Ql index for owned measured regular files and symlinks; unowned paths remain measured in files",
        "baseline_autoremove": "pacman -Qdtq; exact package records and exclusively owned measured paths",
    }),
    "rpm": PackagePolicy(RPM_SECTIONS, RPM_FILE_ROOTS, RPM_NOISE_FILTERS, {
        "package_backend": "rpm",
        "package_ownership": "one rpm -qa FILENAMES index for owned measured regular files and symlinks; shared leaves name every owner; unowned paths remain measured in files",
        "install_reasons": "dnf -C repoquery --installed %{reason}, without refreshing repository metadata",
        "baseline_autoremove": "dnf -C repoquery --unneeded; exact package records and exclusively owned measured paths",
    }),
}


def package_policy(backend: str) -> PackagePolicy:
    try:
        return PACKAGE_POLICIES[backend]
    except KeyError:
        raise ValueError(f"unsupported footprint package backend: {backend!r}") from None


def sections(backend: str = "dpkg") -> tuple[str, ...]:
    return package_policy(backend).sections


def roots(backend: str = "dpkg") -> tuple[str, ...]:
    return package_policy(backend).roots


def noise_filters(backend: str = "dpkg") -> tuple[NoiseFilter, ...]:
    return package_policy(backend).filters


@dataclass(frozen=True)
class UnavailableSysctl:
    pattern: str
    reason: str
    error_number: int | None = None


# None means a write-only action, never read. EIO is accepted only for an
# unset IPv6 stable_secret; a configured secret remains measured.
UNAVAILABLE_SYSCTLS = (
    UnavailableSysctl("vm.drop_caches", "Write-only action to drop filesystem caches."),
    UnavailableSysctl("vm.compact_memory", "Write-only action to compact memory."),
    UnavailableSysctl("net.ipv4.route.flush", "Write-only action to flush the IPv4 route cache."),
    UnavailableSysctl("net.ipv6.route.flush", "Write-only action to flush the IPv6 route cache."),
    UnavailableSysctl("net.ipv6.conf.*.stable_secret", "An unset IPv6 stable secret returns EIO by design.", errno.EIO),
)


@dataclass(frozen=True)
class ExpectedDifference(NoiseFilter):
    actions: tuple[str, ...] = ("added", "removed", "changed")
    required_state: tuple[tuple[str, str | int], ...] = ()
    condition: str | None = None

    def accepts(self, action: str, value: dict) -> bool:
        states = (value["before"], value["after"]) if action == "changed" else (value,)
        return action in self.actions and all(all(state.get(key) == wanted for key, wanted in self.required_state)
                                              for state in states)


# Mint's after-uninstall expectation list. Everything else is unexpected.
# In particular, package states/marks/holds, unit files and SeedDesk runtime
# entries have no blanket exception. Names under content filters are checked.
EXPECTED_DIFFERENCES = (
    *(ExpectedDifference("sysctl", name, "The kernel exposes this read-only quota activity statistic as a running counter, not a configured limit.",
                         actions=("changed",), condition="nonnegative-counter") for name in QUOTA_ACTIVITY_COUNTERS),
    ExpectedDifference("files", "/home/seedtest/SeedDesk", "The test deliberately retains its checkout and build outputs.", True),
    ExpectedDifference("files", "/home/seedtest/.rustup", "User purge deliberately keeps the pinned Rust toolchain.", True),
    ExpectedDifference("runtime_system_units", "session-*.scope", "SSH captures create fresh healthy login scopes; failed scopes remain unexpected.",
                       actions=("added", "removed"), required_state=tuple(HEALTHY_SCOPE.items()), condition="session-scope"),
    ExpectedDifference("system_units", "session-*.scope", "SSH login scopes also appear in the unit-file listing as transient; only matching healthy runtime scopes qualify.",
                       actions=("added", "removed"), required_state=(("state", "transient"),), condition="transient-session"),
    ExpectedDifference("runtime_system_units", "fwupd.service", "The baseline stock fwupd D-Bus service starts for metadata refreshes and stops after its idle timeout.",
                       condition="stock-service"),
    *(ExpectedDifference("runtime_system_units", name, "The enabled baseline fwupd-refresh timer downloads stock firmware metadata several times a day.",
                         condition="stock-service") for name in ("fwupd-refresh.service", "fwupd-refresh.timer")),
    ExpectedDifference("runtime_system_units", "anacron.service", "The baseline stock anacron runs at boot and hourly from its timer, catching up periodic jobs, and exits when they are done.",
                       condition="stock-service"),
    *(ExpectedDifference("runtime_system_units", name, "The desktop session activates this baseline stock D-Bus service at login; it exits after its idle timeout.",
                         condition="stock-service")
      for name in ("systemd-hostnamed.service", "systemd-localed.service", "blueman-mechanism.service")),
    *(ExpectedDifference("runtime_system_units", name, "The baseline stock fsck progress daemon and its socket serve boot-time file system checks.",
                         condition="stock-service")
      for name in ("systemd-fsckd.service", "systemd-fsckd.socket")),
    ExpectedDifference("runtime_user_units", "at-spi-dbus-bus.service", "The desktop session activates the baseline stock accessibility bus at login.",
                       condition="stock-service"),
    ExpectedDifference("runtime_user_units", "gvfs-metadata.service", "The desktop session activates the baseline stock GVfs metadata daemon on demand; it exits after its idle timeout.",
                       condition="stock-service"),
    ExpectedDifference("runtime_system_units", "packagekit.service", "Apt's stock PackageKit hook activates the baseline PackageKit service after package changes; it exits after its idle timeout.",
                       condition="stock-service"),
    *(ExpectedDifference("runtime_system_units", name, "systemd loads this instance of the baseline stock modprobe@ template when storage is probed; a finished one-shot module load holds no state.",
                         actions=("added", "removed"), required_state=(("load", "loaded"), ("active", "inactive"), ("sub", "dead")),
                         condition="stock-template-instance")
      for name in STOCK_TEMPLATE_INSTANCES),
    ExpectedDifference("files", "/home/seedtest/.cargo", "Rust bootstrap keeps its command shims and environment.",
                       actions=("added", "changed"), required_state=(("type", "directory"),)),
    ExpectedDifference("files", "/home/seedtest/.cargo/env", "Rust bootstrap keeps its shell environment."),
    ExpectedDifference("files", "/home/seedtest/.cargo/bin", "Rust bootstrap keeps its command shims.",
                       actions=("added", "changed"), required_state=(("type", "directory"),)),
    *(ExpectedDifference("files", "/home/seedtest/.cargo/bin/" + name, "Rust bootstrap keeps its rustup executable and toolchain shims.")
      for name in ("rustup", "cargo", "cargo-clippy", "cargo-fmt", "cargo-miri", "clippy-driver", "rls",
                   "rust-analyzer", "rust-gdb", "rust-gdbgui", "rust-lldb", "rustc", "rustdoc", "rustfmt")),
    *(ExpectedDifference("files", path, "Package-manager history/database bookkeeping records install and removal.", actions=("changed",))
      for path in ("/var/lib/dpkg/status", "/var/lib/dpkg/status-old", "/var/lib/dpkg/available",
                   "/var/lib/apt/extended_states", "/var/cache/debconf/config.dat", "/var/cache/debconf/config.dat-old",
                   "/var/cache/debconf/templates.dat", "/var/cache/debconf/templates.dat-old",
                   "/var/cache/debconf/passwords.dat")),
    ExpectedDifference("filtered_entries", "/var/log", "Apt/dpkg history, journals and other logs survive removal as historical evidence.", True),
    *(ExpectedDifference("filtered_entries", path, reason, subtree)
      for path, reason, subtree in (
          ("/var/cache/apt", "Apt download caches are disposable package-manager activity.", True),
          ("/var/lib/apt/lists", "Mirror index names change on apt update.", True),
          ("/var/lib/apt/periodic", "Apt maintenance stamps record background activity.", True),
          ("/var/lib/systemd/random-seed", "Boot and shutdown maintain the random seed.", False),
          ("/var/lib/systemd/timesync", "Clock synchronization maintains its stamps.", True),
          ("/var/lib/NetworkManager/timestamps", "Network timestamps change across boots.", False),
      )),
    *(ExpectedDifference("filtered_entries", rule.pattern, rule.reason, rule.subtree)
      for rule in NOISE_FILTERS if rule.pattern.startswith(("/home/seedtest/", "/root/"))),
    ExpectedDifference("files", "/var/lib/systemd/coredump", "systemd tmpfiles creates its core store, which uninstall deliberately leaves alone.",
                       actions=("added",), required_state=(("type", "directory"), ("mode", "0755"), ("uid", 0), ("gid", 0))),
    *(ExpectedDifference(section, "systemd-coredump",
                         "Installing systemd-coredump creates this system account/group; Debian package purge deliberately never removes system identities.",
                         actions=("added",), condition="coredump-account") for section in ("users", "groups")),
    *(ExpectedDifference("files", path, "The new systemd-coredump row or an exact backup of the baseline account database remains; other account data is unchanged and purge keeps system identities.",
                         actions=("added", "changed"), condition="coredump-database") for path in ACCOUNT_DATABASES),
    *(ExpectedDifference(section, X11_GUARD_ACCOUNT,
                         "SeedDesk's package creates this locked system account for the session X11 guard; its FOOTPRINT keeps it after uninstall so the number is never reused.",
                         actions=("added",), condition="x11-guard-account") for section in ("users", "groups")),
    *(ExpectedDifference("files", path, "The account database differs from the baseline only by the X11 guard's declared rows, or is an exact backup of it.",
                         actions=("added", "changed"), condition="x11-guard-database") for path in ACCOUNT_DATABASES),
    ExpectedDifference("filtered_entries", "/var/lib/systemd/timers/stamp-*.timer",
                       "This timer already existed in the baseline; its persistent stamp records ordinary background maintenance.",
                       actions=("added", "removed"), condition="stock-timer"),
    ExpectedDifference("files", "/var/spool/anacron/*", "A baseline anacrontab job records the date of stock periodic maintenance in Debian/Ubuntu's spool directory.",
                       condition="stock-anacron"),
    ExpectedDifference("files", "/var/lib/plocate/plocate.db", "The baseline persistent plocate-updatedb timer rewrites the stock file-search database daily, with up to twelve hours of random delay and boot catch-up.",
                       actions=("added", "changed"), condition="stock-plocate"),
    *(ExpectedDifference("files", path, reason, condition="stock-file") for path, reason in (
        ("/etc/cups/subscriptions.conf", "CUPS renews stock desktop notification subscriptions across logins."),
        ("/etc/cups/subscriptions.conf.O", "CUPS keeps the previous notification subscriptions under this exact backup name."),
        ("/var/lib/apt/daily_lock", "Stock apt maintenance creates and removes its daily lock file."),
    )),
    ExpectedDifference("files", "/var/lib/plymouth/boot-duration", "Plymouth rewrites its record of how long each boot stage took on every boot.",
                       actions=("changed",), condition="stock-file"),
    ExpectedDifference("files", "/var/lib/fwupd/metadata/*/*.xml.*",
                       "A baseline firmware remote refreshes only its metadata and signature cache; firmware and configuration remain measured.",
                       condition="fwupd-metadata"),
    ExpectedDifference("files", "/var/lib/fwupd/metadata*", "Firmware metadata cache parents contain only declared baseline-remote metadata.",
                       actions=("added",), condition="fwupd-parent"),
    *(ExpectedDifference("files", "/home/seedtest/" + suffix, reason, condition="desktop-churn") for suffix, reason in (
        (".config/dconf/user", "Cinnamon records stock desktop preferences in the test account's dconf database."),
        (".cache/gstreamer-1.0/registry.*.bin", "GStreamer regenerates its architecture-specific plugin registry."),
        (".cache/event-sound-cache.tdb*", "The stock desktop regenerates its event-sound lookup cache."),
    )),
    # Present in the baseline and only rewritten, never added.
    *(ExpectedDifference("files", "/home/seedtest/" + suffix, reason, actions=("changed",), condition="desktop-churn")
      for suffix, reason in (
        (".config/ibus/bus/*-unix-*", "ibus-daemon rewrites its bus address file whenever the session starts it."),
        (".config/nemo/desktop-metadata", "Nemo's desktop rewrites its desktop icon metadata at each login."),
        (".local/share/evolution/addressbook/system/contacts.db", "Evolution's address book service updates its stock system address book database when the session starts it."),
    )),
    *(ExpectedDifference("files", path,
                         "Evolution's unchanged stock calendar service writes the account's empty system calendar and task list into their existing folders once the desktop calendar starts it; the file's own revision time lies between the two captures.",
                         actions=("added",), condition="empty-evolution-calendar")
      for path in (EVOLUTION_SYSTEM_CALENDAR, EVOLUTION_SYSTEM_TASKS)),
    ExpectedDifference("files", "/home/seedtest/.local/share/gvfs-metadata/home",
                       "GVfs's metadata daemon rewrites its existing home metadata file; type, owner and permissions must remain unchanged.",
                       actions=("changed",), condition="existing-user-file"),
    ExpectedDifference("files", "/home/seedtest/.local/share/gvfs-metadata/[rh]o*-*.log",
                       "GVfs rotates only its stock fixed-size root or home metadata journal, whose kind the baseline must already contain, or appends entries to it behind the unchanged earlier ones.",
                       condition="gvfs-root-journal"),
    ExpectedDifference("files", "/home/seedtest/.local/share/gvfs-metadata/[rh]o*.??????",
                       "GVfs's unchanged metadata daemon writes a new root or home metadata tree to a temporary file beside the baseline's own and renames it into place; a capture can meet it in between.",
                       actions=("added", "removed"), condition="gvfs-tree-temporary"),
    ExpectedDifference("files", "/home/seedtest/.cache/ibus/dbus-*", "Stock ibus leaves its per-login D-Bus socket behind; the baseline already holds earlier ones.",
                       actions=("added",), condition="ibus-socket"),
    ExpectedDifference("files", "/home/seedtest/.linuxmint/mintupdate/updates.json",
                       "Mint Update Manager records the day's stock update tracking in this exact JSON file.",
                       actions=("added", "changed"), condition="desktop-churn"),
    ExpectedDifference("files", "/home/seedtest/.cache/gstreamer-1.0", "The shared GStreamer cache parent holds only the declared registry files.",
                       actions=("added",), condition="cache-parent"),
    ExpectedDifference("files", "/root/.cache", "The shared root cache parent holds only already-declared stock caches; no SeedDesk-specific cache is allowed.",
                       actions=("added",), condition="cache-parent"),
    ExpectedDifference("files", "/home/seedtest/.local/share/icons", "The shared icon parent may remain empty after the SeedDesk cursor themes are purged.",
                       actions=("added",), condition="empty-icons"),
    ExpectedDifference("files", "/home/seedtest/.local/share/themes", "The shared GTK theme parent may remain empty after the SeedDesk GTK themes are purged.",
                       actions=("added",), condition="empty-icons"),
    ExpectedDifference("files", "/home/seedtest/.local/share/flatpak/db", "The shared Flatpak PermissionStore directory may remain empty after SeedDesk camera setup and purge.",
                       actions=("added",), condition="empty-icons"),
    ExpectedDifference("files", "/home/seedtest/.local/share/flatpak", "The shared Flatpak user data parent holds only the declared empty PermissionStore directory.",
                       actions=("added",), condition="cache-parent"),
    ExpectedDifference("system_units", "seeddesk-login@.service",
                       "Uninstalling the host package runtime-masks seeddesk-login@.service until the next reboot; the post-reboot comparison allows no residue.",
                       actions=("added",), required_state=(("state", "masked-runtime"),), condition="live-login-mask"),
    *(ExpectedDifference(section, "*.scope", "Healthy PID-named stock process scopes change across sessions; failed or SeedDesk scopes remain unexpected.",
                         actions=("added", "removed"), required_state=(("load", "loaded"), ("active", "active"), ("sub", "running")),
                         condition="pid-scope") for section in ("runtime_system_units", "runtime_user_units")),
    ExpectedDifference("sysctl", "kernel.perf_event_max_sample_rate", "The kernel lowers its sampling rate under load; a proven reboot can reset a lowered rate to the boot default of 100000.",
                       actions=("changed",), condition="perf-rate"),
    ExpectedDifference("sysctl", "kernel.tainted", "The stock kernel logged a warning before the baseline was captured, and a proven reboot cleared its flag; a warning after the baseline and every other flag stay unexpected.",
                       actions=("changed",), condition="baseline-kernel-warning"),
    ExpectedDifference("sysctl", "kernel.tainted", "The virtual display driver's wait for a vertical blank timed out once, in a boot in which SeedDesk never ran; stock boots show the same warning, and every other warning or flag stays unexpected.",
                       actions=("changed",), condition="stock-display-warning"),
    *(ExpectedDifference("sysctl", name, "Purging newly installed systemd-coredump leaves this exact live setting until reboot; the post-reboot comparison must restore the baseline.",
                         actions=("changed",), condition="live-coredump") for name in COREDUMP_SYSCTLS),
    ExpectedDifference("runtime_system_units", "systemd-coredump.socket", "A purged coredump socket can remain loaded and listening until reboot; the post-reboot comparison allows no residue.",
                       actions=("added",), required_state=(("load", "not-found"), ("active", "active"), ("sub", "listening")),
                       condition="live-coredump"),
    *(ExpectedDifference(section, name, "The removed host package's boot-time settings leave this exact live value until reboot; uninstall never lowers live kernel limits, and the post-reboot comparison must restore the baseline.",
                         actions=("changed",), condition="live-host-kernel") for section, name in HOST_KERNEL_LIVE),
    *(ExpectedDifference("files", path, "The removed DDC access package records itself disabled until reboot, so a queued udev event cannot grant an adapter again; the post-reboot comparison allows no residue.",
                         actions=("added",), condition="power-tombstone") for path in DDC_TOMBSTONE),
    *(ExpectedDifference("files", path, "gpasswd backs up the database as it stood before removing the test account's sound/render membership; every other byte must equal the baseline.",
                         actions=("changed",), condition="group-backup") for path in GROUP_BACKUPS),
    ExpectedDifference("files", FWUPD_PENDING, "Mint's stock fwupd-refresh timer starts fwupd, which records its security-score history here; firmware history and approvals must be unchanged.",
                       actions=("changed",), condition="fwupd-pending"),
    *(ExpectedDifference(section, "*", "Apt's autoremove keeps this dependency only because installed packages recommend or suggest it; the capture's own simulation without those hints would remove it.",
                         actions=("added",), condition="hint-kept") for section in ("packages", "apt_auto", "files")),
    *(ExpectedDifference("files", path, "install-info updated the info index for a dependency apt keeps only because of recommends or suggests.",
                         actions=("changed",), condition="hint-kept-info") for path in INFO_INDEX),
    ExpectedDifference("files", "/usr/share/info/dir.old",
                       "install-info's update-info-dir backed up the pre-uninstall info index here while restoring /usr/share/info/dir to its exact baseline.",
                       actions=("changed",), condition="restored-info-backup"),
    ExpectedDifference("files", APPARMOR_DISABLE_DIR,
                       "Purging a dpkg dependency whose dh_apparmor postrm runs rmdir /etc/apparmor.d/disable removed this empty stock AppArmor directory.",
                       actions=("removed",), condition="dh-apparmor-disable-rmdir"),
    ExpectedDifference("files", FPRINT_STATE_DIR,
                       "D-Bus activation of the unchanged stock fprintd.service lets systemd apply its declared StateDirectoryMode=0700 to /var/lib/fprint.",
                       actions=("changed",), condition="fprintd-state-mode"),
    ExpectedDifference("files", TOUCHEGG_DIRECTORY + "*", "SeedDesk's session runs touchegg's stock autostart entry, and touchegg keeps an empty per-display lock in its own configuration directory.",
                       actions=("added",), condition="touchegg-lock"),
    ExpectedDifference("filtered_entries", "/var/lib/logrotate/status", "Stock logrotate records maintenance history independently of SeedDesk."),
    *(ExpectedDifference(section, "*", "The baseline apt simulation already offered to purge this package; its removal is unrelated to SeedDesk.",
                         actions=("removed",), condition="baseline-autoremove")
      for section in ("packages", "apt_auto", "files")),
)


# Initial conservative Arch control declarations. The first real control may
# discover additional stock churn; retain it as unexpected until investigated.
ARCH_EXPECTED_DIFFERENCES = tuple(rule for rule in EXPECTED_DIFFERENCES if rule.condition in (
    "session-scope", "transient-session", "stock-timer", "perf-rate", "baseline-kernel-warning", "stock-display-warning", "group-backup", "live-host-kernel", "live-login-mask",
    "power-tombstone", "cache-parent", "empty-icons", "nonnegative-counter",
    "x11-guard-account", "x11-guard-database")) + (
    *(ExpectedDifference("filtered_entries", rule.pattern, rule.reason, rule.subtree)
      for rule in ARCH_NOISE_FILTERS if rule.section == "files" and rule.pattern != "/var/lib/systemd/timers"),
    *(ExpectedDifference("runtime_system_units", name, "The baseline stock D-Bus service starts on demand and stops after its idle timeout.",
                        condition="stock-service") for name in ("systemd-hostnamed.service", "systemd-localed.service")),
    *(ExpectedDifference("files", "/home/seedtest/.config/" + name,
                        "Plasma rewrites this existing session/preferences file at login; new names and permission changes remain unexpected.",
                        actions=("changed",), condition="arch-desktop")
      for name in ("plasmashellrc", "ksmserverrc", "kdeglobals", "kwinrc", "plasma-org.kde.plasma.desktop-appletsrc")),
    ExpectedDifference("filtered_entries", "/var/lib/logrotate/status", "Stock logrotate records rotation times."),
)

# Profile declarations, deliberately independent of the package backend.
ARCH_EXPECTED_DIFFERENCES += (
    *(rule for rule in EXPECTED_DIFFERENCES if rule.pattern in ("/home/seedtest/SeedDesk", "/home/seedtest/.rustup")),
    *(rule for rule in EXPECTED_DIFFERENCES if rule.pattern.startswith("/home/seedtest/.cargo")
      or rule.pattern == "/var/lib/systemd/coredump"
      or rule.pattern == "/home/seedtest/.cache/gstreamer-1.0/registry.*.bin"),
    *(ExpectedDifference(section, "*", "Only exact baseline orphans and their exclusively owned paths may disappear in the disposable uninstall.",
                         actions=("removed",), condition="baseline-orphans")
      for section in ("packages", "pacman_dependencies", "package_owners", "files")),
    *(ExpectedDifference("files", path, "Stock Plasma updates this existing cache, output/preferences file or activity/index database; ownership and permissions must remain unchanged.",
                         actions=("changed",), condition="arch-desktop") for path in ARCH_EXISTING_DESKTOP_FILES),
    ExpectedDifference("files", "/home/seedtest/.cache/ksycoca6_*",
                       "Stock Plasma rebuilds its existing KDE service configuration cache when installed desktop entries change; ownership and permissions must remain unchanged.",
                       actions=("changed",), condition="arch-desktop"),
    ExpectedDifference("runtime_user_units", "gvfs-daemon.service",
                       "Removing the gvfs dependency leaves the running user session's gvfs-daemon active until reboot; the post-reboot comparison allows no residue.",
                       actions=("added",), required_state=(("load", "not-found"), ("active", "active"), ("sub", "running")),
                       condition="live-removed-gvfs"),
    *(ExpectedDifference(section, "run-user-*-gvfs.mount",
                         "Removing the gvfs dependency leaves the running user session's gvfs FUSE mount active until reboot; the post-reboot comparison allows no residue.",
                         actions=("added",), required_state=(("load", "loaded"), ("active", "active"), ("sub", "mounted")),
                         condition="live-removed-gvfs") for section in ("runtime_system_units", "runtime_user_units")),
    ExpectedDifference("files", "/home/seedtest/.cache/*", "Qt maintains Plasma's shader/pipeline caches; only the recorded cache path shapes with user ownership qualify.",
                       condition="arch-qt-cache"),
    ExpectedDifference("package_owners", "/home/seedtest/.cache/*", "These proven user-owned Qt cache leaves are generated and have no package owner.",
                       condition="arch-qt-cache"),
    ExpectedDifference("files", "/boot/loader/random-seed", "systemd-boot refreshes its existing 32-byte random seed at boot.",
                       actions=("changed",), required_state=(("type", "file"), ("mode", "0755"), ("uid", 0), ("gid", 0), ("size", 32))),
    *(ExpectedDifference("files", path, reason, actions=("changed",),
                         required_state=(("type", "file"), ("mode", "0644"), ("uid", 0), ("gid", 0)))
      for path, reason in (("/etc/.updated", "systemd-update-done records the boot-time /usr update stamp."),
                           ("/var/lib/lastlog/lastlog2.db", "Stock pam_lastlog2 records each graphical and SSH login."))),
    *(ExpectedDifference("runtime_system_units", name, "This unchanged stock socket, dispatcher or boot-update service starts on demand or finishes a one-shot update.",
                         condition="arch-stock-unit") for name in ARCH_STOCK_UNITS),
    *(ExpectedDifference(section, "dbus-:*-" + name + "@0.service", "Plasma activates this unchanged stock D-Bus helper under a transient bus connection name; only healthy matching runtime/file-list entries qualify, or after a reboot the file-list entry of one that exited during the capture.",
                         actions=("added", "removed"), condition="arch-dbus-helper")
      for section in ("system_units", "runtime_system_units") for name in ARCH_DBUS_HELPERS),
    ExpectedDifference("runtime_user_units", "drkonqi-coredump-pickup.service",
                       # not downloaded: cites the stock unit's source.
                       "The unchanged stock v6.7.5 pickup unit sets RuntimeMaxSec=30 minutes and times out after stock idle; require Result=timeout. Source: https://raw.githubusercontent.com/KDE/drkonqi/v6.7.5/src/coredump/processor/drkonqi-coredump-pickup.service.cmake",
                       condition="arch-pickup-timeout"),
    *(ExpectedDifference(section, "dev-disk-by*", "zram-generator reformats RAM swap with a new UUID at boot; aliases must resolve to healthy zram swap with unchanged configuration.",
                         actions=("added", "removed"), condition="arch-zram-alias")
      for section in ("runtime_system_units", "runtime_user_units")),
    *(ExpectedDifference("sysctl", name, "The kernel derives the shared fanotify mark limit from available memory at boot; both aliases must agree within the kernel's default range, across a proven reboot.",
                         actions=("changed",), condition="arch-fanotify-boot")
      for name in ("fs.fanotify.max_user_marks", "user.max_fanotify_marks")),
)
# Noble package/boot rules apply to Ubuntu too. Mint-only desktop files and
# the maintainer's explicitly accepted touchegg residue do not carry over.
GNOME_STOCK_UNITS = {"geoclue.service": "static", "systemd-timedated.service": "static"}
GNOME_TRACKER_ROOT = "/home/seedtest/.cache/tracker3/files/"
GNOME_TRACKER_DATABASES = ("meta.db", *("http%3A%2F%2Ftracker.api.gnome.org%2Fontology%2Fv3%2Ftracker%23" + name + ".db"
                                        for name in ("Audio", "Documents", "FileSystem", "Pictures", "Software", "Video")))
GNOME_EXISTING_FILES = (
    *(GNOME_TRACKER_ROOT + name + suffix for name in GNOME_TRACKER_DATABASES for suffix in ("", "-shm", "-wal")),
    GNOME_TRACKER_ROOT + "last-crawl.txt",
    "/home/seedtest/.local/share/gvfs-metadata/root",
)
NAUTILUS_TAGS = "/home/seedtest/.local/share/nautilus/tags/meta.db"
ACCOUNTS_SERVICE_RECORD = "/var/lib/AccountsService/users/seedtest"
FIRMWARE_UPDATER_DATA = "/home/seedtest/snap/firmware-updater"
FIRMWARE_UPDATER_TIMER = "snap.firmware-updater.firmware-notifier.timer"
# Caches a stock apt configuration file makes every `apt update` or package change rewrite.
UBUNTU_APT_HOOK_FILES = {
    **{"/var/lib/ubuntu-advantage/apt-esm/var/" + name: "/etc/apt/apt.conf.d/20apt-esm-hook.conf" for name in (
        "cache/apt/pkgcache.bin", "cache/apt/srcpkgcache.bin", "lib/apt/lists/esm.ubuntu.com_apps_ubuntu_dists_noble-apps-*")},
    "/var/lib/update-notifier/updates-available": "/etc/apt/apt.conf.d/99update-notifier",
}
NAMESPACE_LIMITS = tuple("user.max_" + name + "_namespaces" for name in
                        ("cgroup", "ipc", "mnt", "net", "pid", "time", "user", "uts"))
THREAD_LIMITS = ("kernel.threads-max", *NAMESPACE_LIMITS)
UBUNTU_EXPECTED_DIFFERENCES = tuple(rule for rule in EXPECTED_DIFFERENCES
    if not rule.pattern.startswith(("/home/seedtest/.linuxmint/", "/home/seedtest/.config/nemo/"))
    and rule.condition != "touchegg-lock") + (
    *(ExpectedDifference("runtime_system_units", name, "This unchanged baseline GNOME D-Bus service starts on demand and stops at idle.",
                         condition="gnome-stock-unit") for name in GNOME_STOCK_UNITS),
    ExpectedDifference("runtime_user_units", "app-gnome-*.scope", "Healthy PID-named GNOME scopes qualify only with an unchanged vendor autostart or application file.",
                       actions=("added", "removed"), required_state=tuple(HEALTHY_SCOPE.items()), condition="vendor-autostart"),
    *(ExpectedDifference("files", path, "The stock GNOME desktop rewrites this existing index or metadata file; type, owner and permissions must remain unchanged.",
                         actions=("changed",), condition="existing-user-file") for path in GNOME_EXISTING_FILES),
    ExpectedDifference("files", "/home/seedtest/.config/ibus/bus/*-unix-wayland-*", "IBus rewrites its existing Wayland bus address at login.",
                       actions=("changed",), condition="gnome-bus-file"),
    ExpectedDifference("files", "/home/seedtest/.local/share/icc/edid-*.icc", "The stock GNOME colour service regenerates its existing EDID colour profile at login.",
                       actions=("changed",), condition="gnome-colour-file"),
    ExpectedDifference("files", "/home/seedtest/.config/tiling-assistant*", "Ubuntu's stock Tiling Assistant creates only its exact empty restore record and parent.",
                       actions=("added",), condition="empty-tiling-restore"),
    # not downloaded: cites the kernel source the defaults come from.
    *(ExpectedDifference("sysctl", name, "The boot kernel derives thread and namespace defaults from available RAM; across a proven reboot allow only the measured one-thread rounding change with every namespace still half the thread limit. Source: https://raw.githubusercontent.com/torvalds/linux/v6.8/kernel/fork.c",
                         actions=("changed",), condition="boot-thread-rounding") for name in THREAD_LIMITS),
    # not downloaded: cites the kernel source the rounding comes from.
    *(ExpectedDifference("sysctl", name, "TCP/UDP memory defaults derive from boot-time free pages; allow only a one-page middle-threshold rounding with unchanged outer thresholds, the kernel's exact formula and TCP's threshold half UDP's. Sources: https://raw.githubusercontent.com/torvalds/linux/v6.8/net/ipv4/tcp.c and udp.c",
                         actions=("changed",), condition="boot-network-rounding") for name in ("net.ipv4.tcp_mem", "net.ipv4.udp_mem")),
    ExpectedDifference("files", "/var/lib/snapd/state.json", "snapd updates only its two boot IDs, each matching its snapshot's boot, keeps its notices in no fixed order, rotates its timing records with those of its own start and drops changes finished more than a day earlier with exactly their tasks; all installed snaps, tasks, configuration and other state must remain identical.",
                       actions=("changed",), required_state=(("type", "file"), ("mode", "0600"), ("uid", 0), ("gid", 0)),
                       condition="snapd-boot-state"),
    *(ExpectedDifference("files", NAUTILUS_TAGS + suffix, "Nautilus, which the stock desktop starts at login, keeps SQLite's side files beside its existing tag database while it runs.",
                         condition="nautilus-side-file") for suffix in ("-shm", "-wal")),
    ExpectedDifference("files", ACCOUNTS_SERVICE_RECORD, "The stock accounts-daemon rewrites this unchanged account record at login, readable only by root.",
                       actions=("changed",), condition="accounts-service-mode"),
    *(ExpectedDifference("files", pattern, "The unchanged stock apt configuration in " + hook + " rewrites this existing cache after package work.",
                         actions=("changed",), condition="stock-apt-hook") for pattern, hook in UBUNTU_APT_HOOK_FILES.items()),
    ExpectedDifference("files", FIRMWARE_UPDATER_DATA, "The baseline timer of Ubuntu's firmware-updater snap starts it, and snapd creates the snap's own data folder.", True,
                       actions=("added",), condition="firmware-updater"),
    *(ExpectedDifference(section, "run-snapd-ns-firmware*updater.mnt.mount", "snapd keeps the mount namespace of the firmware-updater snap its baseline timer started.",
                         actions=("added", "removed"), required_state=(("load", "loaded"), ("active", "active"), ("sub", "mounted")),
                         condition="firmware-updater") for section in ("runtime_system_units", "runtime_user_units")),
    *(ExpectedDifference(section, "dev-disk-by*diskseq-*.device",
                         "The kernel numbers disks in the order each boot attaches them, and Ubuntu's snaps attach theirs in parallel; across a proven reboot the same disks may only trade numbers one for one.",
                         actions=("added", "removed"), required_state=(("load", "loaded"), ("active", "active"), ("sub", "plugged")),
                         condition="boot-disk-sequence") for section in ("runtime_system_units", "runtime_user_units")),
)
EXPECTED_BY_PROFILE = {"mint": EXPECTED_DIFFERENCES, "arch": ARCH_EXPECTED_DIFFERENCES,
                       "ubuntu": UBUNTU_EXPECTED_DIFFERENCES}

# Arch seatd sysusers input verified against the pinned run's hash
# (https://gitlab.archlinux.org/archlinux/packaging/packages/seatd/-/blob/c60f8d0012970695cab9e330411daab83f9a1632/sysuser.conf);
# systemd-sysusers creates identities without deleting them on removal
# (https://github.com/systemd/systemd/blob/v257/man/systemd-sysusers.xml).
STOCK_SYSUSERS_GROUPS = {"arch": {"seat": {
    "package": "seatd", "version": "0.9.3-1", "path": "/usr/lib/sysusers.d/seatd.conf",
    "sha256": "e833292adf5da25b5258a5209c258f0e4c12e1d6fe81cf228fd0cfb575080d78"}}}
GROUP_DATABASES = ("/etc/group", "/etc/group-", "/etc/gshadow", "/etc/gshadow-")
EVOLUTION_EVIDENCE = {EVOLUTION_SYSTEM_CALENDAR: 65536, EVOLUTION_SYSTEM_TASKS: 65536}
BOUNDED_FILE_EVIDENCE = {"mint": {FPRINTD_UNIT: 16384, **EVOLUTION_EVIDENCE},
                         "arch": {PLASMA_FEEDBACK_FILE: 4096},
                         "fedora": EVOLUTION_EVIDENCE,
                         "ubuntu": {**EVOLUTION_EVIDENCE, FPRINTD_UNIT: 16384, "/var/lib/snapd/state.json": 1024 * 1024,
                                    "/home/seedtest/.config/tiling-assistant/tiledSessionRestore.json": 4096}}
# Plasma's fifth start schedules KUserFeedback encouragement after 30 s (seen 30 min before
# SeedDesk), writing LastEncouragement to per-app and global QSettings:
# https://github.com/KDE/plasma-workspace/blob/v6.7.5/shell/userfeedback.cpp and https://github.com/KDE/kuserfeedback/blob/v6.30.0/src/provider/core/provider.cpp
ARCH_EXPECTED_DIFFERENCES += (
    *(rule for rule in UBUNTU_EXPECTED_DIFFERENCES if rule.condition == "boot-network-rounding"),
    *(ExpectedDifference("files", path, "Stock plasmashell's fifth-start feedback encouragement writes KDE's global LastEncouragement timestamp; SeedDesk user purge preserves this KDE file.",
                         actions=("added", "changed"), condition="plasma-feedback")
      for path in (PLASMA_FEEDBACK_DIRECTORY, PLASMA_FEEDBACK_FILE)),
    ExpectedDifference("files", BLUEDEVIL_CONFIG,
                       "Stock Plasma's bluedevil KDED module saves its adapter launch state in this file on session shutdown.",
                       actions=("added", "changed"), condition="arch-bluedevil-config"),
    ExpectedDifference("groups", "seat", "seatd's verified sysusers input creates an empty system group; systemd-sysusers and pacman leave it after package removal.",
                       actions=("added",), condition="stock-sysusers-group"),
    *(ExpectedDifference("files", path, "Only the proven seatd-created empty seat row remains; require exact row bytes and every other account-database byte unchanged.",
                         actions=("changed",), condition="stock-sysusers-database") for path in GROUP_DATABASES),
    ExpectedDifference("users", "*", "A removed dependency's verified sysusers.d file created this locked system account; systemd-sysusers and pacman keep system identities after removal.",
                       actions=("added",), condition="dependency-sysusers-user"),
    ExpectedDifference("groups", "*", "A removed dependency's verified sysusers.d file created this system group; systemd-sysusers and pacman keep system identities after removal.",
                       actions=("added",), condition="dependency-sysusers-group"),
    ExpectedDifference("groups", "*", "A removed dependency's verified sysusers.d file added its new locked system user to this stock group; systemd-sysusers keeps that membership after removal.",
                       actions=("changed",), condition="dependency-sysusers-membership"),
    *(ExpectedDifference("files", path, "Only verified removed-dependency sysusers identities/memberships and retained SeedDesk rows remain; every other account-database byte matches the baseline.",
                         actions=("added", "changed"), condition="dependency-sysusers-database") for path in ACCOUNT_DATABASES),
)
# Both distributions that start D-Bus services through dbus-broker share this rule.
A11Y_REGISTRY_RULE = ExpectedDifference(
    "runtime_user_units", "dbus-:*-org.a11y.atspi.Registry@0.service",
    "dbus-broker names the stock accessibility Registry's unit after the bus connection that first asked for it, whose number differs between logins; exactly one healthy Registry with an unchanged activation file must run on both sides.",
    actions=("added", "removed"), condition="accessibility-registry")
ARCH_EXPECTED_DIFFERENCES += (A11Y_REGISTRY_RULE,)
EXPECTED_BY_PROFILE["arch"] = ARCH_EXPECTED_DIFFERENCES

# Fedora starts with shared profile declarations and adds stock churn only after a control measures
# and explains it;
# semodule rebuilds the SELinux store when loading or removing
# root/package/spawner/selinux-seeddesk-login.cil.
SELINUX_STORE = "/var/lib/selinux/targeted/active"
SELINUX_LOGIN_MODULE = SELINUX_STORE + "/modules/400/seeddesk-login"
SELINUX_COMMIT_COUNTER = SELINUX_STORE + "/commit_num"
SELINUX_REBUILT_FILES = ("/etc/selinux/targeted/policy/policy.*", SELINUX_STORE + "/policy.kern",
                         SELINUX_STORE + "/policy.linked", SELINUX_STORE + "/modules_checksum", SELINUX_COMMIT_COUNTER)

# One of five Fedora baselines already held fontconfig's second cache directory, so a login can also make it later.
FONTCONFIG_FALLBACK = "/home/seedtest/.fontconfig"
# fwupd shares the metadata it downloads through passim, which names the copy by its SHA-256.
LVFS_METADATA = "/var/lib/fwupd/metadata/lvfs/firmware.xml.zst"
PASSIM_DATA = "/var/lib/passim/data"
FEDORA_EXPECTED_DIFFERENCES = tuple(rule for rule in EXPECTED_DIFFERENCES if rule.condition in (
    "session-scope", "transient-session", "stock-timer", "perf-rate", "baseline-kernel-warning", "stock-display-warning", "nonnegative-counter", "stock-anacron",
    "ibus-socket", "group-backup", "live-host-kernel", "live-login-mask", "power-tombstone", "empty-icons",
    "empty-evolution-calendar", "x11-guard-account", "x11-guard-database") or rule.pattern in (
    "/etc/cups/subscriptions.conf", "/etc/cups/subscriptions.conf.O", "/var/lib/plymouth/boot-duration",
    "/home/seedtest/.cache/gstreamer-1.0/registry.*.bin", "/home/seedtest/.local/share/evolution/addressbook/system/contacts.db",
    "/home/seedtest/.local/share/flatpak",
    "systemd-hostnamed.service", "systemd-localed.service")) + (
    *(ExpectedDifference("filtered_entries", rule.pattern, rule.reason, rule.subtree)
      for rule in RPM_NOISE_FILTERS if rule.section == "files" and rule.pattern != "/var/lib/systemd/timers"),
    *(rule for rule in UBUNTU_EXPECTED_DIFFERENCES if rule.condition in (
        "gnome-stock-unit", "vendor-autostart", "gnome-bus-file", "gnome-colour-file", "gvfs-root-journal", "gvfs-tree-temporary",
        "boot-network-rounding")),
    *(rule for rule in ARCH_EXPECTED_DIFFERENCES if rule.condition == "arch-zram-alias" or rule.pattern == "/var/lib/lastlog/lastlog2.db"),
    *(ExpectedDifference("files", path, reason, actions=("changed",), condition="existing-user-file")
      for path, reason in FEDORA_USER_FILES.items()),
    ExpectedDifference("files", FONTCONFIG_FALLBACK, "Fedora's unchanged font configuration names this second cache directory; only its tag and font caches qualify.", True,
                       actions=("added",), condition="fontconfig-fallback-cache"),
    ExpectedDifference("files", PASSIM_DATA + "/*-firmware.xml.zst", "The stock passim daemon shares exactly the firmware metadata fwupd last downloaded; name, content and fwupd's own copy agree.",
                       actions=("added", "removed"), condition="passim-firmware-metadata"),
    ExpectedDifference("files", "/home/seedtest/.local/share/gnome-shell/notifications",
                       "GNOME Shell rewrites or removes its persisted notifications file when no notifications remain after a session restart.",
                       actions=("removed", "changed"), condition="existing-user-file"),
    *(ExpectedDifference("files", path, reason, actions=("changed",), condition="fedora-stock-file")
      for path, (_, _, reason) in FEDORA_STOCK_FILES.items()),
    *(ExpectedDifference("runtime_user_units" if listing == "global_user_units" else "runtime_system_units", name,
                         FEDORA_STOCK_UNIT_REASONS.get(name, FEDORA_STOCK_UNIT_REASONS["virtqemud.service"]), condition="fedora-stock-unit")
      for name, (listing, _, _) in FEDORA_STOCK_UNITS.items()),
    *(rule for rule in EXPECTED_DIFFERENCES if rule.condition == "stock-plocate"),
    *(ExpectedDifference("package_owners", path, "The installed " + package + " package owns this file, which its daily stock timer creates.",
                         actions=("added",), condition="fedora-package-file") for path, package in FEDORA_PACKAGE_FILES.items()),
    *(ExpectedDifference("files", path, "The enabled daily " + timer + " records its rotation times here.",
                         actions=("added", "changed"), condition="fedora-timer-file")
      for path, (timer, _) in FEDORA_TIMER_FILES.items()),
    ExpectedDifference("files", UNBOUND_ROOT_KEY, "The enabled daily unbound-anchor run replaces the packaged trust-anchor link with the fetched DNSSEC root anchor, owned by the unbound account.",
                       actions=("changed",), condition="unbound-anchor-key"),
    ExpectedDifference("files", TYPING_BOOSTER_LOG + ".*", "IBus Typing Booster rotates its existing log at the date change, keeping the previous day's log under a dated name.",
                       actions=("added",), condition="rotated-user-log"),
    ExpectedDifference("runtime_user_units", "dbus-:*@0.service", "GNOME Shell activates this stock session D-Bus service under a transient bus-connection name; only declared services with unchanged activation files and healthy states qualify.",
                       actions=("added", "removed"), condition="gnome-dbus-activation"),
    A11Y_REGISTRY_RULE,
)
FEDORA_EXPECTED_DIFFERENCES += (
    *(ExpectedDifference("files", pattern,
                         "SeedDesk's package loads its seeddesk-login SELinux rule with semodule, which keeps the module in the policy store while the package is installed.",
                         actions=("added",), required_state=(("uid", 0), ("gid", 0)), condition="selinux-login-module")
      for pattern in (SELINUX_LOGIN_MODULE, SELINUX_LOGIN_MODULE + "/*")),
    *(ExpectedDifference("files", pattern,
                         "semodule rebuilds the active policy when SeedDesk's package loads or removes its rule; the policy files return to their baseline bytes on removal and only the store's commit counter stays advanced.",
                         actions=("changed",), condition="selinux-policy-rebuild")
      for pattern in SELINUX_REBUILT_FILES),
    ExpectedDifference("files", DCONF_DATABASE,
                       "Only stock GNOME settings changed in the account's dconf database, as the captures' key dumps show; SeedDesk answers settings through its portal and writes none.",
                       actions=("changed",), required_state=(("uid", 1000), ("mode", "0644")), condition="dconf-stock-keys"),
    ExpectedDifference("files", "/home/seedtest/.cache/gnome-software/appstream/components.xmlb",
                       "The stock GNOME Software rebuilds its existing AppStream cache when the installed package set changes.",
                       actions=("changed",)),
    ExpectedDifference("files", "/home/seedtest/.cache/event-sound-cache.tdb.*",
                       "libcanberra in the stock GNOME session regenerates its event-sound lookup cache, as Mint and Ubuntu measure; Fedora's idle control played no event sound.",
                       actions=("added", "changed")),
    ExpectedDifference("files", "*", "rpm leaves this directory it made, or this link a scriptlet made, for a dependency the run installed and the uninstall removed; it holds nothing else.",
                       actions=("added",), condition="dependency-leftover"),)
# rpm and dnf5 record every install and removal in their databases, as dpkg
# does in its status file; the files are measured, their content is history.
FEDORA_EXPECTED_DIFFERENCES += tuple(
    ExpectedDifference("files", path, "Package-manager history/database bookkeeping records install and removal.", actions=("changed",))
    for path in ("/usr/lib/sysimage/rpm/rpmdb.sqlite", "/usr/lib/sysimage/libdnf5/nevras.toml",
                 "/usr/lib/sysimage/libdnf5/packages.toml", "/usr/lib/sysimage/libdnf5/system.toml",
                 "/usr/lib/sysimage/libdnf5/transaction_history.sqlite",
                 "/usr/lib/sysimage/libdnf5/transaction_history.sqlite-shm",
                 "/usr/lib/sysimage/libdnf5/transaction_history.sqlite-wal")) + (
    ExpectedDifference("files", "/usr/lib/fontconfig/cache/*-le64.cache-*",
                       "fontconfig's rpm file trigger rebuilds the system font cache whenever packages add or remove fonts; ownership and permissions must stay root's.",
                       actions=("added", "changed"), required_state=(("uid", 0), ("mode", "0644"))),)
# A Fedora run retains its checkout and pinned toolchain like every guest that
# installs SeedDesk; its other installation residue is measured, not assumed.
FEDORA_EXPECTED_DIFFERENCES += tuple(rule for rule in EXPECTED_DIFFERENCES
                                     if rule.pattern in ("/home/seedtest/SeedDesk", "/home/seedtest/.rustup"))
EXPECTED_BY_PROFILE["fedora"] = FEDORA_EXPECTED_DIFFERENCES


def coverage(backend: str = "dpkg", profile: str = "mint") -> dict:
    result = {"roots": list(roots(backend)), "runtime_roots": list(RUNTIME_ROOTS),
            "cgroup_roots": list(CGROUP_ROOTS), "cgroup_content": "names and metadata only; counters are volatile",
            "user_manager": "seedtest", "noise_policy": [asdict(rule) for rule in noise_filters(backend)],
            "metadata_only_content": METADATA_ONLY_CONTENT.get(profile, {}),
            "bounded_file_evidence": {**BOUNDED_FILE_EVIDENCE.get(profile, {}), PROVIDER_RECORD: 65536},
            "gvfs_journals": "SHA-256 of each entry of a valid GVfs metadata journal, in order",
            "stock_sysusers_groups": STOCK_SYSUSERS_GROUPS.get(profile, {}),
            "failed_unit_results": "Exact systemd Result for failed services, queried from their owning manager in batches of at most 64 units.",
            "device_aliases": "Resolved /dev/disk/by-uuid and by-label symlink targets, used only as runtime alias evidence.",
            "excluded_sysctl_trees": EXCLUDED_SYSCTL_TREES,
            "account_database_hash": "SHA-256 excluding only systemd-coredump and seeddesk-x11-guard rows, alongside the full hash",
            "anacron_jobs": "baseline job identifiers read from /etc/anacrontab",
            "boot_identity": "kernel.random.boot_id retained only as reboot evidence, not a state difference",
            "unavailable_sysctls": [asdict(rule) for rule in UNAVAILABLE_SYSCTLS]}

    result.update(package_policy(backend).evidence)
    return result


def filter_index(section: str, key: str, backend: str = "dpkg") -> int | None:
    return next((index for index, rule in enumerate(noise_filters(backend))
                 if rule.section == section and rule.matches(key)), None)


def filter_report(counts: list[int], backend: str = "dpkg") -> list[dict]:
    rules = noise_filters(backend)
    if len(counts) != len(rules):
        raise ValueError("one count is required for every declared noise filter")
    return [{**asdict(rule), "hidden_entries": count} for rule, count in zip(rules, counts)]


def without_test_membership(data: bytes, user: str = "seedtest") -> bytes:
    """
    Group/gshadow database with the account removed from DEVICE_GROUPS and the X11 guard row
    stripped;
    SeedDesk's package creates that row, so post-install backups contain it alongside the membership
    change.
    """
    lines = []
    for line in data.split(b"\n"):
        if line.startswith(X11_GUARD_ACCOUNT.encode() + b":"):
            continue
        fields = line.split(b":")
        if len(fields) >= 4 and fields[0].decode(errors="replace") in DEVICE_GROUPS:
            members = [member for member in fields[-1].split(b",") if member and member != user.encode()]
            fields[-1] = b",".join(members)
            line = b":".join(fields)
        lines.append(line)
    return b"\n".join(lines)


def without_sysusers_and_retained(
    data: bytes, path: str, origins: dict, *, strip_test_membership: bool = False, user: str = "seedtest"
) -> bytes:
    """Strip retained identities, verified dependency sysusers rows/memberships,
    and optionally the test account's DEVICE_GROUPS memberships."""
    is_group_db = path in GROUP_DATABASES
    drop_prefixes = list(RETAINED_IDENTITY_ROWS)
    if is_group_db:
        drop_prefixes.extend(name.encode() + b":" for name in origins.get("groups", ()))
    else:
        drop_prefixes.extend(name.encode() + b":" for name in origins.get("users", ()))
    drop_tuple = tuple(drop_prefixes)
    membership_drops = origins.get("memberships", {}) if is_group_db else {}
    lines = []
    for line in data.splitlines(keepends=True):
        if line.startswith(drop_tuple):
            continue
        if is_group_db:
            body = line[:-1] if line.endswith(b"\n") else line
            newline = b"\n" if line.endswith(b"\n") else b""
            fields = body.split(b":")
            if len(fields) >= 4:
                group_name = fields[0].decode(errors="replace")
                dropped = {member.encode() for member in membership_drops.get(group_name, ())}
                if strip_test_membership and group_name in DEVICE_GROUPS:
                    dropped.add(user.encode())
                if dropped:
                    members = [member for member in fields[-1].split(b",") if member and member not in dropped]
                    fields[-1] = b",".join(members)
                    line = b":".join(fields) + newline
        lines.append(line)
    return b"".join(lines)


def _sysusers_sources(origins: dict) -> list[dict]:
    sources: list[dict] = []
    for section in ("users", "groups"):
        for record in (origins.get(section) or {}).values():
            if isinstance(record, dict) and isinstance(record.get("source"), dict):
                sources.append(record["source"])
    for members in (origins.get("memberships") or {}).values():
        if isinstance(members, dict):
            for record in members.values():
                if isinstance(record, dict) and isinstance(record.get("source"), dict):
                    sources.append(record["source"])
    return sources


def _sysusers_database_matches(
    key: str, new: dict, hashes: dict, before_databases: dict, *, allow_test_membership: bool
) -> bool:
    old = before_databases.get(key)
    primary = before_databases.get(key[:-1]) if key.endswith("-") else None
    metadata = old if old is not None else primary
    candidate_hashes = [hashes.get("without_sysusers_sha256")]
    if allow_test_membership:
        candidate_hashes.append(hashes.get("without_sysusers_and_test_membership_sha256"))
    valid_hashes = [hashed for hashed in candidate_hashes if hashed is not None]
    content_matches = any(
        record is not None and record.get("without_coredump_sha256") is not None
        and record["without_coredump_sha256"] in valid_hashes
        for record in (old, primary)
    )
    return (metadata is not None and content_matches and _same_file_meta(metadata, new)
            and _is_entry(metadata) and not new.get("error"))


def file_state(record: dict) -> dict:
    """Directory allocation does not shrink on ext4; retain its other metadata."""
    return {key: value for key, value in record.items()
            if key != "hash_hint" and not (key == "size" and record.get("type") == "directory")}


def reusable_hash(previous: dict | None, hint: list[int]) -> str | None:
    if (previous and previous.get("type") == "file" and previous.get("hash_hint") == hint
            and previous.get("sha256") and not previous.get("error")):
        return previous["sha256"]
    return None


def unit_declares_state_directory(text: str, name: str, mode: str) -> bool:
    in_service = False
    state_dirs: set[str] = set()
    state_mode: str | None = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            in_service = line == "[Service]"
            continue
        if not in_service or "=" not in line:
            continue
        key, value = (part.strip() for part in line.split("=", 1))
        if key == "StateDirectory":
            if not value:
                state_dirs.clear()
            else:
                state_dirs.update(value.split())
        elif key == "StateDirectoryMode":
            state_mode = value or None
    return name in state_dirs and state_mode == mode


def _is_entry(state: dict, kind: str = "file", *, owner: tuple | list | None = None,
              modes: tuple[str, ...] | str | None = None) -> bool:
    if state.get("type") != kind or state.get("error"):
        return False
    if owner is not None and (state.get("uid"), state.get("gid")) != tuple(owner):
        return False
    if modes is not None:
        allowed = (modes,) if isinstance(modes, str) else modes
        if state.get("mode") not in allowed:
            return False
    return True


def _same_file_meta(old: dict, new: dict) -> bool:
    return all(old.get(field) == new.get(field) for field in ("type", "mode", "uid", "gid"))


def _unchanged_file(before: dict, after: dict, path: str, *, owner: tuple | None = None) -> bool:
    record = before["files"].get(path)
    return (record is not None and _is_entry(record, owner=owner)
            and file_state(record) == file_state(after["files"].get(path, {})))


def _account_database_matches(key: str, value: dict, context: dict) -> bool:
    # Account creation backs up the pre-change *current* database. An old
    # backup may have lagged it already before SeedDesk was installed.
    old = context["account_databases"].get(key)
    new = value["after"] if "after" in value else value
    primary = context["account_databases"].get(key[:-1]) if key.endswith("-") else None
    metadata = old if old is not None else primary
    hashes = [new.get("without_coredump_sha256")]
    if key in GROUP_BACKUPS:
        # Compose the existing exact gpasswd backup exception: only the
        # test account's audio/render membership can additionally differ.
        hashes.append(new.get("without_coredump_and_test_membership_sha256"))
    valid_hashes = [hashed for hashed in hashes if hashed is not None]
    content_matches = any(record is not None and record.get("without_coredump_sha256") is not None
                          and record["without_coredump_sha256"] in valid_hashes
                          for record in (old, primary))
    return (metadata is not None and content_matches and _same_file_meta(metadata, new)
            and _is_entry(metadata) and not new.get("error"))


def fprintd_unit_enforces_mode(before: dict, after: dict, mode: str = "0700") -> bool:
    if not _unchanged_file(before, after, FPRINTD_UNIT, owner=(0, 0)):
        return False
    old = before["files"][FPRINTD_UNIT]
    text = old.get("content_evidence")
    if (not isinstance(text, str) or len(text.encode()) > 16384
            or hashlib.sha256(text.encode()).hexdigest() != old.get("sha256")):
        return False
    return unit_declares_state_directory(text, "fprint", mode)


def compare(before: dict, after: dict) -> dict:
    """
    Compare two snapshots, including uninstall to stock; incompatible collection policies must never
    produce an apparent clean diff,
    and incomplete reads remain explicit even when readable state is identical.
    """
    backend = before.get("coverage", {}).get("package_backend", "dpkg")
    noise_filters(backend)
    profile = before.get("guest_profile", "mint")
    if profile not in EXPECTED_BY_PROFILE or after.get("guest_profile", "mint") != profile:
        raise ValueError("snapshots have different or unknown guest profiles")
    for snapshot in (before, after):
        if snapshot.get("schema") != SCHEMA_VERSION:
            raise ValueError("unsupported footprint snapshot schema")
        if any(section not in snapshot for section in sections(backend)):
            raise ValueError("footprint snapshot is missing a measured section")
        if "autoremove_candidates" not in snapshot:
            raise ValueError("footprint snapshot is missing baseline autoremove evidence")
        if "anacron_jobs" not in snapshot:
            raise ValueError("footprint snapshot is missing baseline anacron evidence")
        if "boot_id" not in snapshot:
            raise ValueError("footprint snapshot is missing boot identity evidence")
    if before["coverage"] != after["coverage"]:
        raise ValueError("snapshots have different roots or noise policies")
    changes = {}
    for section in sections(backend):
        old, new = before[section], after[section]
        normalize = file_state if section == "files" else lambda value: value
        added = {key: normalize(new[key]) for key in sorted(new.keys() - old.keys())}
        removed = {key: normalize(old[key]) for key in sorted(old.keys() - new.keys())}
        changed = {key: {"before": normalize(old[key]), "after": normalize(new[key])}
                   for key in sorted(old.keys() & new.keys()) if normalize(old[key]) != normalize(new[key])}
        changes[section] = {"added": added, "removed": removed, "changed": changed}
    errors = {"before": before.get("errors", []), "after": after.get("errors", [])}
    sides = (("before", before), ("after", after))
    dconf_changes = dconf_changed_keys(before, after)
    return {
        "schema": SCHEMA_VERSION, "before": before["label"], "after": after["label"],
        "complete": before.get("complete") is True and after.get("complete") is True
                    and not any(errors.values()),
        "changes": changes, "errors": errors,
        "filters": {"before": before["filters"], "after": after["filters"]},
        "expectation_context": {
            "guest_profile": profile,
            "restores_crash_provider": installed_package(before, OLD_CRASH_PROVIDER) is not None,
            **{key: value for key, value in package_policy(backend).evidence.items() if key == "package_backend"},
            "autoremove_candidates": before["autoremove_candidates"],
            "stock_timers": [timer for timer in before["system_units"]
                             if re.fullmatch(r"[A-Za-z0-9_.@:-]+\.timer", timer) and "seeddesk" not in timer.lower()],
            "anacron_jobs": [name for name in before["anacron_jobs"] if "seeddesk" not in name.lower()],
            "boot_ids": [before["boot_id"], after["boot_id"]],
            "captured_at": after.get("captured_at"),
            "baseline_captured_at": before.get("captured_at"),
            "thread_limits": {side: [data["sysctl"].get(name, {}).get("value") for name in THREAD_LIMITS]
                              for side, data in sides},
            "network_limits": {side: [data["sysctl"].get(name, {}).get("value", "") for name in ("net.ipv4.tcp_mem", "net.ipv4.udp_mem")]
                               for side, data in sides},
            "vendor_desktop_files": [path for path in before["files"]
                                     if path.startswith(("/etc/xdg/autostart/", "/usr/share/applications/"))
                                     and _unchanged_file(before, after, path)],
            "gnome_stock_units": [name for name, state in GNOME_STOCK_UNITS.items()
                                  if before["system_units"].get(name, {}).get("state") == state
                                  and before["system_units"].get(name) == after["system_units"].get(name)
                                  and any(_unchanged_file(before, after, path)
                                          for path in ("/usr/lib/systemd/system/" + name, "/lib/systemd/system/" + name))],
            "dconf_changes": dconf_changes,
            # Only the recorder knows which boots ran the desktop; without its word, this one did.
            "seeddesk_ran": after.get("seeddesk_ran", True),
            "kernel_warnings": {side: data.get("kernel_warnings", []) for side, data in sides},
            "dconf_values": "\n".join(value for key, value in dconf_keys(after.get("dconf_user") or "").items()
                                      if key in (dconf_changes or ())),
            "gvfs_root_journals": [path for path, record in before["files"].items()
                                   if re.fullmatch(r"/home/seedtest/\.local/share/gvfs-metadata/(?:root|home)-[0-9a-f]{8}\.log", path)
                                   and _is_entry(record)],
            "gvfs_trees": [path for path in ("/home/seedtest/.local/share/gvfs-metadata/root", "/home/seedtest/.local/share/gvfs-metadata/home")
                           if all(_is_entry(data["files"].get(path, {}), owner=None) for _side, data in sides)],
            "nautilus_tags": NAUTILUS_TAGS in before["files"] and NAUTILUS_TAGS in after["files"],
            "apt_hooks": [path for path in sorted(set(UBUNTU_APT_HOOK_FILES.values())) if _unchanged_file(before, after, path, owner=(0, 0))],
            "firmware_updater_timer": (before["global_user_units"].get(FIRMWARE_UPDATER_TIMER, {}).get("state") == "enabled"
                                       and before["global_user_units"][FIRMWARE_UPDATER_TIMER] == after["global_user_units"].get(FIRMWARE_UPDATER_TIMER)),
            "tiling_extension_unchanged": _unchanged_file(
                before, after, "/usr/share/gnome-shell/extensions/tiling-assistant@ubuntu.com/extension.js"),
            "unchanged_stock_files": [path for path in (*ARCH_EVIDENCE_PATHS, *FEDORA_EVIDENCE_PATHS, A11Y_REGISTRY_ACTIVATION)
                                      if _unchanged_file(before, after, path)],
            "fedora_stock_units": [name for name, (listing, state, _) in FEDORA_STOCK_UNITS.items()
                                   if before[listing].get(name, {}).get("state") == state
                                   and before[listing].get(name) == after[listing].get(name)],
            "stock_accounts": {name: [before["users"][name].get("uid"), before["users"][name].get("gid")]
                               for name in {*(account for account, _, _ in FEDORA_STOCK_FILES.values()), "unbound"} if name in before["users"]},
            "package_versions": {name: before["packages"].get(name, {}).get("version") for name in FEDORA_PACKAGE_FILES.values()},
            "typing_booster_log": file_state(before["files"].get(TYPING_BOOSTER_LOG, {})),
            "arch_stock_units": [name for name, state in ARCH_STOCK_UNITS.items()
                                 if before["system_units"].get(name, {}).get("state") == state],
            "stock_pickup_unit": before["global_user_units"].get("drkonqi-coredump-pickup.service") == after["global_user_units"].get("drkonqi-coredump-pickup.service")
                                 and "drkonqi-coredump-pickup.service" in before["global_user_units"],
            "device_aliases": {side: data.get("device_aliases", {}) for side, data in sides},
            "disk_units": {side: {section: {name: state for name, state in data[section].items()
                                            if DISK_SEQUENCE_UNIT.fullmatch(name) or DISK_UNIT.fullmatch(name)}
                                  for section in ("runtime_system_units", "runtime_user_units")}
                           for side, data in sides},
            "runtime_units": {side: {section: {name: state for name, state in data[section].items()
                                               if name.startswith("dbus-:") or re.fullmatch(r"dev-zram[0-9]+\.swap", name)}
                                     for section in ("runtime_system_units", "runtime_user_units")}
                              for side, data in sides},
            "qt_cache_files": {side: {path: file_state(record) for path, record in data["files"].items() if ARCH_QT_CACHE.fullmatch(path)}
                               for side, data in sides},
            "plasma_feedback_stock": all(before["packages"].get(name) == after["packages"].get(name)
                                          == {"state": "installed", "version": version}
                                          for name, version in PLASMA_FEEDBACK_PACKAGES.items()),
            "plasma_feedback_files": {path: file_state(record) for path, record in after["files"].items()
                                      if path == PLASMA_FEEDBACK_DIRECTORY or path.startswith(PLASMA_FEEDBACK_DIRECTORY + "/")},
            "fanotify_marks": {side: [data["sysctl"].get(name, {}).get("value") for name in ("fs.fanotify.max_user_marks", "user.max_fanotify_marks")]
                               for side, data in sides},
            "stock_services": sorted(name for name, (listing, state) in STOCK_UNITS.items()
                                     if before[listing].get(name, {}).get("state") == state),
            "stock_templates": sorted(template for template in set(STOCK_TEMPLATE_INSTANCES.values())
                                      if before["system_units"].get(template, {}).get("state") == "static"),
            "ibus_sockets": sorted(path for path, record in before["files"].items()
                                   if IBUS_SOCKET.fullmatch(path) and record.get("type") == "socket"),
            "session_scopes": {action: [name for name, state in data["runtime_system_units"].items() if state == HEALTHY_SCOPE]
                               for action, data in (("added", after), ("removed", before))},
            "baseline_paths": sorted(path for path in before["files"] if path.startswith((
                "/usr/share/applications/", *FWUPD_REMOTE_ROOTS))),
            "remaining_names": sorted(path for path in after["files"].keys() | after["filtered_entries"].keys()
                                      if path.startswith(("/root/.cache/", "/home/seedtest/.local/share/icons/",
                                                          "/home/seedtest/.local/share/themes/",
                                                          "/home/seedtest/.local/share/flatpak/", TOUCHEGG_DIRECTORY + "/",
                                                          "/home/seedtest/.cache/gstreamer-1.0/", "/var/lib/fwupd/metadata/"))),
            "test_user": before["users"].get("seedtest"),
            "stock_group_origins": after.get("stock_group_origins", {}),
            "stock_group_changes": changes["groups"],
            "removed_sysusers_sources": [name for name, rule in STOCK_SYSUSERS_GROUPS.get(profile, {}).items()
                                         if rule["path"] not in before["files"] and rule["path"] not in after["files"]
                                         and rule["package"] not in before["packages"] and rule["package"] not in after["packages"]],
            "stock_sysusers_origins": after.get("stock_sysusers_origins") or {},
            "sysusers_database_hashes": after.get("sysusers_database_hashes") or {},
            "removed_dependency_sysusers_sources": sorted({
                source["path"] for source in _sysusers_sources(after.get("stock_sysusers_origins") or {})
                if isinstance(source.get("path"), str) and isinstance(source.get("package"), str)
                and source["path"] not in before["files"] and source["path"] not in after["files"]
                and source["package"] not in before["packages"] and source["package"] not in after["packages"]
            }),
            "gvfs_removed_dependency": (before["packages"].get("gvfs", {}).get("state") != "installed"
                                        and after["packages"].get("gvfs", {}).get("state") != "installed"),
            "cups_gid": before["groups"].get("lp", {}).get("gid", 0),
            "plocate_gid": before["groups"].get("plocate", {}).get("gid"),
            "after_label": after["label"],
            "coredump_is_purged": not any(name.split(":")[0] == "systemd-coredump" and record.get("state") != "not-installed"
                                         for name, record in after["packages"].items()),
            "coredump_was_installed": any(name.split(":")[0] == "systemd-coredump" and record.get("state") != "not-installed"
                                          for name, record in before["packages"].items()),
            "coredump_before": {section: before[section].get("systemd-coredump") for section in ("users", "groups")},
            "coredump_after": {section: after[section].get("systemd-coredump") for section in ("users", "groups")},
            "x11_guard_before": {section: before[section].get(X11_GUARD_ACCOUNT) for section in ("users", "groups")},
            "x11_guard_after": {section: after[section].get(X11_GUARD_ACCOUNT) for section in ("users", "groups")},
            "account_databases": {path: file_state(before["files"][path]) for path in ACCOUNT_DATABASES
                                  if path in before["files"]},
            "selinux_login_module": SELINUX_LOGIN_MODULE in after["files"],
            "evolution_folders": [path for path in (EVOLUTION_SYSTEM_CALENDAR, EVOLUTION_SYSTEM_TASKS)
                                  if path.rsplit("/", 1)[0] in before["files"]
                                  and _unchanged_file(before, after, EVOLUTION_CALENDAR_FACTORY, owner=(0, 0))],
            "gvfs_daemon_unchanged": _unchanged_file(before, after, GVFS_METADATA_DAEMON, owner=(0, 0)),
            "font_configuration_unchanged": _unchanged_file(before, after, "/etc/fonts/fonts.conf", owner=(0, 0)),
            "firmware_metadata": {side: data["files"].get(LVFS_METADATA, {}).get("sha256") for side, data in sides},
            "passim_user": before["users"].get("passim"),
            "host_claims_before": any(name.split(":")[0] in HOST_CLAIMS and record.get("state") == "installed"
                                      for name, record in before["packages"].items()),
            "host_claims_removed": not any(name.split(":")[0] in HOST_CLAIMS and record.get("state") == "installed"
                                           for name, record in after["packages"].items()),
            "hints_kept": after.get("autoremove_hints_kept") or {"packages": [], "files": []},
            "touchegg_autostart": "/etc/xdg/autostart/touchegg.desktop" in before["files"],
            "fwupd_refresh": before["system_units"].get("fwupd-refresh.timer", {}).get("state") == "enabled",
            "apparmor_disable_baseline_empty": not any(path.startswith(APPARMOR_DISABLE_DIR + "/") for path in before["files"]),
            "info_dir_restored": ("/usr/share/info/dir" in before["files"] and "/usr/share/info/dir" in after["files"]
                                  and file_state(before["files"]["/usr/share/info/dir"]) == file_state(after["files"]["/usr/share/info/dir"])),
            "info_files_added_remaining": sorted(path for path in after["files"].keys() - before["files"].keys()
                                                 if path.startswith("/usr/share/info/") and path not in INFO_INDEX),
            "fprintd_unit_enforces_0700": fprintd_unit_enforces_mode(before, after, "0700"),
            "fprint_children_changed": any(path.startswith(FPRINT_STATE_DIR + "/")
                                           for action_map in changes["files"].values() for path in action_map),
        },
    }


def render(diff: dict) -> str:
    lines = [f"Footprint: {diff['before']} -> {diff['after']}",
             "Capture complete: " + ("yes" if diff["complete"] else "NO; read failures below"), ""]
    for section, changes in diff["changes"].items():
        lines.append(f"{section}: +{len(changes['added'])} -{len(changes['removed'])} ~{len(changes['changed'])}")
        for action, marker in (("added", "+"), ("removed", "-"), ("changed", "~")):
            for key, value in changes[action].items():
                lines.append(f"  {marker} {json.dumps(key, ensure_ascii=True)} {json.dumps(value, sort_keys=True)}")
        lines.append("")
    lines.append("Noise filters (entries hidden in before -> after):")
    for old, new in zip(diff["filters"]["before"], diff["filters"]["after"]):
        lines.append(f"  {old['section']} {old['pattern']}: {old['hidden_entries']} -> {new['hidden_entries']}; {old['reason']}")
    for side, errors in diff["errors"].items():
        if errors:
            lines.append(f"Read failures in {side}:")
            lines.extend("  " + json.dumps(error, sort_keys=True) for error in errors)
    return "\n".join(lines) + "\n"


# drm_atomic_helper_wait_for_vblanks warns "vblank wait timed out" from exactly this place in the kernel.
DISPLAY_WAIT_WARNING = re.compile(
    r"\[ *[0-9]+\.[0-9]+\] \S+ kernel: WARNING: drivers/gpu/drm/drm_atomic_helper\.c:[0-9]+ at "
    r"drm_atomic_helper_wait_for_vblanks(?:\.[a-z]+\.[0-9]+)?\+0x[0-9a-f]+/0x[0-9a-f]+, CPU#[0-9]+: kworker/\S+")


def different_boots(identities: list) -> bool:
    return (len(identities) == 2 and all(isinstance(identity, str) and re.fullmatch(
        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", identity) for identity in identities)
        and identities[0] != identities[1])


# snapd drops a finished change with its tasks after this long: pruneWait in overlord/overlord.go of snapd 2.72.
SNAPD_PRUNE_WAIT = datetime.timedelta(hours=24)


def snapd_pruned_finished_changes(old: dict, new: dict, captured_at: str) -> bool:
    """Drop from `old` exactly the finished changes snapd prunes, with exactly their tasks."""
    now = datetime.datetime.fromisoformat(captured_at)
    for identity in old["changes"].keys() - new["changes"].keys():
        change = old["changes"].pop(identity)
        if now - datetime.datetime.fromisoformat(change["ready-time"]) <= SNAPD_PRUNE_WAIT:
            return False
        for task in change["task-ids"]:
            if old["tasks"].pop(task)["change"] != identity:
                return False
    return True


def snapd_timings_follow(old: list, new: list, baseline: str) -> bool:
    """snapd drops its oldest timings and, at a slow start, appends records of that start alone."""
    added = 0
    while added < len(new) and set(new[-1 - added].get("tags", ())) in ({"startup"}, {"ensure"}) and (
            datetime.datetime.fromisoformat(new[-1 - added]["start-time"]) > datetime.datetime.fromisoformat(baseline)):
        added += 1
    kept = new[:len(new) - added]
    return len(kept) <= len(old) and old[len(old) - len(kept):] == kept


def condition_accepts(rule: ExpectedDifference, section: str, key: str, value: dict, context: dict, action: str) -> bool:
    states = (value["before"], value["after"]) if action == "changed" else (value,)
    if rule.condition == "snapd-boot-state":
        documents = []
        try:
            for record, boot_id in zip(states, context["boot_ids"]):
                text = record["content_evidence"]
                if (record.get("error") or not isinstance(text, str) or len(text.encode()) > 1024 * 1024
                        or hashlib.sha256(text.encode()).hexdigest() != record.get("sha256")):
                    return False
                document = json.loads(text)
                data = document["data"]
                if data.pop("ensure-boot-ok-boot-id") != boot_id or data["fde-repair-state"].pop("boot-id") != boot_id:
                    return False
                # snapd saves its notices from an unordered map.
                document["notices"] = sorted(document.get("notices", []), key=lambda notice: notice["id"])
                documents.append(document)
            old_timings = documents[0]["data"].pop("timings")
            new_timings = documents[1]["data"].pop("timings")
            if not snapd_pruned_finished_changes(*documents, context["captured_at"]):
                return False
            return (isinstance(old_timings, list) and isinstance(new_timings, list)
                    and snapd_timings_follow(old_timings, new_timings, context["baseline_captured_at"])
                    and documents[0] == documents[1])
        except (KeyError, TypeError, ValueError, AttributeError):
            return False
    if rule.condition == "accounts-service-mode":
        old, new = states
        return (_is_entry(old, owner=(0, 0), modes="0644") and old.get("sha256") is not None
                and new == {**old, "mode": "0600"})
    if rule.condition == "stock-apt-hook":
        return (UBUNTU_APT_HOOK_FILES[rule.pattern] in context["apt_hooks"]
                and _is_entry(states[0], owner=(0, 0), modes="0644") and _same_file_meta(*states) and not states[1].get("error"))
    if rule.condition in ("nautilus-side-file", "firmware-updater") and section == "files":
        user = context["test_user"]
        if user is None or any(state.get("error") or (state.get("uid"), state.get("gid")) != (user["uid"], user["gid"]) for state in states):
            return False
        if rule.condition == "nautilus-side-file":
            return context["nautilus_tags"] and all(_is_entry(state, modes="0644") for state in states)
        return context["firmware_updater_timer"]
    if rule.condition == "firmware-updater":
        return context["firmware_updater_timer"] and key == "run-snapd-ns-firmware\\x2dupdater.mnt.mount"
    if rule.condition == "boot-disk-sequence":
        old, new = (context["disk_units"][side][section] for side in ("before", "after"))
        disks = [{name: state for name, state in units.items() if DISK_UNIT.fullmatch(name)} for units in (old, new)]
        return (different_boots(context["boot_ids"]) and DISK_SEQUENCE_UNIT.fullmatch(key) is not None
                and bool(disks[0]) and disks[0] == disks[1] and len(old) == len(new))
    if rule.condition == "boot-network-rounding":
        if not different_boots(context["boot_ids"]):
            return False
        old, new = context["network_limits"].values()
        parsed = []
        for values in (old, new):
            rows = []
            for text in values:
                words = text.split()
                if len(words) != 3 or any(not item.isdecimal() for item in words):
                    return False
                low, middle, high = map(int, words)
                if middle < 128 or low != middle // 4 * 3 or high != low * 2:
                    return False
                rows.append((low, middle, high))
            parsed.append(rows)
        # Both come from the same free-page count: TCP's middle threshold is
        # pages / 16 and UDP's pages / 8, so a few pages can move one alone.
        deltas = [later[1] - earlier[1] for earlier, later in zip(*parsed)]
        return (all(tcp[1] == udp[1] // 2 for tcp, udp in parsed) and all(abs(delta) <= 1 for delta in deltas)
                and all(earlier[0] == later[0] and earlier[2] == later[2] for earlier, later in zip(*parsed)))
    if rule.condition == "boot-thread-rounding":
        limits = list(context["thread_limits"].values())
        return (different_boots(context["boot_ids"])
                and all(all(isinstance(item, str) and item.isdecimal() for item in row)
                        and int(row[0]) >= 20 and all(int(item) == int(row[0]) // 2 for item in row[1:]) for row in limits)
                and abs(int(limits[0][0]) - int(limits[1][0])) <= 1)
    if rule.condition == "gnome-stock-unit":
        return key in context["gnome_stock_units"] and all(state in STOCK_UNIT_STATES["service"] for state in states)
    if rule.condition == "vendor-autostart":
        match = re.fullmatch(r"app-gnome-((?:[A-Za-z0-9_.@:]|\\x2d)+)-[1-9][0-9]*\.scope", key)
        if match is None or "seeddesk" in match[1].lower():
            return False
        name = match[1].replace(r"\x2d", "-") + ".desktop"
        return any(root + name in context["vendor_desktop_files"] for root in ("/etc/xdg/autostart/", "/usr/share/applications/"))
    if rule.condition in ("existing-user-file", "gnome-bus-file", "gnome-colour-file", "gvfs-root-journal", "gvfs-tree-temporary", "empty-tiling-restore"):
        user = context["test_user"]
        if user is None or any(state.get("error") or (state.get("uid"), state.get("gid")) != (user["uid"], user["gid"]) for state in states):
            return False
        if rule.condition == "empty-tiling-restore":
            return (context["tiling_extension_unchanged"] and (
                key == "/home/seedtest/.config/tiling-assistant" and value.get("type") == "directory" and value.get("mode") == "0775"
                or key == "/home/seedtest/.config/tiling-assistant/tiledSessionRestore.json"
                and value.get("type") == "file" and value.get("mode") == "0664" and value.get("size") == 30
                and value.get("sha256") == "2ad0dff6424501e9cb25b4294fbedef4193a25cb461824e268f017df4aca6890"))
        if any(state.get("type") != "file" or state.get("mode") not in ("0600", "0644", "0664") for state in states):
            return False
        if action == "changed" and not _same_file_meta(states[0], states[1]):
            return False
        if rule.condition == "gnome-bus-file":
            return re.fullmatch(r"/home/seedtest/\.config/ibus/bus/[0-9a-f]{32}-unix-wayland-[0-9]+", key) is not None
        if rule.condition == "gnome-colour-file":
            return re.fullmatch(r"/home/seedtest/\.local/share/icc/edid-[0-9a-f]{32}\.icc", key) is not None
        if rule.condition == "gvfs-tree-temporary":
            # GLib's g_mkstemp draws six letters or digits and creates the file private.
            match = re.fullmatch(r"(/home/seedtest/\.local/share/gvfs-metadata/(?:root|home))\.[A-Za-z0-9]{6}", key)
            return (match is not None and value.get("mode") == "0600" and context["gvfs_daemon_unchanged"]
                    and match[1] in context["gvfs_trees"])
        if rule.condition == "gvfs-root-journal":
            # Each distribution's user umask fixes GVfs's journal mode.
            # A metadata file rotates only the journal kind the baseline held.
            match = re.fullmatch(r"/home/seedtest/\.local/share/gvfs-metadata/(root|home)-[0-9a-f]{8}\.log", key)
            if action == "changed":
                journals = [state.get("gvfs_journal") for state in states]
                if not context["gvfs_daemon_unchanged"] or not all(isinstance(journal, list) for journal in journals):
                    return False
                if not len(journals[0]) < len(journals[1]) or journals[1][:len(journals[0])] != journals[0]:
                    return False
            return (match is not None and all(state.get("size") == GVFS_JOURNAL_SIZE
                                              and state.get("mode") == GVFS_JOURNAL_MODES.get(context["guest_profile"]) for state in states)
                    and any(path.rsplit("/", 1)[1].startswith(match[1] + "-") for path in context["gvfs_root_journals"]))
        return True
    if rule.condition in ("stock-sysusers-group", "stock-sysusers-database"):
        name = "seat"
        origin = context["stock_group_origins"].get(name, {})
        group = origin.get("group", {})
        proven = (context["after_label"] in UNINSTALL_LABELS
                  and origin.get("source") == STOCK_SYSUSERS_GROUPS.get(context["guest_profile"], {}).get(name)
                  and name in context["removed_sysusers_sources"]
                  and context["stock_group_changes"] == {"added": {name: group}, "changed": {}, "removed": {}}
                  and group.get("members") == [] and 0 < group.get("gid", -1) < 1000)
        if rule.condition == "stock-sysusers-group":
            return proven and value == group
        old, new = value["before"], value["after"]
        new_content = new.get("stock_group_content", {}).get(name, {})
        row = f"seat:x:{group.get('gid')}:\n" if key.startswith("/etc/group") else "seat:!*::\n"
        # Existing backups can equal the original primary database rather than
        # its stale backup. Require an exact neutral match to one of the two.
        primary = context["account_databases"].get(key.removesuffix("-"), {})
        candidates = (old, primary) if key.endswith("-") else (old,)
        hashes = [new_content.get("sha256")]
        if key in GROUP_BACKUPS:
            # Compose the existing exact gpasswd backup exception: only the
            # test account's audio/render membership can additionally differ.
            hashes.append(new_content.get("without_test_membership_sha256"))
        return (proven and new_content.get("rows") == [row]
                and any(candidate.get("stock_group_content", {}).get(name, {}).get("rows") == []
                        and candidate["stock_group_content"][name].get("sha256") in [hashed for hashed in hashes if hashed is not None]
                        for candidate in candidates)
                and _same_file_meta(old, new) and _is_entry(old) and not new.get("error"))
    if rule.condition in ("dependency-sysusers-user", "dependency-sysusers-group",
                          "dependency-sysusers-membership", "dependency-sysusers-database"):
        if context["after_label"] not in UNINSTALL_LABELS:
            return False
        origins = context.get("stock_sysusers_origins") or {}
        removed_sources = set(context.get("removed_dependency_sysusers_sources") or ())
        def source_removed(source):
            return isinstance(source, dict) and source.get("path") in removed_sources
        if rule.condition == "dependency-sysusers-user":
            record = (origins.get("users") or {}).get(key)
            user = record.get("user") if isinstance(record, dict) else None
            return (record is not None and source_removed(record.get("source")) and value == user
                    and 0 < user.get("uid", -1) < 1000 and 0 < user.get("gid", -1) < 1000
                    and user.get("shell") in SYSUSERS_NOLOGIN_SHELLS)
        if rule.condition == "dependency-sysusers-group":
            record = (origins.get("groups") or {}).get(key)
            group = record.get("group") if isinstance(record, dict) else None
            verified_users = set(origins.get("users") or ())
            return (record is not None and source_removed(record.get("source")) and value == group
                    and 0 < group.get("gid", -1) < 1000
                    and all(member in verified_users for member in group.get("members", [])))
        if rule.condition == "dependency-sysusers-membership":
            if key in PRIVILEGED_ADMIN_GROUPS:
                return False
            members = (origins.get("memberships") or {}).get(key)
            if not isinstance(members, dict) or not members:
                return False
            verified_users = set(origins.get("users") or ())
            if not all(member in verified_users and source_removed(info.get("source"))
                       for member, info in members.items() if isinstance(info, dict)) or any(
                    not isinstance(info, dict) for info in members.values()):
                return False
            old, new = value["before"], value["after"]
            return (old.get("gid") == new.get("gid")
                    and new.get("members") == sorted(set(old.get("members", [])) | set(members)))
        sources = _sysusers_sources(origins)
        if not sources or not all(source_removed(source) for source in sources):
            return False
        new = value["after"] if "after" in value else value
        hashes = (context.get("sysusers_database_hashes") or {}).get(key, {})
        return _sysusers_database_matches(
            key, new, hashes, context["account_databases"], allow_test_membership=key in GROUP_BACKUPS)
    if rule.condition == "live-login-mask":
        return context["after_label"] == "after-uninstall" and context["host_claims_removed"]
    if rule.condition == "live-removed-gvfs":
        user = context["test_user"]
        if (context["after_label"] != "after-uninstall" or not context["host_claims_removed"]
                or not context.get("gvfs_removed_dependency") or user is None):
            return False
        if section == "runtime_user_units" and key == "gvfs-daemon.service":
            return True
        return key == f"run-user-{user['uid']}-gvfs.mount"
    if rule.condition is None:
        return True
    if rule.condition == "nonnegative-counter":
        return all(re.fullmatch(r"[0-9]+", state.get("value", "")) for state in states)
    if rule.condition == "plasma-feedback":
        user = context["test_user"]
        files = context["plasma_feedback_files"]
        if (not user or not context["plasma_feedback_stock"]
                or PLASMA_FEEDBACK_AUTOSTART not in context["unchanged_stock_files"]
                or set(files) != {PLASMA_FEEDBACK_DIRECTORY, PLASMA_FEEDBACK_FILE}):
            return False
        owner = (user["uid"], user["gid"])
        def valid(path, record):
            if path == PLASMA_FEEDBACK_DIRECTORY:
                return _is_entry(record, "directory", owner=owner, modes="0755")
            content = record.get("content_evidence", "")
            return (_is_entry(record, owner=owner, modes="0644")
                    and content.isascii() and len(content) == record.get("size")
                    and (written := PLASMA_FEEDBACK_CONTENT.fullmatch(content)) is not None
                    and bool(written["quote"]) == any(byte in written["value"] for byte in ";,=")
                    and record.get("sha256") == hashlib.sha256(content.encode()).hexdigest())
        return all(valid(path, record) for path, record in files.items()) and all(valid(key, state) for state in states)
    if rule.condition == "arch-fanotify-boot":
        return (different_boots(context["boot_ids"])
                and all(marks[0] == marks[1] and re.fullmatch(r"[0-9]+", marks[0] or "")
                        and 8192 <= int(marks[0]) <= 1048576 for marks in context["fanotify_marks"].values()))
    if rule.condition == "arch-stock-unit":
        healthy = STOCK_UNIT_STATES[key.rsplit(".", 1)[1]]
        if key != "systemd-hostnamed.socket":
            healthy += ({"load": "loaded", "active": "active", "sub": "exited"},)
        return (key in context["arch_stock_units"] and "/usr/lib/systemd/system/" + key in context["unchanged_stock_files"]
                and all(state in healthy for state in states))
    if rule.condition == "fedora-stock-file":
        account, mode, _ = FEDORA_STOCK_FILES[key]
        owner = context["stock_accounts"].get(account)
        old, new = value["before"], value["after"]
        return (owner is not None and all(_is_entry(state, owner=owner, modes=mode) for state in (old, new))
                and (key != "/boot/grub2/grubenv" or old.get("size") == new.get("size") == 1024))
    if rule.condition == "fedora-package-file":
        package = FEDORA_PACKAGE_FILES[key]
        version = context["package_versions"].get(package)
        return version is not None and value == {"package": package, "version": version}
    if rule.condition == "fedora-timer-file":
        timer, mode = FEDORA_TIMER_FILES[key]
        return timer in context["fedora_stock_units"] and all(_is_entry(state, owner=(0, 0), modes=mode) for state in states)
    if rule.condition == "unbound-anchor-key":
        owner = context["stock_accounts"].get("unbound")
        old, new = value["before"], value["after"]
        def anchor(state):
            return owner is not None and _is_entry(state, owner=owner, modes="0644")
        packaged = old.get("type") == "symlink" and old.get("uid") == 0 and old.get("target") == UNBOUND_PACKAGED_TARGET
        return "unbound-anchor.timer" in context["fedora_stock_units"] and (packaged or anchor(old)) and anchor(new)
    if rule.condition == "rotated-user-log":
        log = context["typing_booster_log"]
        user = context["test_user"]
        owner = (user["uid"], user["gid"]) if user is not None else None
        return (re.fullmatch(re.escape(TYPING_BOOSTER_LOG) + r"\.[0-9]{4}-[0-9]{2}-[0-9]{2}", key) is not None
                and owner is not None and _is_entry(log, owner=owner)
                and _is_entry(value, owner=owner, modes=log.get("mode")) and log.get("mode") is not None)
    if rule.condition == "fedora-stock-unit":
        listing, _, healthy = FEDORA_STOCK_UNITS[key]
        return (key in context["fedora_stock_units"]
                and section == ("runtime_user_units" if listing == "global_user_units" else "runtime_system_units")
                and all(state in healthy for state in states))
    if rule.condition == "gnome-dbus-activation":
        match = re.fullmatch(r"dbus-:[0-9]+\.[0-9]+-(.+)@0\.service", key)
        return (match is not None and match[1] in FEDORA_USER_DBUS_SERVICES
                and "/usr/share/dbus-1/services/" + match[1] + ".service" in context["unchanged_stock_files"]
                and value in SERVICE_STATES)
    if rule.condition == "accessibility-registry":
        registries = [[state for name, state in context["runtime_units"][side][section].items() if A11Y_REGISTRY_UNIT.fullmatch(name)]
                      for side in ("before", "after")]
        return (A11Y_REGISTRY_UNIT.fullmatch(key) is not None and A11Y_REGISTRY_ACTIVATION in context["unchanged_stock_files"]
                and registries == [[HEALTHY_SCOPE], [HEALTHY_SCOPE]])
    if rule.condition == "arch-dbus-helper":
        match = re.fullmatch(r"dbus-:[0-9]+\.[0-9]+-(.+)@0\.service", key)
        if match is None or match[1] not in ARCH_DBUS_HELPERS:
            return False
        source = "/usr/share/dbus-1/system-services/" + match[1] + ".service"
        if source not in context["unchanged_stock_files"]:
            return False
        if section == "runtime_system_units":
            return value in STOCK_UNIT_STATES["service"]
        side = "after" if action == "added" else "before"
        runtime = context["runtime_units"][side]["runtime_system_units"].get(key)
        # The capture lists unit files before running units, so a helper that exits between the two has only the first
        # entry, as a stock control without SeedDesk showed for four of them after a reboot. A failed one stays listed.
        exited = runtime is None and action == "added" and different_boots(context["boot_ids"])
        return value == {"state": "transient", "preset": "-"} and (exited or runtime in STOCK_UNIT_STATES["service"])
    if rule.condition == "arch-pickup-timeout":
        return (DRKONQI_UNIT in context["unchanged_stock_files"] and context["stock_pickup_unit"]
                and all(state in (*STOCK_UNIT_STATES["service"],
                                  {"load": "loaded", "active": "failed", "sub": "failed", "result": "timeout"}) for state in states))
    if rule.condition == "arch-zram-alias":
        if not different_boots(context["boot_ids"]) or not any(path in context["unchanged_stock_files"] for path in ZRAM_GENERATOR_CONFIGS):
            return False
        match = re.fullmatch(r"dev-disk-by\\x2d(uuid|label)-(.+)\.(device|swap)", key)
        if match is None:
            return False
        alias = "/dev/disk/by-" + match[1] + "/" + match[2].replace(r"\x2d", "-")
        side = "after" if action == "added" else "before"
        target = context["device_aliases"][side].get(alias, "")
        if re.fullmatch(r"/dev/zram[0-9]+", target) is None:
            return False
        expected = {"load": "loaded", "active": "active", "sub": "plugged" if match[3] == "device" else "active"}
        stable_swap = "dev-" + target.removeprefix("/dev/") + ".swap"
        return (value == expected and context["runtime_units"][side][section].get(stable_swap)
                == {"load": "loaded", "active": "active", "sub": "active"})
    if rule.condition == "arch-qt-cache":
        if ARCH_QT_CACHE.fullmatch(key) is None or context["test_user"] is None:
            return False
        sides = ("before", "after") if action == "changed" else ("after" if action == "added" else "before",)
        records = [context["qt_cache_files"][side].get(key, {}) for side in sides]
        user = context["test_user"]
        leaf = key.endswith((".qsb", "/qqpc_opengl"))
        return (all(_is_entry(record, "file" if leaf else "directory",
                              owner=(user["uid"], user["gid"]), modes="0644" if leaf else "0755")
                    for record in records)
                and (section == "files" or all(state == {"package": None} for state in states)))
    if rule.condition == "arch-bluedevil-config":
        user = context["test_user"]
        if user is None or BLUEDEVIL_KDED_PLUGIN not in context["unchanged_stock_files"]:
            return False
        owner = (user["uid"], user["gid"])
        if action == "changed" and not _same_file_meta(states[0], states[1]):
            return False
        return all(_is_entry(state, owner=owner, modes="0600") and 0 < (state.get("size") or 0) <= 512
                   for state in states)
    if rule.condition == "arch-desktop":
        user = context["test_user"]
        old, new = value["before"], value["after"]
        if key.startswith("/home/seedtest/.cache/ksycoca6_") and re.fullmatch(
                r"/home/seedtest/\.cache/ksycoca6_[A-Za-z0-9_=-]+", key) is None:
            return False
        return (user is not None and _same_file_meta(old, new) and not new.get("error")
                and _is_entry(old, owner=(user["uid"], user["gid"]), modes=("0600", "0644")))
    if rule.condition == "dh-apparmor-disable-rmdir":
        return (context["after_label"] in UNINSTALL_LABELS
                and bool(context.get("apparmor_disable_purgers"))
                and context.get("apparmor_disable_baseline_empty") is True
                and _is_entry(value, "directory", owner=(0, 0), modes="0755"))
    if rule.condition == "restored-info-backup":
        old, new = value["before"], value["after"]
        return (context["after_label"] in UNINSTALL_LABELS
                and context.get("info_dir_restored") is True
                and bool(context.get("removed_installed_info_files"))
                and not context.get("info_files_added_remaining")
                and all(_is_entry(state, owner=(0, 0), modes="0644") for state in (old, new)))
    if rule.condition == "fprintd-state-mode":
        old, new = value["before"], value["after"]
        return (context.get("fprintd_unit_enforces_0700") is True
                and context.get("fprint_children_changed") is False
                and _is_entry(old, "directory", owner=(0, 0), modes="0755")
                and _is_entry(new, "directory", owner=(0, 0), modes="0700"))
    if rule.condition == "stock-timer":
        return key.removeprefix("/var/lib/systemd/timers/stamp-") in context["stock_timers"]
    if rule.condition in ("session-scope", "transient-session"):
        return (re.fullmatch(r"session-[1-9][0-9]*\.scope", key) is not None
                and (rule.condition == "session-scope" or
                     (value.get("preset") in (None, "-") and key in context["session_scopes"][action])))
    if rule.condition == "stock-service":
        healthy = STOCK_UNIT_STATES[key.rsplit(".", 1)[1]]
        if key in STOCK_SLOW_STARTERS:
            healthy += ({"load": "loaded", "active": "activating", "sub": "start"},)
        listing = STOCK_UNITS[key][0]
        return (key in context["stock_services"]
                and section == ("runtime_user_units" if listing == "global_user_units" else "runtime_system_units")
                and all(state in healthy for state in states))
    if rule.condition == "touchegg-lock":
        user = context["test_user"]
        if not context["touchegg_autostart"] or user is None:
            return False
        owner = (user["uid"], user["gid"])
        if key == TOUCHEGG_DIRECTORY:
            children = [name for name in context["remaining_names"] if name.startswith(key + "/")]
            return (_is_entry(value, "directory", owner=owner, modes=("0755", "0775"))
                    and all(TOUCHEGG_LOCK.fullmatch(name) for name in children))
        return TOUCHEGG_LOCK.fullmatch(key) is not None and _is_entry(value, owner=owner) and value.get("size") == 0
    if rule.condition == "hint-kept":
        kept = context["hints_kept"]
        if section == "packages":
            return key in kept["packages"] and value.get("state") == "installed" and "seeddesk" not in key
        if section == "apt_auto":
            return any(name.split(":")[0] == key for name in kept["packages"]) and "seeddesk" not in key
        if key in kept["files"]:
            return True
        # Debian's py3compile writes bytecode for a package's own modules at
        # installation; dpkg does not list it among the package's files.
        compiled = PYTHON_BYTECODE.fullmatch(key)
        return (compiled is not None and compiled[1] in kept["files"]
                and (compiled[2] is None or f"{compiled[1]}/{compiled[2]}.py" in kept["files"]))
    if rule.condition == "hint-kept-info":
        old, new = value["before"], value["after"]
        return (any(path.startswith("/usr/share/info/") and path not in INFO_INDEX for path in context["hints_kept"]["files"])
                and _same_file_meta(old, new))
    if rule.condition == "live-host-kernel":
        return (context["after_label"] == "after-uninstall" and context["host_claims_removed"]
                and value["after"] == {"value": HOST_KERNEL_LIVE[(section, key)]})
    if rule.condition == "empty-evolution-calendar":
        user = context["test_user"]
        mode = EVOLUTION_CALENDAR_MODES.get(context["guest_profile"])
        text = value.get("content_evidence")
        if (user is None or mode is None or key not in context["evolution_folders"]
                or not _is_entry(value, owner=(user["uid"], user["gid"]), modes=mode) or not isinstance(text, str)
                or hashlib.sha256(text.encode()).hexdigest() != value.get("sha256")):
            return False
        match = EVOLUTION_EMPTY_CALENDAR.fullmatch(text)
        captures = (context["baseline_captured_at"], context["captured_at"])
        if match is None or None in captures:
            return False
        start, created, end = map(datetime.datetime.fromisoformat, (captures[0], match["created"], captures[1]))
        return start < created < end
    if rule.condition == "fontconfig-fallback-cache":
        user = context["test_user"]
        return (user is not None and context["font_configuration_unchanged"]
                and (_is_entry(value, "directory", owner=(user["uid"], user["gid"]), modes="0755") if key == FONTCONFIG_FALLBACK
                     else _is_entry(value, owner=(user["uid"], user["gid"]), modes="0644") and re.fullmatch(
                         re.escape(FONTCONFIG_FALLBACK) + r"/(?:CACHEDIR\.TAG|[0-9a-f]{32}-le64\.cache-[0-9]+)", key) is not None))
    if rule.condition == "passim-firmware-metadata":
        user = context["passim_user"]
        match = re.fullmatch(re.escape(PASSIM_DATA) + r"/([0-9a-f]{64})-firmware\.xml\.zst", key)
        return (match is not None and user is not None and _is_entry(value, owner=(user["uid"], user["gid"]), modes="0644")
                and match[1] == value.get("sha256") == context["firmware_metadata"]["after" if action == "added" else "before"])
    if rule.condition == "selinux-login-module":
        return context["selinux_login_module"] and not context["host_claims_removed"]
    if rule.condition == "selinux-policy-rebuild":
        old, new = value["before"], value["after"]
        unchanged = _same_file_meta(old, new) and _is_entry(new) and new.get("uid") == 0
        # Removing the module restores every rebuilt file but the counter.
        return unchanged and (context["selinux_login_module"] and not context["host_claims_removed"]
                              or key == SELINUX_COMMIT_COUNTER and not context["selinux_login_module"])
    if rule.condition == "dconf-stock-keys":
        changes = context.get("dconf_changes")
        return (changes is not None and all(key.startswith("/org/gnome/") for key in changes)
                and "seeddesk" not in (" ".join(changes) + context.get("dconf_values", "")).lower())
    if rule.condition == "dependency-leftover":
        return key in context.get("dependency_leftovers", ())
    if rule.condition == "power-tombstone":
        kind, mode = DDC_TOMBSTONE[key]
        return context["after_label"] == "after-uninstall" and _is_entry(value, kind, owner=(0, 0), modes=mode)
    if rule.condition == "group-backup":
        old, new = value["before"], value["after"]
        primary = context["account_databases"].get(key[:-1], {})
        neutral = new.get("without_test_membership_sha256")
        return (neutral is not None and neutral in (old.get("sha256"), primary.get("sha256"))
                and _same_file_meta(old, new) and _is_entry(new) and not old.get("error"))
    if rule.condition == "fwupd-pending":
        old, new = value["before"], value["after"]
        return (context["fwupd_refresh"] and old.get("fwupd_rows") is not None
                and old.get("fwupd_rows") == new.get("fwupd_rows")
                and _same_file_meta(old, new) and _is_entry(new))
    if rule.condition == "stock-template-instance":
        return STOCK_TEMPLATE_INSTANCES[key] in context["stock_templates"]
    if rule.condition == "ibus-socket":
        user = context["test_user"]
        # Stock ibus leaves one such socket behind per login; the baseline
        # proves this installation already did so before anything was run.
        return (user is not None and bool(context["ibus_sockets"]) and IBUS_SOCKET.fullmatch(key) is not None
                and "seeddesk" not in key.lower()
                and _is_entry(value, "socket", owner=(user["uid"], user["gid"])))
    if rule.condition == "live-coredump":
        if (context["after_label"] != "after-uninstall" or context["coredump_was_installed"]
                or not context["coredump_is_purged"]):
            return False
        if context["restores_crash_provider"] and (section == "runtime_system_units" or key == "kernel.core_pattern"):
            return False
        return section == "runtime_system_units" or value["after"] == {"value": COREDUMP_SYSCTLS[key]}
    if rule.condition == "perf-rate":
        old, new = (value[side].get("value", "") for side in ("before", "after"))
        if not old.isdecimal() or not new.isdecimal() or int(old) <= 0 or int(new) <= 0:
            return False
        rebooted = different_boots(context["boot_ids"])
        return int(new) < int(old) or (int(old) < 100000 and new == "100000" and rebooted)
    if rule.condition == "baseline-kernel-warning":
        # 512 is TAINT_WARN alone. The display driver's "vblank wait timed out" set it on a guest without SeedDesk.
        return (value == {"before": {"value": "512"}, "after": {"value": "0"}} and different_boots(context["boot_ids"])
                and not context["host_claims_before"])
    if rule.condition == "stock-display-warning":
        # A second warning adds a "Tainted" line, so exactly one line means nothing else set or repeated the flag.
        warnings = context["kernel_warnings"]["after"]
        return (value == {"before": {"value": "0"}, "after": {"value": "512"}} and context["seeddesk_ran"] is False
                and len(warnings) == 1 and DISPLAY_WAIT_WARNING.fullmatch(warnings[0]) is not None)
    if rule.condition == "pid-scope":
        if "seeddesk" in key.lower():
            return False
        if re.fullmatch(r"run-[1-9][0-9]*\.scope", key):
            return True
        match = re.fullmatch(r"app-(glib|gnome|cinnamon)-((?:[A-Za-z0-9_.@:-]|\\x2d)+)-[1-9][0-9]*\.scope", key)
        if match is None or ("\\" in match[2] and match[1] != "glib"):
            return False
        desktop_id = match[2].replace(r"\x2d", "-")
        return "seeddesk" not in desktop_id.lower() and "/usr/share/applications/" + desktop_id + ".desktop" in context["baseline_paths"]
    if rule.condition in ("stock-file", "stock-anacron", "fwupd-metadata", "desktop-churn", "stock-plocate"):
        states = (value["before"], value["after"]) if "after" in value else (value,)
        user = context["test_user"]
        owner = (user["uid"], user["gid"]) if rule.condition == "desktop-churn" and user else (0, 0)
        if key.startswith("/etc/cups/"):
            owner = (0, context["cups_gid"])
        if rule.condition == "stock-plocate":
            owner = (0, context["plocate_gid"])
            if context["plocate_gid"] is None or "plocate-updatedb.timer" not in context["stock_timers"]:
                return False
        # Mint's user umask 002 gives the test account's own files 0664.
        modes = ("0600", "0640", "0644", "0664") if rule.condition == "desktop-churn" else ("0600", "0640", "0644")
        if any(not _is_entry(state, owner=owner, modes=modes) for state in states):
            return False
        if len(states) == 2 and not _same_file_meta(states[0], states[1]):
            return False
        if rule.condition == "stock-plocate":
            return all(state.get("mode") == "0640" for state in states)
        if rule.condition == "stock-anacron":
            return key.removeprefix("/var/spool/anacron/") in context["anacron_jobs"]
        if rule.condition == "fwupd-metadata":
            match = re.fullmatch(r"/var/lib/fwupd/metadata/([A-Za-z0-9_-]+)/" + FWUPD_METADATA_LEAF, key)
            return (match is not None and "seeddesk" not in match[1].lower()
                    and any(root + match[1] + ".conf" in context["baseline_paths"]
                            for root in FWUPD_REMOTE_ROOTS))
        if rule.condition == "desktop-churn":
            return user is not None and "seeddesk" not in key.lower() and (key in (
                "/home/seedtest/.config/dconf/user", "/home/seedtest/.linuxmint/mintupdate/updates.json",
                "/home/seedtest/.config/nemo/desktop-metadata",
                "/home/seedtest/.local/share/evolution/addressbook/system/contacts.db") or re.fullmatch(
                r"/home/seedtest/\.cache/(?:gstreamer-1\.0/registry\.[A-Za-z0-9_-]+\.bin|event-sound-cache\.tdb(?:\.[A-Za-z0-9_-]+)?)", key) is not None
                or re.fullmatch(r"/home/seedtest/\.config/ibus/bus/[0-9a-f]{32}-unix-[0-9]+", key) is not None)
        return True
    if rule.condition == "fwupd-parent":
        match = re.fullmatch(r"/var/lib/fwupd/metadata(?:/([A-Za-z0-9_-]+))?", key)
        if match is None or not _is_entry(value, "directory", owner=(0, 0), modes="0755"):
            return False
        def known_remote(name):
            return "seeddesk" not in name.lower() and any(root + name + ".conf" in context["baseline_paths"]
                for root in FWUPD_REMOTE_ROOTS)
        if match[1] is not None and not known_remote(match[1]):
            return False
        children = [name for name in context["remaining_names"] if name.startswith(key + "/")]
        for name in children:
            child = re.fullmatch(r"/var/lib/fwupd/metadata/([A-Za-z0-9_-]+)(?:/" + FWUPD_METADATA_LEAF + r")?", name)
            if child is None or not known_remote(child[1]):
                return False
        return True
    if rule.condition in ("cache-parent", "empty-icons"):
        user = context["test_user"]
        owner = (0, 0) if key == "/root/.cache" else ((user["uid"], user["gid"]) if user else None)
        modes = ("0700", "0755")
        if (key == "/home/seedtest/.cache/gstreamer-1.0"
                and context.get("guest_profile") in ("mint", "ubuntu")
                and user is not None and user["uid"] == user["gid"]):
            # Mint and Ubuntu assign a user-private group with umask 0002.
            modes = ("0700", "0755", "0775")
        if owner is None or not _is_entry(value, "directory", owner=owner, modes=modes):
            return False
        children = [name for name in context["remaining_names"] if name.startswith(key + "/")]
        if rule.condition == "empty-icons":
            return not children
        if key == "/root/.cache":
            return all(any(rule.pattern.startswith(key + "/") and rule.matches(name) for rule in NOISE_FILTERS) for name in children)
        if key == "/home/seedtest/.local/share/flatpak":
            return children == ["/home/seedtest/.local/share/flatpak/db"]
        return all("seeddesk" not in name.lower() and re.fullmatch(re.escape(key) + r"/registry\.[A-Za-z0-9_-]+\.bin", name) for name in children)
    if rule.condition in ("x11-guard-account", "x11-guard-database"):
        user, group = (context["x11_guard_after"][name] for name in ("users", "groups"))
        new_identity = (not any(context["x11_guard_before"].values()) and user is not None and group is not None
                        and 0 < user.get("uid", -1) < 1000 and user.get("uid") == user.get("gid") == group.get("gid")
                        and group.get("members") == []
                        and all(user.get(field) == expected for field, expected in X11_GUARD_IDENTITY.items()))
        if rule.condition == "x11-guard-account":
            return new_identity
        return new_identity and _account_database_matches(key, value, context)
    if rule.condition in ("coredump-account", "coredump-database"):
        user, group = (context["coredump_after"][name] for name in ("users", "groups"))
        new_identity = (not context["coredump_was_installed"] and not any(context["coredump_before"].values())
                        and user is not None and group is not None
                        and 0 < user.get("uid", -1) < 1000 and user.get("gid") == group.get("gid")
                        and 0 < group.get("gid", -1) < 1000 and group.get("members") == []
                        and user.get("description") == "systemd Core Dumper" and user.get("home") == "/"
                        and user.get("shell") == "/usr/sbin/nologin")
        if rule.condition == "coredump-account":
            return new_identity
        return new_identity and _account_database_matches(key, value, context)
    if rule.condition in ("baseline-autoremove", "baseline-orphans"):
        if rule.condition == "baseline-orphans" and context["after_label"] not in UNINSTALL_LABELS:
            return False
        candidates = context["autoremove_candidates"]
        if section == "packages":
            return key in candidates.get("packages", {}) and value == candidates["packages"][key]
        if section in ("apt_auto", "pacman_dependencies", "dnf_reasons"):
            return key in candidates.get(section, [])
        if section == "package_owners":
            return key in candidates.get("files", []) and value.get("package") in candidates.get("packages", {})
        return key in candidates.get("files", [])
    raise ValueError(f"unknown expectation condition: {rule.condition}")


def installed_package(snapshot: dict, name: str) -> dict | None:
    return next((record for key, record in snapshot["packages"].items()
                 if key.split(":")[0] == name and record.get("state") == "installed"), None)


def crash_provider_errors(before: dict, after: dict) -> list[str]:
    original = installed_package(before, OLD_CRASH_PROVIDER)
    if original is None:
        return []  # Hosts with no conflicting provider follow the ordinary path.
    label = after["label"]
    if label in UNINSTALL_LABELS:
        errors = []
        if installed_package(after, OLD_CRASH_PROVIDER) != original:
            errors.append("The original crash-handler package was not restored unchanged")
        if any(key.split(":")[0] == CRASH_PROVIDER and record.get("state") != "not-installed"
               for key, record in after["packages"].items()):
            errors.append("The replacement crash-handler package was not fully purged")
        if PROVIDER_RECORD in after["files"]:
            errors.append("The completed crash-handler replacement record remains after uninstall")
        if after["sysctl"].get("kernel.core_pattern") != before["sysctl"].get("kernel.core_pattern"):
            errors.append("The original crash handler is not active after uninstall")
        return errors
    if label not in INSTALL_LABELS:
        return []
    errors = []
    if installed_package(after, OLD_CRASH_PROVIDER) is not None or installed_package(after, CRASH_PROVIDER) is None:
        errors.append("The agreed crash-handler replacement is not installed")
    for key, record in before["packages"].items():
        if record.get("state") == "installed" and key.split(":")[0] != OLD_CRASH_PROVIDER and installed_package(after, key.split(":")[0]) is None:
            errors.append(f"The crash-handler install also removed {key}")
    evidence = after["files"].get(PROVIDER_RECORD, {})
    try:
        def unique_object(pairs):
            result = {}
            for key, value in pairs:
                if key in result:
                    raise ValueError("duplicate replacement record field")
                result[key] = value
            return result

        content = evidence["content_evidence"]
        valid = (evidence.get("type") == "file" and evidence.get("mode") == "0600"
                 and evidence.get("uid") == 0 and evidence.get("gid") == 0
                 and hashlib.sha256(content.encode()).hexdigest() == evidence.get("sha256")
                 and len(content.encode()) == evidence.get("size"))
        record = json.loads(content, object_pairs_hook=unique_object)
        expected = {"version": 1, "entries": [{"provider": CRASH_PROVIDER, "replaced": OLD_CRASH_PROVIDER,
                    "automatic": OLD_CRASH_PROVIDER in before["apt_auto"], "state": "complete"}]}
        valid = (valid and record == expected and type(record["version"]) is int
                 and type(record["entries"][0]["automatic"]) is bool)
    except (KeyError, TypeError, ValueError):
        valid = False
    if not valid:
        errors.append("The crash-handler replacement has no complete, protected restoration record")
    return errors


def crash_provider_replacement(before: dict, entry: dict) -> str | None:
    """Explain what the agreed crash-handler replacement takes away; the caller has proven the replacement."""
    section, action, key, value = (entry[name] for name in ("section", "action", "key", "value"))
    paths = set(before.get("crash_provider_paths") or ())
    old, new = (value["before"], value["after"]) if action == "changed" else (value, value)
    replaced = False
    if section == "packages" and action == "changed" and key.split(":")[0] == OLD_CRASH_PROVIDER:
        replaced = new == {**old, "state": "config-files", "wanted": "deinstall"}
    elif section == "apt_auto" and action == "removed":
        replaced = key == OLD_CRASH_PROVIDER
    elif section == "system_units" and action == "removed":
        replaced = "/usr/lib/systemd/system/" + key in paths
    elif section == "runtime_system_units" and action == "changed":
        # Other units still name the removed one, so systemd keeps listing it.
        replaced = ("/usr/lib/systemd/system/" + key in paths
                    and new == {"load": "not-found", "active": "inactive", "sub": "dead"})
    elif section == "files" and key in paths:
        if action == "removed":
            replaced = True
        elif action == "changed" and key.startswith("/etc/init.d/"):
            # dpkg keeps the configuration file; debhelper only clears its executable bits.
            replaced = (_is_entry(old, owner=(0, 0), modes="0755")
                        and file_state(new) == {**file_state(old), "mode": "0644"})
        elif action == "changed":
            replaced = (key == "/var/lib/dpkg/info/" + OLD_CRASH_PROVIDER + ".list"
                        and _is_entry(old, owner=(0, 0)) and _same_file_meta(old, new))
    return ("The agreed systemd-coredump installation replaces the stock crash handler; uninstalling restores it."
            if replaced else None)


# What a stock snapshot may speak for. Packages and their marks, unit files, accounts, groups and ownership stay
# with the rules above, as do the trees that installations write.
MEASURED_SECTIONS = ("files", "filtered_entries", "runtime_system_units", "runtime_user_units", "sysctl", "kernel_files")
UNMEASURED_TREES = ("/etc", "/usr", "/opt", "/boot", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/run",
                    "/var/lib/dpkg", "/var/lib/apt", "/var/lib/rpm", "/var/lib/pacman", "/var/lib/systemd")
SEEDDESK_NAME = re.compile(r"seeddesk|sdscheduler|sdsjobs", re.IGNORECASE)
# The fresh-install tool names its own guest setup, the guest's host name and its disk after itself.
HARNESS_NAME = re.compile(r"seeddesk(?:-|\\x2d)(?:fresh|harness)", re.IGNORECASE)


def names_seeddesk(text: str) -> bool:
    return SEEDDESK_NAME.search(HARNESS_NAME.sub("", text)) is not None


def seeddesk_traces(snapshot: dict) -> list[str]:
    """What names SeedDesk in a snapshot that must be stock; the checkout is copied in before the baseline on purpose."""
    return sorted(f"{section} {key}" for section in sections(snapshot["coverage"].get("package_backend", "dpkg"))
                  for key in snapshot[section]
                  if names_seeddesk(key) and key != GUEST_CHECKOUT and not key.startswith(GUEST_CHECKOUT + "/"))


def stock_variation(baseline: dict, stock: list[dict]) -> list[dict]:
    """Each stock snapshot's states that differ from the baseline; None marks an item it does not hold."""
    result = []
    for snapshot in stock:
        changes = compare(baseline, snapshot)["changes"]
        result.append({"label": snapshot["label"], "boot_id": snapshot["boot_id"], "states": {
            section: {**changes[section]["added"], **dict.fromkeys(changes[section]["removed"]),
                      **{key: value["after"] for key, value in changes[section]["changed"].items()}}
            for section in MEASURED_SECTIONS}})
    return result


def measurable(section: str, key: str, state: dict | None, seeddesk_owners: set) -> bool:
    if section not in MEASURED_SECTIONS or names_seeddesk(key):
        return False
    if state is not None and (names_seeddesk(str(state.get("target") or "")) or state.get("uid") in seeddesk_owners):
        return False
    if section not in ("files", "filtered_entries"):
        return True
    # An account's unit files and autostart entries are installations too.
    return not (any(key == tree or key.startswith(tree + "/") for tree in UNMEASURED_TREES)
                or "/systemd/" in key or "/autostart/" in key)


def explain_by_measurement(entries: list[dict], variation: list[dict], after: dict) -> tuple[list[dict], list[dict]]:
    """
    Split unexplained entries into those whose state equals the one a stock snapshot of this guest showed, and the
    rest. The rest keep what the stock snapshots held instead, so a reader sees at once whether stock varies there.
    """
    owners = {account.get("uid") for name, account in after["users"].items() if names_seeddesk(name)}
    measured, remaining = [], []
    for entry in entries:
        section, key = entry["section"], entry["key"]
        state = {"added": entry["value"], "removed": None}.get(entry["action"])
        if entry["action"] == "changed":
            state = entry["value"]["after"]
        held = {row["label"]: row["states"][section][key] for row in variation if key in row["states"].get(section, {})}
        equal = next((label for label, stock_state in held.items() if stock_state == state), None)
        if equal is not None and measurable(section, key, state, owners):
            measured.append({**entry, "stock_snapshot": equal, "reason": "Measured stock variation: before SeedDesk "
                             f"touched this guest, its snapshot {equal} showed exactly this state."})
        elif held:
            remaining.append({**entry, "stock_states": {label: "absent" if stock_state is None else stock_state
                                                        for label, stock_state in held.items()}})
        else:
            remaining.append(entry)
    return measured, remaining


def apply_measurement(result: dict, variation: list[dict], after: dict) -> dict:
    measured, result["unexpected"] = explain_by_measurement(result["unexpected"], variation, after)
    result["expected"].extend(measured)
    result["measured"] = {"snapshots": [row["label"] for row in variation], "count": len(measured), "items": [
        {key: entry[key] for key in ("section", "action", "key", "value", "stock_snapshot")} for entry in measured]}
    result["verdict"] = "passed" if result["complete"] and not result["unexpected"] else "failed"
    return result


def classify_uninstall(diff: dict) -> dict:
    expected, unexpected = [], []
    rules = EXPECTED_BY_PROFILE[diff["expectation_context"].get("guest_profile", "mint")]
    for section, changes in diff["changes"].items():
        for action, entries in changes.items():
            for key, value in entries.items():
                rule = next((rule for rule in rules
                             if rule.section == section and rule.matches(key) and rule.accepts(action, value)
                             and condition_accepts(rule, section, key, value, diff["expectation_context"], action)), None)
                entry = {"section": section, "action": action, "key": key, "value": value}
                if rule is not None:
                    expected.append({**entry, "reason": rule.reason})
                    continue
                if section == "sysctl" and key == "kernel.tainted":
                    entry["kernel_warnings"] = diff["expectation_context"]["kernel_warnings"]
                unexpected.append(entry)
    return {"before": diff["before"], "after": diff["after"], "complete": diff["complete"],
            "boot_ids": diff["expectation_context"]["boot_ids"],
            "verdict": "passed" if diff["complete"] and not unexpected else "failed",
            "expected": expected, "unexpected": unexpected,
            "declarations": [asdict(rule) for rule in rules]}


def uninstall_residue_causes(before: dict, transaction: dict | None, group_records: list, after: dict, unexpected: list) -> dict:
    """Group measured residue for repair; grant no uninstall expectation."""
    if transaction is None:
        return {}
    retained = {name: record for name, record in transaction["packages"].items()
                if name in transaction["claimed_packages"] and record.get("state") == "installed"
                and before["packages"].get(name, {}).get("state") != "installed"
                and (name in transaction["apt_auto"] or name.split(":")[0] in transaction["apt_auto"])
                and after["packages"].get(name) == record}
    proof = after.get("uninstall_provenance") or {}
    owners = proof.get("owners", {})
    def retained_source(fact):
        return (isinstance(fact, dict) and fact.get("package") in retained
                and fact.get("version") == retained[fact["package"]]["version"])
    dependencies, backups = [], []
    old_cache, new_cache = before.get("linker_cache", {}), after.get("linker_cache", {})
    new_libraries = {key: path for key, path in new_cache.items() if key not in old_cache}
    for entry in unexpected:
        if entry["section"] != "files":
            continue
        key = entry["key"]
        fact = proof.get("derived_files", {}).get(key)
        if (retained_source(fact) and fact.get("kind") in (
                "alternative-link", "alternative-database",
                "apparmor-local-include", "systemd-enable-link", "deb-systemd-helper-state")
                and owners.get(fact.get("source")) == {"package": fact["package"], "version": fact["version"]}):
            dependencies.append(key)
        if (key == "/etc/ld.so.cache" and entry["action"] == "changed" and old_cache and new_libraries
                and not (old_cache.keys() - new_cache.keys())
                and all(retained_source(owners.get(path)) for path in new_libraries.values())):
            dependencies.append(key)
        if key in GROUP_BACKUPS and entry["action"] == "changed":
            old, new = entry["value"]["before"], entry["value"]["after"]
            additions = [row for row in group_records if row.get("user") == "seedtest"
                         and row.get("uid") == before["users"].get("seedtest", {}).get("uid")
                         and row.get("group") in DEVICE_GROUPS
                         and row.get("gid") == before["groups"].get(row["group"], {}).get("gid")]
            neutral = proof.get("group_database_hashes", {}).get(key)
            candidates = (old, before["files"].get(key.removesuffix("-"), {}))
            content_matches = neutral is not None and any(
                neutral == record.get("without_coredump_sha256", record.get("sha256")) for record in candidates)
            if (additions and content_matches and all(row.get("state") == "complete" for row in additions)
                    and all(before["groups"].get(row["group"]) == after["groups"].get(row["group"]) for row in additions)
                    and _same_file_meta(old, new)):
                backups.append(key)
    result = {}
    if dependencies:
        result["retained-dependency-effects"] = {"paths": sorted(dependencies), "packages": retained,
            "new_linker_entries": new_libraries,
            "reason": "The claim transaction newly installed these automatic dependencies. APT kept them after uninstall; their native alternatives and linker-cache entries remain strict findings."}
    if backups:
        result["shadow-utils-backups"] = {"paths": sorted(backups),
            "live_files_restored": {path: before["files"].get(path, {}).get("sha256") is not None
                                    and before["files"][path]["sha256"] == after["files"].get(path, {}).get("sha256")
                                    for path in ("/etc/group", "/etc/gshadow")},
            "memberships_restored": True,
            "reason": "Shadow-utils rewrote these backups while adding and reversing recorded memberships. Restored live memberships do not prove that the backup files were restored."}
    return result


def render_uninstall(result: dict) -> str:
    lines = [f"Footprint comparison: {result['before']} -> {result['after']}: {result['verdict']}",
             f"Capture complete: {result['complete']}"]
    if "measured" in result:
        lines.append(f"measured stock variation: {result['measured']['count']}, against {', '.join(result['measured']['snapshots']) or 'no stock snapshot'}")
        lines.extend("  " + json.dumps(entry, sort_keys=True) for entry in result["measured"]["items"])
    for kind in ("expected", "unexpected"):
        lines.append(f"{kind}: {len(result[kind])}")
        lines.extend("  " + json.dumps(entry, sort_keys=True) for entry in result[kind])
    return "\n".join(lines) + "\n"


# scripts/sdscheduler-ensure.sh names the test scheduler's user service after the
# checkout it serves, and the scheduler names its job slice after its socket and PID.
GUEST_CHECKOUT = "/home/seedtest/SeedDesk"
SDSCHEDULER_SERVICE = "sdscheduler-" + hashlib.sha256(GUEST_CHECKOUT.encode()).hexdigest()[:12] + ".service"
SDSCHEDULER_SLICE = re.compile(
    "sdsjobsi" + hashlib.sha256((GUEST_CHECKOUT + "/.git/seeddesk/sdscheduler/socket").encode()).hexdigest()[:8] + r"p[1-9][0-9]*\.slice")
CONSOLE_LOGIN_UNIT = "seeddesk-login@seedtest.service"
# systemd puts every instance of a template into this slice, which it makes itself.
CONSOLE_LOGIN_SLICE = r"system-seeddesk\x2dlogin.slice"
UNIT_SUFFIXES = (".service", ".socket", ".scope", ".slice", ".mount", ".timer", ".target", ".path", ".swap", ".device", ".automount")


def declared_name_matches(pattern: str, key: str) -> bool:
    parts = re.sub(r"<[^>]+>", "*", pattern).split("/")
    names = key.split("/")
    return len(parts) == len(names) and all(fnmatchcase(name, part) for name, part in zip(names, parts))


def installed_unit_reason(section: str, key: str, state: dict, before: dict, after: dict, shipped) -> str | None:
    """
    Explain a unit an installation added beyond the ones the controller's table names;
    `shipped` returns the installed package owning a unit file.
    """
    healthy = state == HEALTHY_SCOPE
    # Stopping the desktop leaves the build's scheduler running; a reboot ends both.
    before_reboot = after["label"] in ("running", "after-stop")
    active_slice = {"load": "loaded", "active": "active", "sub": "active"}
    if section == "system_units":
        # The unit-file listing repeats a running transient scope.
        scope = after["runtime_system_units"].get(key)
        healthy = state.get("state") == "transient" and scope == HEALTHY_SCOPE
    if section in ("system_units", "runtime_system_units"):
        if (re.fullmatch(r"session-c[1-9][0-9]*\.scope", key) and healthy and after["label"] == "running"
                and after["runtime_system_units"].get(CONSOLE_LOGIN_UNIT) == HEALTHY_SCOPE):
            return "logind's scope of the desktop login that SeedDesk's running " + CONSOLE_LOGIN_UNIT + " opened."
    if section == "runtime_system_units":
        if (key == CONSOLE_LOGIN_SLICE
                and state == (active_slice if before_reboot else {"load": "loaded", "active": "inactive", "sub": "dead"})
                and shipped("/usr/lib/systemd/system/seeddesk-login@.service")):
            return "systemd makes this slice for instances of SeedDesk's installed console login template."
        if (key == "accounts-daemon.service" and healthy and before_reboot
                and _unchanged_file(before, after, "/usr/lib/systemd/system/" + key)):
            return "SeedDesk's desktop reads the account's name and picture from the unchanged stock AccountsService, which D-Bus starts on demand."
        if state == {"load": "not-found", "active": "inactive", "sub": "dead"}:
            return "No such unit exists; systemd only lists a name that another unit refers to."
    if section == "runtime_user_units" and before_reboot:
        if key == SDSCHEDULER_SERVICE and healthy:
            return "The checkout's build started its test scheduler as this transient user service."
        if SDSCHEDULER_SLICE.fullmatch(key) and state == active_slice:
            return "The checkout's running test scheduler keeps its jobs in this slice."
    if section in ("runtime_system_units", "runtime_user_units"):
        directory = "/usr/lib/systemd/" + ("user/" if section == "runtime_user_units" else "system/")
        owner = shipped(directory + key)
        if owner is not None and state.get("active") != "failed":
            return "The installed dependency " + owner + " ships this unit."
        uid = after["users"].get("seedtest", {}).get("uid")
        owner = shipped("/usr/lib/systemd/user/gvfs-daemon.service")
        if (key == f"run-user-{uid}-gvfs.mount" and owner is not None
                and state == {"load": "loaded", "active": "active", "sub": "mounted"}
                and after["runtime_user_units"].get("gvfs-daemon.service") == HEALTHY_SCOPE):
            return "The running GVfs daemon of the installed dependency " + owner + " mounts this file system."
    return None


def declaration_matches(row: dict, key: str, files: dict) -> bool:
    """Match table patterns, without making an arbitrary prefix a subtree."""
    pattern = row["path"]
    if declared_name_matches(pattern, key):
        return True
    if row.get("directory_descendants"):
        # Only a measured ancestor can own this descendant. Looking up those
        # few ancestors avoids a full inventory scan for every table row.
        parent = key
        while "/" in parent and parent != "/":
            parent = parent.rsplit("/", 1)[0] or "/"
            if files.get(parent, {}).get("type") == "directory" and declared_name_matches(pattern, parent):
                return True
    return False


def classify_install(before: dict, after: dict, harness_packages: frozenset[str] = frozenset(),
                     variation: list[dict] | None = None) -> dict:
    """
    Require declarations or measured provenance for installed objects while keeping stock-churn
    rules and adding no uninstall allowance (missing controller declarations stay unavailable);
    `harness_packages` are packages installed by this tool's probe step and belong to the harness,
    not SeedDesk; `variation` is the guest's measured `stock_variation`.
    """
    result = classify_uninstall(compare(before, after))
    provenance = after.get("installation_provenance")
    if not isinstance(provenance, dict):
        result.update(available=False, unavailable="Installation provenance was not captured.")
        return apply_measurement(result, variation or [], after)
    table = provenance.get("controller")
    result.update(available=table is not None, unavailable=provenance.get("unavailable"))
    added_packages = {name for name in provenance["packages"]
                      if before["packages"].get(name) != after["packages"].get(name)
                      and after["packages"].get(name, {}).get("state") == "installed"}
    owners = provenance["owners"]
    user_uid = before["users"].get("seedtest", {}).get("uid")
    def installed_owner(fact):
        if isinstance(fact, dict) and isinstance(fact.get("packages"), list):
            # A leaf rpm lets several packages share is theirs only together.
            return bool(fact["packages"]) and set(fact["packages"]) <= added_packages
        return (isinstance(fact, dict) and fact.get("package") in added_packages
                and fact.get("version") == after["packages"][fact["package"]]["version"])
    def installed_derivation(path):
        derived = provenance.get("derived_files", {}).get(path)
        proven = installed_owner(derived) and owners.get(derived.get("source")) == owner_record(derived)
        return derived if proven else None
    def owner_names(fact):
        return ", ".join(fact["packages"]) if isinstance(fact.get("packages"), list) else fact["package"]
    def shipped_unit(path):
        return owner_names(owners[path]) if installed_owner(owners.get(path)) else None
    def owner_record(fact):
        return {"packages": fact["packages"]} if isinstance(fact.get("packages"), list) else {
            "package": fact["package"], "version": fact["version"]}
    harness_requested = set(harness_packages)
    harness = {name for name, record in after["packages"].items()
               if (name in harness_requested or name.split(":")[0] in harness_requested)
               and before["packages"].get(name, {}).get("state") != "installed"
               and record.get("state") == "installed"}
    harness_owners = provenance.get("harness_owners") or {}
    harness_derived = provenance.get("harness_derived_files") or {}
    def harness_owner(fact):
        if not isinstance(fact, dict):
            return False
        names = fact["packages"] if isinstance(fact.get("packages"), list) else [fact.get("package")]
        return (bool(names) and set(names) <= harness | added_packages and bool(set(names) & harness)
                and (isinstance(fact.get("packages"), list)
                     or fact.get("version") == after["packages"][fact["package"]]["version"]))
    added_owned_paths = {path for path, fact in owners.items() if installed_owner(fact) and path not in before["files"]}
    added_owned_paths.update(path for path, fact in harness_owners.items() if harness_owner(fact) and path not in before["files"])
    added_owned_paths.update(path for path, fact in (after.get("package_owners") or {}).items()
                             if harness_owner(fact) and path not in before["files"])
    added_info_docs = any(path.startswith("/usr/share/info/") and path not in INFO_INDEX for path in added_owned_paths)
    added_hicolor_icons = any(path.startswith("/usr/share/icons/hicolor/") and path != HICOLOR_ICON_CACHE
                              for path in added_owned_paths)
    added_gio_modules = any(path.startswith("/usr/lib/gio/modules/") and path.endswith(".so")
                            for path in added_owned_paths)
    added_glib_schemas = any(path.startswith("/usr/share/glib-2.0/schemas/") and path.endswith((".gschema.xml", ".enums.xml"))
                             for path in added_owned_paths)
    added_udev_hwdb = any(path.startswith("/usr/lib/udev/hwdb.d/") and path.endswith(".hwdb")
                          for path in added_owned_paths)
    added_initramfs_inputs = any(path.startswith(("/usr/lib/modprobe.d/", "/usr/lib/initcpio/", "/usr/lib/modules/"))
                                 for path in added_owned_paths)
    sysusers_origins = after.get("stock_sysusers_origins") or {}
    sysusers_hashes = after.get("sysusers_database_hashes") or {}
    def sysusers_source_installed(source):
        if not isinstance(source, dict):
            return False
        pkg, version, path, sha = (source.get(field) for field in ("package", "version", "path", "sha256"))
        return (isinstance(pkg, str) and isinstance(version, str) and isinstance(path, str) and isinstance(sha, str)
                and pkg in added_packages
                and owners.get(path) == {"package": pkg, "version": version}
                and after["files"].get(path, {}).get("sha256") == sha)
    sysusers_sources = _sysusers_sources(sysusers_origins)
    sysusers_all_installed = bool(sysusers_sources) and all(sysusers_source_installed(src) for src in sysusers_sources)
    before_account_databases = {path: file_state(before["files"][path]) for path in ACCOUNT_DATABASES
                                if path in before["files"]}
    owned_added = set()
    group_declaration = provenance.get("group_declaration", {})
    added_groups = {row["group"] for row in provenance.get("group_records", [])
                    if row.get("state") == "complete" and row.get("user") == "seedtest"
                    and row.get("uid") == user_uid and type(user_uid) is int
                    and row.get("group") in group_declaration.get("groups", [])
                    and row.get("gid") == before["groups"].get(row["group"], {}).get("gid")}
    def declared_group_change(name):
        old, new = before["groups"].get(name, {}), after["groups"].get(name, {})
        return (name in added_groups and old.get("gid") == new.get("gid")
                and new.get("members") == sorted(set(old.get("members", [])) | {"seedtest"}))
    crash_provider_replaced = (installed_package(before, OLD_CRASH_PROVIDER) is not None
                               and not crash_provider_errors(before, after))
    pending = []
    for entry in result["unexpected"]:
        section, action, key, value = (entry[name] for name in ("section", "action", "key", "value"))
        state = value["after"] if action == "changed" else value
        reason = crash_provider_replacement(before, entry) if crash_provider_replaced else None
        if action != "removed" and (
                (section in ("packages", "apt_auto", "apt_manual", "pacman_explicit", "pacman_dependencies", "dnf_reasons")
                 and any(name == key or name.split(":")[0] == key for name in harness))
                or (section in ("files", "package_owners")
                    and (harness_owner(after.get("package_owners", {}).get(key))
                         or harness_owner(harness_owners.get(key))))):
            reason = "The fresh-install tool's probe step installed this package or path for its own checks; its cleanup removes it."
            if section == "files":
                owned_added.add(key)
        elif action != "removed" and section == "files":
            probe_derived = harness_derived.get(key)
            if (harness_owner(probe_derived)
                    and harness_owners.get(probe_derived.get("source")) == owner_record(probe_derived)):
                reason = "This " + probe_derived["kind"] + " is derived from the probe-installed source " + probe_derived["source"] + "."
                owned_added.add(key)
        if reason is None and action != "removed":
            if section == "packages" and key in added_packages:
                reason = "The guest package database identifies a package installed through SeedDesk's claims."
            elif section in ("apt_auto", "apt_manual", "apt_holds", "pacman_explicit", "pacman_dependencies", "dnf_reasons") and any(
                    name == key or name.split(":")[0] == key for name in added_packages):
                reason = "The guest package database records the installed claim or dependency's package mark."
            elif section == "package_owners" and after["label"] in RUNTIME_INSTALL_LABELS:
                if installed_owner(state) and owners.get(key) == state:
                    noun = "packages " if isinstance(state.get("packages"), list) else "package "
                    reason = "The native ownership inventory exactly matches the installed claim " + noun + owner_names(state) + "."
            elif section == "files":
                owner = owners.get(key)
                if installed_owner(owner):
                    reason = "The guest package database owns this path through " + owner_names(owner) + "."
                    owned_added.add(key)
                derived = installed_derivation(key)
                if reason is None and derived is not None:
                    reason = "This " + derived["kind"] + " is derived from the package-owned source " + derived["source"] + "."
                    owned_added.add(key)
                if reason is None and action == "added" and key.startswith("/etc/fonts/conf.d/"):
                    if (re.fullmatch(r"/etc/fonts/conf\.d/[A-Za-z0-9._-]+\.conf", key)
                            and _is_entry(state, "symlink", owner=(0, 0))
                            and state.get("target") == "/usr/share/fontconfig/conf.default/" + key.rsplit("/", 1)[1]
                            and state["target"] in added_owned_paths):
                        reason = "Fontconfig links this newly installed default font configuration into /etc/fonts/conf.d/."
                if reason is None and action == "changed" and all(_is_entry(record, owner=(0, 0), modes="0644")
                                                                  for record in (value["before"], state)):
                    if key in INFO_INDEX and added_info_docs:
                        reason = "The install-info trigger updated this info index for newly installed package documentation."
                    elif key == HICOLOR_ICON_CACHE and added_hicolor_icons:
                        reason = "The hicolor-icon-theme trigger updated this icon cache for newly installed package icons."
                    elif key == "/usr/lib/gio/modules/giomodule.cache" and added_gio_modules:
                        reason = "The GIO module hook updated this cache for newly installed GIO modules."
                    elif key == "/usr/share/glib-2.0/schemas/gschemas.compiled" and added_glib_schemas:
                        reason = "The GLib schema hook compiled newly installed package schemas."
                if reason is None and action == "changed" and key == "/usr/lib/udev/hwdb.bin" and added_udev_hwdb:
                    if all(_is_entry(record, owner=(0, 0), modes="0444") for record in (value["before"], state)):
                        reason = "The systemd udev hwdb hook rebuilt hwdb.bin for newly installed hardware database rules."
                if reason is None and action == "changed" and key == "/boot/initramfs-linux.img" and added_initramfs_inputs:
                    if (_same_file_meta(value["before"], state)
                            and all(_is_entry(record, owner=(0, 0), modes=("0600", "0644", "0755"))
                                    for record in (value["before"], state))):
                        reason = "The mkinitcpio hook rebuilt the initramfs for newly installed modprobe/initcpio/module files."
                if reason is None and key == "/etc/ld.so.cache" and action == "changed":
                    old_cache, new_cache = before.get("linker_cache") or {}, after.get("linker_cache") or {}
                    new_libraries = [path for name, path in new_cache.items() if name not in old_cache]
                    if (old_cache and new_libraries and not old_cache.keys() - new_cache.keys()
                            and all(installed_owner(owners.get(path)) or installed_derivation(path) is not None
                                    for path in new_libraries)):
                        reason = "The linker cache gained only libraries the installed dependencies own or register as alternatives, and lost none."
                if reason is None and action in ("added", "changed") and key in ACCOUNT_DATABASES and sysusers_all_installed:
                    allow_membership = (key in GROUP_DATABASES and bool(added_groups)
                                        and all(declared_group_change(name) for name in added_groups))
                    if _sysusers_database_matches(
                            key, state, sysusers_hashes.get(key, {}), before_account_databases,
                            allow_test_membership=allow_membership):
                        reason = "The account database differs only by verified installed-dependency sysusers identities/memberships and declared SeedDesk entries."
                if reason is None and action == "changed" and key in GROUP_DATABASES and added_groups:
                    old = value["before"]
                    neutral = provenance.get("group_database_hashes", {}).get(key)
                    coredump_known = (before["groups"].get("systemd-coredump") == after["groups"].get("systemd-coredump")
                                      or any(row["section"] == "groups" and row["key"] == "systemd-coredump"
                                             for row in result["expected"]))
                    if (neutral is not None and neutral == old.get("without_coredump_sha256", old.get("sha256"))
                            and _same_file_meta(state, old)
                            and coredump_known and all(declared_group_change(name) for name in added_groups)):
                        reason = "The account database differs only by declared installer memberships and the package's coredump identity."
                if reason is None and table is not None:
                    for row in table["entries"]:
                        # Package inventory needs the native ownership proof above.
                        if row.get("kind") == "host_package":
                            continue
                        if declaration_matches(row, key, after["files"]):
                            # Descendants have their own metadata; a table row's
                            # digest/type/mode constrains only its exact object.
                            exact = declared_name_matches(row["path"], key)
                            if exact and any(row.get(field) is not None and state.get(field) != row[field]
                                             for field in ("type", "mode", "uid", "sha256")):
                                continue
                            reason = "The installed controller's FOOTPRINT declares this object: " + row["description"]
                            break
                if reason is None and type(user_uid) is int and state.get("uid") == user_uid:
                    for row in provenance["user"]:
                        if declaration_matches(row, key, after["files"]):
                            reason = "The per-user footprint declares this path: " + row["description"]
                            owned_added.add(key)
                            break
                link = SCRIPTLET_LINKS.get(after.get("guest_profile"), {}).get(key)
                if (reason is None and link is not None and action == "added" and link[0] in added_packages
                        and state.get("type") == "symlink" and state.get("target") == link[1] and state.get("uid") == 0):
                    reason = "The installed dependency " + link[0] + "'s scriptlet links this path to " + link[1] + "."
            elif section == "groups" and action == "changed" and declared_group_change(key):
                reason = "The installer's declared footprint and completed private record identify this membership addition."
            elif section == "users" and action == "added":
                record = (sysusers_origins.get("users") or {}).get(key)
                if (isinstance(record, dict) and sysusers_source_installed(record.get("source"))
                        and state == record.get("user")
                        and 0 < state.get("uid", -1) < 1000 and 0 < state.get("gid", -1) < 1000
                        and state.get("shell") in SYSUSERS_NOLOGIN_SHELLS):
                    reason = "The installed dependency " + record["source"]["package"] + "'s sysusers.d file creates this locked system account."
            elif section == "groups" and action == "added":
                record = (sysusers_origins.get("groups") or {}).get(key)
                verified_users = set(sysusers_origins.get("users") or ())
                if (isinstance(record, dict) and sysusers_source_installed(record.get("source"))
                        and state == record.get("group")
                        and 0 < state.get("gid", -1) < 1000
                        and all(member in verified_users for member in state.get("members", []))):
                    reason = "The installed dependency " + record["source"]["package"] + "'s sysusers.d file creates this system group."
            elif section == "groups" and action == "changed" and key not in PRIVILEGED_ADMIN_GROUPS:
                members = (sysusers_origins.get("memberships") or {}).get(key)
                verified_users = set(sysusers_origins.get("users") or ())
                if (isinstance(members, dict) and members
                        and all(isinstance(info, dict) and member in verified_users and sysusers_source_installed(info.get("source"))
                                for member, info in members.items())
                        and value["before"].get("gid") == state.get("gid")
                        and state.get("members") == sorted(set(value["before"].get("members", [])) | set(members))):
                    reason = "An installed dependency's sysusers.d file adds its new locked system user to this stock group."
            elif section in ("sysctl", "kernel_files"):
                name = key.removeprefix("/proc/sys/").replace("/", ".") if section == "kernel_files" else key
                policy = provenance.get("live_values", {}).get(name)
                live = state.get("value")
                if (installed_owner(policy) and owners.get(policy.get("source")) == owner_record(policy) and live == policy["value"]):
                    reason = "The live value exactly matches the installed package's declared policy in " + policy["source"] + "."
                floor = HOST_KERNEL_FLOORS.get((section, key))
                old = (value.get("before") or {}).get("value") if action == "changed" else None
                if (reason is None and floor is not None and HOST_CLAIMS[0] in added_packages and live == floor
                        and old is not None and old.isdigit() and int(old) < int(floor)):
                    reason = "The installed host package's kernel-settings program raises this live limit to its declared floor."
                if (reason is None and section == "sysctl" and key == "fs.quota.free_dquots"
                        and action == "changed" and after["label"] in RUNTIME_INSTALL_LABELS):
                    allocated_before = (before["sysctl"].get("fs.quota.allocated_dquots") or {}).get("value", "")
                    allocated_after = (after["sysctl"].get("fs.quota.allocated_dquots") or {}).get("value", "")
                    if (allocated_before == allocated_after and allocated_before.isdecimal() and int(allocated_before) > 0
                            and isinstance(old, str) and old.isdecimal() and isinstance(live, str) and live.isdecimal()
                            and 0 <= int(old) <= int(allocated_before) and 0 <= int(live) <= int(allocated_before)):
                        reason = "The kernel's free dquot cache count fluctuated within an unchanged positive allocated_dquots pool during the live session."
            elif table is not None and section in ("system_units", "runtime_system_units", "runtime_user_units", "cgroup_entries"):
                for row in table["entries"]:
                    if row.get("kind") == "host_package" and not installed_owner(owners.get(row["path"])):
                        continue
                    if section == "cgroup_entries":
                        matches = declaration_matches(row, key, after["cgroup_entries"])
                    else:
                        # Only a row that names a unit declares one: the last part of a path
                        # such as a per-account directory's <uid> would match every unit.
                        unit = row["path"].rsplit("/", 1)[-1]
                        matches = unit.endswith(UNIT_SUFFIXES) and declared_name_matches(unit, key)
                    if matches and "seeddesk" in row["path"].lower() and state.get("active") != "failed":
                        reason = "The installed controller's FOOTPRINT declares this system object: " + row["description"]
                        break
        if (reason is None and action == "added" and section in ("users", "groups") and key in DYNAMIC_SERVICE_USERS
                and HOST_CLAIMS[0] in added_packages and after["label"] in RUNTIME_INSTALL_LABELS
                and state.get("gid") in DYNAMIC_IDENTITIES
                and (state.get("members") == [] if section == "groups"
                     else state.get("uid") == state.get("gid") and state.get("description") == "Dynamic User")):
            reason = "systemd synthesizes this identity for SeedDesk's DynamicUser unit while it runs."
        if reason is None and action == "added" and section in ("system_units", "global_user_units"):
            unit = "/usr/lib/systemd/" + ("user/" if section == "global_user_units" else "system/") + key
            owner = owners.get(unit)
            if installed_owner(owner):
                reason = "The installed dependency " + owner_names(owner) + " ships this unit file."
        if reason is None and action == "added" and table is not None:
            reason = installed_unit_reason(section, key, state, before, after, shipped_unit)
        if reason is None:
            pending.append(entry)
        else:
            result["expected"].append({**entry, "reason": reason})
    result["unexpected"] = pending
    apply_measurement(result, variation or [], after)
    pending = explain_package_directories(result["unexpected"], owned_added, result["expected"])
    result["unexpected"] = pending
    result["verdict"] = "passed" if result["complete"] and not pending else "failed"
    result["provenance"] = provenance
    return result


# Links an rpm dependency's install scriptlet creates and its removal leaves:
# path -> (package, link target).
SCRIPTLET_LINKS = {"fedora": {"/var/lib/dbus/machine-id": ("dbus-daemon", "/etc/machine-id")}}


def dependency_leftovers(before: dict, after: dict, directories: set[str], packages: set[str]) -> list[str]:
    """
    Identify leftovers from rpm dependencies installed and removed during the run (unowned parent
    dirs and scriptlet links rpm leaves behind):
    a dir qualifies only if removed packages owned it or paths inside and it holds only leftovers;
    links require a profile declaration.
    """
    removed = {name for name in packages if before["packages"].get(name, {}).get("state") != "installed"
               and after["packages"].get(name, {}).get("state") != "installed"}
    added = {path: record for path, record in after["files"].items() if path not in before["files"]}
    leftovers = {path for path, (package, target) in SCRIPTLET_LINKS.get(after.get("guest_profile"), {}).items()
                 if package in removed and added.get(path, {}).get("type") == "symlink"
                 and added[path].get("target") == target and added[path].get("uid") == 0}
    if not removed:
        return sorted(leftovers)
    children: dict[str, list[str]] = {}
    for path in after["files"]:
        children.setdefault(path.rsplit("/", 1)[0], []).append(path)
    for path in sorted((path for path in directories if added.get(path, {}).get("type") == "directory"
                        and added[path].get("uid") == 0), key=lambda path: -path.count("/")):
        if all(child in leftovers for child in children.get(path, ())):
            leftovers.add(path)
    return sorted(leftovers)


def explain_package_directories(pending: list, owned: set[str], expected: list) -> list:
    """
    Match unowned parent directories created by rpm to hold package paths;
    deeper dirs resolve first so nested dirs qualify when at least one descendant is package-owned
    and every added path beneath is explained.
    """
    def ancestors(key):
        while (key := key.rsplit("/", 1)[0]):
            yield key
    unexplained = Counter(parent for entry in pending if entry["section"] == "files"
                          for parent in ancestors(entry["key"]))
    holds_owned = {parent for key in owned for parent in ancestors(key)}
    candidates = sorted((entry for entry in pending if entry["section"] == "files" and entry["action"] == "added"
                         and entry["value"].get("type") == "directory"),
                        key=lambda entry: -entry["key"].count("/"))
    explained = set()
    for entry in candidates:
        key = entry["key"]
        if key in holds_owned and not unexplained[key]:
            explained.add(id(entry))
            expected.append({**entry, "reason": "Every path added beneath this new directory is explained, and it was made to hold package-owned or declared SeedDesk paths."})
            for parent in ancestors(key):
                unexplained[parent] -= 1
    return [entry for entry in pending if id(entry) not in explained]
