"""Base-image acquisition, cache integrity, and provisioned image sessions."""

from __future__ import annotations

from . import account_locations as locations

from contextlib import contextmanager
from host_pressure import dilated, timeout_report
from lock_context import LockMode
from lock_context import LockPurpose
from lock_context import acquire_flock
from lock_context import clear_holder_set
from lock_context import describe_lock
from lock_context import publish_exclusive_context
from lock_context import published_holder
from lock_context import release_flock
from dataclasses import dataclass
from pathlib import Path
import argparse
import errno
import hashlib
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import uuid

from process_scope import cancellation_boundary, current_cancellation

from . import boot_progress
from .boot_progress import BootProgress, BootWatch
from .operation import OperationExpired, bounded_seconds, check_operation, event_seconds, suspend_operation
from .configuration import (
    ARTIFACTS,
    CACHE,
    GUEST_HOST_KEY_NAME,
    SSH_KEY_NAME,
    CACHE_FAILURE_MARKER,
    CACHE_MARKER,
    CACHE_BUILD_FINISHING_SECONDS,
    CACHE_PROVISIONING_SECONDS,
    CACHE_READY_MARKER,
    CACHE_SCHEMA,
    Clock,
    GUEST_DISK_SIZE,
    GUEST_X_SERVER,
    HOST_COLLISION_LOG,
    HOST_COLLISION_SOCKET,
    HOST_COLLISION_WRAPPER,
    HOST_DESKTOP_LOG,
    HOST_DESKTOP_SERVICE,
    HOST_DESKTOP_TTY,
    HOST_DESKTOP_VT,
    HOST_DESKTOP_WRAPPER,
    PROVISIONED_CACHE_LOCK_NAME,
    PROVISIONED_CACHE_LOCK_POLL_SECONDS,
    PROVISIONED_CACHE_LOCK_REPORT_SECONDS,
    PROVISIONED_CACHE_RETAINED_PAIRS,
    PROVISIONED_CACHE_TURNSTILE_NAME,
    SSH_TRANSPORT_RETRY_INTERVAL_SECONDS,
    SYSTEM_CLOCK,
    guest_host_key_options,
    write_guest_known_hosts,
)
from .guest_bus import registered_connection_program
from .guest_recipes import GuestHostKey, selected_guest_recipe

from . import builder_status
from . import package_store
from .core import (
    _active_vm_artifact_pass_fds,
    ExactCacheFile,
    ExactCacheReferences,
    FileIdentity,
    BUILT_BASE_SCHEMA,
    arm_parent_death_signal,
    base_image_builder,
    built_base_manifest,
    cached_image,
    create_private_file,
    expected_base_sha256,
    require,
    require_background_work_process_priority,
    run,
    sha256_file,
)
from .margins import MarginKind, bounded_wait
from .slot_locking import (
    VmSlotLease,
    admitted_guest,
    admitted_vm_slot,
    slot_port,
)
from .visual_constants import BWRAP_PROBE_COMMAND
from .vm_config import REQUIRED_VM_APPLICATIONS
import atomic_file
import private_directories
import runtime_assets

PROVISIONED_CACHE_LOCK_NAME = "provisioned.lock"
PROVISIONED_CACHE_TURNSTILE_NAME = "provisioned.turnstile"
# Global lock serializes bootstrap, builders, and janitor while exact-pair hits use only their
# identity lock; turnstile prevents reader starvation of queued builders and stays for rolling
# compatibility. Contention is polled to report wait reasons and time out instead of hanging.
PROVISIONED_CACHE_LOCK_POLL_SECONDS = 0.25
PROVISIONED_CACHE_LOCK_REPORT_SECONDS = 30.0

# What one guest command costs on a machine doing one thing at a time.
# Every use stretches it by the host's contention, because this is the
# budget that fires on ordinary slowness rather than on a hang.
SSH_COMMAND_TIMEOUT_SECONDS = 60.0


def provisioning_package_command() -> str:
    return selected_guest_recipe().package_command()


def provisioning_cloud_config(public_key: str, cache_key: str, host_key: GuestHostKey) -> str:
    return selected_guest_recipe().cloud_config(public_key, cache_key, host_key)


def provisioning_store_config(log: Path, *, recipe=None) -> package_store.StoreConfig:
    return (recipe or selected_guest_recipe()).store_config(log)


def provisioning_netdev(port: int, config: package_store.StoreConfig, *, recipe=None) -> str:
    return (recipe or selected_guest_recipe()).netdev(port, config)


def cache_identity(public_key: str, host_public_key: str) -> tuple[str, dict[str, object]]:
    """Compute provisioned image cache identity from its recipe and guest host key. Because the host
    key is sealed into the image, a new key pair must produce a new image identity.
    """

    recipe = selected_guest_recipe()
    _, identity = recipe.cache_identity(public_key)
    identity = {**identity, "guest_host_public_key": " ".join(host_public_key.split()[:2])}
    if base_image_builder(recipe) is not None:
        # Include the local base disk's SHA-256 rather than just its build inputs: an overlay must
        # never mount onto rebuilt bytes it was not created from, and an unbuilt base matches no
        # image.
        identity["base_image_sha256"] = expected_base_sha256(recipe, CACHE / recipe.base_image_name)
    encoded = json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest(), identity


def artifact_assignment(value: str) -> tuple[str, Path]:
    """Parse one generation application artifact supplied by the root gate."""
    identifier, separator, raw_path = value.partition("=")
    if (
        not separator
        or re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", identifier) is None
        or not raw_path
    ):
        raise argparse.ArgumentTypeError(
            "application artifacts must be lower-case ID=PATH assignments"
        )
    return identifier, Path(raw_path)


#: Where the memory return's loop is written; /run goes with the guest.
GUEST_MEMORY_RETURN_SCRIPT = "/run/seeddesk-vm-memory-return"

#: Reclaim cold Inactive(file) page cache above a floor (no swap) so virtio-balloon free-page
#: reporting returns host memory. Sets page_reporting_order=0 (default 2 MiB blocks failed to report
#: 1.4 GiB free, holding 2.8 GiB host) and writes a script file because systemd-run expands $name in
#: command lines.
GUEST_MEMORY_RETURN = (
    "echo 0 | sudo tee /sys/module/page_reporting/parameters/page_reporting_order >/dev/null; "
    "printf '%s\\n' '#!/bin/sh' 'while :; do' "
    "'excess=$(awk \"/^Inactive\\(file\\):/ {print \\$2 - 262144}\" /proc/meminfo)' "
    "'if [ \"$excess\" -gt 65536 ]; then echo \"${excess}K\" > /sys/fs/cgroup/memory.reclaim 2>/dev/null || :; fi' "
    "'sleep 10' 'done' "
    f"| sudo tee {GUEST_MEMORY_RETURN_SCRIPT} >/dev/null; "
    "sudo systemd-run --quiet --collect --unit=seeddesk-vm-memory-return "
    f"/bin/sh {GUEST_MEMORY_RETURN_SCRIPT}; "
)

#: Limit Mesa llvmpipe to LP_NUM_THREADS=1 to avoid multi-thread rasterizer contention across
#: Weston, SeedDesk, GTK4, Qt, and Chromium on two vCPUs. Applied at runtime so cached base images
#: remain valid.
GUEST_LLVMPIPE_SETUP = (
    "sudo mkdir -p /etc/systemd/system.conf.d /etc/systemd/user.conf.d; "
    "printf '%s\\n' '[Manager]' 'DefaultEnvironment=LP_NUM_THREADS=1' "
    "| sudo tee /etc/systemd/system.conf.d/99-seeddesk-llvmpipe.conf "
    "/etc/systemd/user.conf.d/99-seeddesk-llvmpipe.conf >/dev/null; "
    "grep -qxF 'LP_NUM_THREADS=1' /etc/environment 2>/dev/null "
    "|| printf 'LP_NUM_THREADS=1\\n' | sudo tee -a /etc/environment >/dev/null; "
    "sudo systemctl set-environment LP_NUM_THREADS=1; "
    "sudo -u seedtest XDG_RUNTIME_DIR=/run/user/1000 systemctl --user set-environment LP_NUM_THREADS=1 2>/dev/null || true; "
)


GUEST_ARTIFACTS = "/mnt/seeddesk-artifacts"
#: The 9p mount tag an acceptance guest's staged files are shared under.
ARTIFACT_SHARE_TAG = "seeddesk-artifacts"
ARTIFACT_MEDIA = ("share", "share-copied")
#: Where a guest writes what the host keeps, and the writable 9p share's tag.
GUEST_OUTPUT = "/mnt/seeddesk-output"
OUTPUT_SHARE_TAG = "seeddesk-output"
#: The guest's whole journal, streamed into the output share while it runs.
GUEST_JOURNAL_NAME = "guest-journal.txt"


def runtime_setup_command(
    mode: str,
    cache_key: str,
    application_ids: tuple[str, ...] = (),
    *,
    fault: bool = True,
    performance_snapshot_seconds: int | None = None,
    medium: str = "share",
    output_share: bool = False,
    extra_setup: str = "",
    mode_fixture_name: str = "seeddeskctl-fault",
    data_assets: tuple[str, ...] = (),
    include_mutator_seed: bool = False,
) -> str:
    """Install one SeedDesk generation identically across interactive and acceptance guests: 'share'
    bind-mounts regular files over 9p (controller rejects symlinks; avoids RAM copy under
    overlay_placement), while 'share-copied' copies, drops output_share, and unmounts before
    services start (service mount namespaces cause umount status 32, and QEMU refuses snapshots with
    any 9p mount). Root-owned Xwayland copy satisfies controller; agent doubles are always installed
    because guests lack host credentials.
    """
    if medium not in ARTIFACT_MEDIA:
        raise ValueError(f"unknown artifact medium {medium!r}")
    if performance_snapshot_seconds not in (None, 1):
        raise ValueError("the VM capture fixture supports only its one-second cadence")
    if mode_fixture_name not in ("seeddeskctl-fault", "seeddesk-mode-fixture"):
        raise ValueError("unknown protected-mode fixture executable")
    linked = medium == "share"
    executables = ["seeddesk", "seeddeskctl", "sdscheduler", mode_fixture_name, "seeddesk-desktop",
                   "seeddesk-renderer", "seeddesk-wayland-probe",
                   "seeddesk-shutdown-probe", "portal-client"]
    if include_mutator_seed:
        executables.append("seeddesk-mutator-seed")
    if fault:
        executables += ["seeddesk-fault", "seeddeskctl-fault", "seeddesk-desktop-fault",
                        "seeddesk-renderer-fault", "seeddesk-app-catalog-fault"]
    for identifier in application_ids:
        executables.append(f"seeddesk-{identifier}")
        if fault:
            executables.append(f"seeddesk-{identifier}-fault")
    if any(name not in runtime_assets.names(data_assets) for name in data_assets):
        raise ValueError("unknown shared runtime data asset")
    # Flat runtime data uses the same regular-file transport, without an app
    # identity, startup probe, or fault twin.
    names = list(dict.fromkeys([*executables, *data_assets]))
    if linked:
        executables_setup = (
            "sudo sh -c 'cd /opt/seeddesk && for name in " + " ".join(names) + "; do "
            f": > \"$name\" && mount --bind -o ro \"{GUEST_ARTIFACTS}/$name\" \"$name\" || exit 1; done'; "
        )
    else:
        executables_setup = "".join(
            f"sudo install -m 0755 {GUEST_ARTIFACTS}/{name} /opt/seeddesk/{name}; " for name in names)
    mount_medium = f"sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro,cache=loose {ARTIFACT_SHARE_TAG} {GUEST_ARTIFACTS}; "
    unmount_medium = "" if linked else "sudo umount /mnt/seeddesk-artifacts; "
    if output_share and medium == "share-copied":
        raise ValueError("a guest whose memory is saved cannot keep an output share mounted")
    output_setup = (
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(shlex.quote(GUEST_OUTPUT), mode=0o755)) + "; "
        f"sudo mount -t 9p -o trans=virtio,version=9p2000.L {OUTPUT_SHARE_TAG} {GUEST_OUTPUT}; "
        "sudo systemd-run --quiet --collect --unit=seeddesk-vm-journal-share "
        f"-p StandardOutput=append:{GUEST_OUTPUT}/{GUEST_JOURNAL_NAME} "
        "journalctl -b --follow --lines=all --no-pager -o short-precise; "
        if output_share
        else ""
    )
    mode_setup = "sudo modprobe vkms; " if mode == "vkms" else ""
    performance_setup = (
        private_directories.private_directory_command("/home/seedtest/.local/share/seeddesk/runtime") + "; "
        "printf '1\\n' | (umask 077; tee /home/seedtest/.local/share/seeddesk/runtime/vm-capture-cadence.new) >/dev/null; "
        "mv /home/seedtest/.local/share/seeddesk/runtime/vm-capture-cadence.new /home/seedtest/.local/share/seeddesk/runtime/vm-capture-cadence; "
        if performance_snapshot_seconds is not None else ""
    )
    interactive_input_files = (
        "sudo install -m 0755 /mnt/seeddesk-artifacts/interactive-input.py /opt/seeddesk/interactive-input; "
        "sudo install -m 0644 /mnt/seeddesk-artifacts/closed_gesture.py /opt/seeddesk/closed_gesture.py; "
        if mode != "vkms"
        else ""
    )
    interactive_input_setup = (
        "printf '%s\\n' 'SUBSYSTEM==\"input\", KERNEL==\"event*\", ATTRS{name}==\"QEMU Virtio MultiTouch\", ENV{WL_OUTPUT}=\"card0-Virtual-1\"' "
        "| sudo tee /etc/udev/rules.d/99-seeddesk-vm-touchscreen.rules >/dev/null; "
        "sudo udevadm control --reload-rules; sudo udevadm trigger --subsystem-match=input; "
        "printf '%s\\n' '[Unit]' 'Description=SeedDesk bounded VM touchpad' 'After=systemd-udevd.service' '' "
        "'[Service]' 'Type=simple' 'ExecStartPre=/sbin/modprobe uinput' "
        "'ExecStart=/opt/seeddesk/interactive-input serve' 'Restart=on-failure' "
        "'RuntimeDirectory=seeddesk-interactive-input' 'NoNewPrivileges=true' "
        "'ProtectSystem=strict' 'ProtectHome=true' 'PrivateTmp=true' '' "
        "'[Install]' 'WantedBy=multi-user.target' "
        "| sudo tee /etc/systemd/system/seeddesk-interactive-input.service >/dev/null; "
        "sudo systemctl enable --now seeddesk-interactive-input.service; "
        if mode != "vkms"
        else ""
    )
    from .account_session import setup_command as account_session_setup

    # Pre-create first-use dirs via normal read API on the user bus (no grant written) before
    # desktop start so WirePlumber does not lazily create PermissionStore dirs during a Camera graph
    # and cursor painter can write under icons. Makes no claim about Camera's age guard.
    account_data_setup = (private_directories.private_directory_program() + registered_connection_program()
                          + r'''
import os, pwd
from pathlib import Path
from gi.repository import Gio, GLib

# A connection of its own, registered by a Hello of its own with no limit:
# GDBus's own registration says Hello under its 25-second default.
bus, _ = registered_connection("unix:path=/run/user/" + str(os.getuid()) + "/bus", GLib.MAXINT)
try:
    try:
        # GLib.MAXINT is GDBus's documented no-timeout: -1 would leave the
        # lookup to its 25-second default. The host bounds its own wait for
        # the setup command that runs this.
        bus.call_sync("org.freedesktop.impl.portal.PermissionStore",
            "/org/freedesktop/impl/portal/PermissionStore", "org.freedesktop.impl.portal.PermissionStore",
            "Lookup", GLib.Variant("(ss)", ("devices", "camera")), None, Gio.DBusCallFlags.NONE, GLib.MAXINT, None)
    except GLib.Error as error:
        if Gio.DBusError.get_remote_error(error) != "org.freedesktop.portal.Error.NotFound":
            raise
finally:
    bus.close_sync(None)
private_directory(Path(pwd.getpwuid(os.getuid()).pw_dir) / ".local/share/icons", 0o755, exist_ok=True)
''')

    # Name `.local` itself to `install`: a missing intermediate directory is
    # otherwise created as root even though the final `.local/bin` is handed
    # to seedtest, leaving ordinary user-owned state impossible to create.
    return (
        "set -eux; "
        f'test "$(cat {CACHE_MARKER})" = "{cache_key}"; '
        f"{mount_medium}"
        f"{output_setup}"
        f"{executables_setup}"
        f"{selected_guest_recipe().host_policy_install_command()}"
        # Root-owned and unwritable by anyone else, because this is what the
        # privileged controller is about to install as the only X server this
        # guest's SeedDesk will start.
        f"sudo install -o root -g root -m 0755 /mnt/seeddesk-artifacts/Xwayland {GUEST_X_SERVER}; "
        # The cases deliver physical keys using a deliberately German host keyboard.
        f"{selected_guest_recipe().keyboard_setup_command()}"

        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(
            "/home/seedtest/SeedDesk", "/home/seedtest/SeedDesk/scripts", "/home/seedtest/SeedDesk/src",
            "/home/seedtest/.nvm/versions/node/v24.18.1/bin", "/home/seedtest/.local", "/home/seedtest/.local/bin",
            mode=0o755, owner="seedtest:seedtest")) + "; "
        "sudo install -m 0644 -o seedtest -g seedtest /mnt/seeddesk-artifacts/operational-Makefile /home/seedtest/SeedDesk/Makefile; "
        "sudo install -m 0644 -o seedtest -g seedtest /mnt/seeddesk-artifacts/operational-account.mk /home/seedtest/SeedDesk/scripts/account.mk; "
        "sudo install -m 0755 -o seedtest -g seedtest /mnt/seeddesk-artifacts/operational-stop.sh /home/seedtest/SeedDesk/scripts/stop.sh; "
        "sudo install -m 0644 -o seedtest -g seedtest /mnt/seeddesk-artifacts/locations.conf /home/seedtest/SeedDesk/src/locations.conf; "
        "tar -xzf /mnt/seeddesk-artifacts/operational-scripts.tar.gz -C /home/seedtest/SeedDesk; "
        "sudo install -m 0755 -o seedtest -g seedtest /mnt/seeddesk-artifacts/operational-crash-report.sh /home/seedtest/SeedDesk/scripts/crash-report.sh; "
        # The source profiles supply the selected login; each agent's native
        # conversations are retained in its private sandbox profile.
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(
            "/home/seedtest/.claude", "/home/seedtest/.codex", "/home/seedtest/.config",
            owner="seedtest:seedtest")) + "; "
        "sudo -u seedtest /usr/bin/python3 -c " + shlex.quote(account_data_setup) + "; "
        # The guest's person has told Git who they are, as installing SeedDesk
        # asks: the Mutator refuses provider setup and chats until Git has a
        # name and an email for the commits they keep.
        "sudo runuser -u seedtest -- git config --global user.name SeedDesk; "
        "sudo runuser -u seedtest -- git config --global user.email seeddesk@invalid; "
        "sudo runuser -u seedtest -- git -C /home/seedtest/SeedDesk init -b main; "
        "sudo runuser -u seedtest -- git -C /home/seedtest/SeedDesk commit --allow-empty -m base; "
        # Conversation fixtures opt in to their fake backends. The optional-
        # provider scenario clears this choice before exercising first setup.
        f"{fake_provider_settings_command('/home/seedtest/SeedDesk')}"
        "sudo install -m 0755 -o seedtest -g seedtest /mnt/seeddesk-artifacts/fake-codex /home/seedtest/.nvm/versions/node/v24.18.1/bin/codex; "
        "sudo install -m 0755 -o seedtest -g seedtest /mnt/seeddesk-artifacts/fake-claude /home/seedtest/.local/bin/claude; "
        "sudo install -m 0644 /mnt/seeddesk-artifacts/capture_marker.py /opt/seeddesk/capture_marker.py; "
        # Every agent double reaches the one MCP server SeedDesk declared to it
        # through this, which is what makes the provider surfaces comparable.
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command("/usr/share/seeddesk-vm-doubles", mode=0o755)) + "; "
        "sudo install -m 0644 /mnt/seeddesk-artifacts/fake-mcp.py /usr/share/seeddesk-vm-doubles/fake_mcp.py; "
        # Streaming pauses remain realistic in the guest. The helper exposes
        # an immediate clock only to explicitly isolated process unit tests.
        "sudo install -m 0644 /mnt/seeddesk-artifacts/fake-provider-timing.py /usr/share/seeddesk-vm-doubles/fake_provider_timing.py; "
        f"{interactive_input_files}"
        f"{account_session_setup()}"
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command("/var/lib/seeddesk", mode=0o711, owner="root:root")
                                    + "; " + private_directories.private_directory_command("/var/lib/seeddesk/accounts", owner="root:root")) + "; "
        "sudo /usr/bin/python3 -c " + shlex.quote(
            "import os; from pathlib import Path; p=Path('/var/lib/seeddesk/accounts/1000'); "
            "t=p.with_name(p.name+'.new'); f=t.open('w'); os.fchmod(f.fileno(),0o644); "
            "f.write('/home/seedtest/SeedDesk\\n'); f.close(); t.replace(p)") + "; "
        f"sudo /opt/seeddesk/{mode_fixture_name} --account-launch-mode-fixture account-v1; "
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command("/var/lib/seeddesk/maintenance", mode=0o755, owner="root:root")) + "; "
        "sudo install -o root -g root -m 0755 /mnt/seeddesk-artifacts/maintenance-controller /var/lib/seeddesk/maintenance/seeddeskctl.new; "
        "sudo mv /var/lib/seeddesk/maintenance/seeddeskctl.new /var/lib/seeddesk/maintenance/seeddeskctl; "
        "sudo install -o root -g root -m 0555 /mnt/seeddesk-artifacts/maintenance-account-bridge /var/lib/seeddesk/maintenance/seeddeskctl-account.new; "
        "sudo mv /var/lib/seeddesk/maintenance/seeddeskctl-account.new /var/lib/seeddesk/maintenance/seeddeskctl-account; "
        "sudo /usr/bin/python3 -c " + shlex.quote(
            "import hashlib,json,os; from pathlib import Path; p=Path('/var/lib/seeddesk/maintenance/root-program-v1.json'); "
            "t=p.with_name(p.name+'.new'); "
            "f=t.open('w'); os.fchmod(f.fileno(),0o600); "
            "json.dump({'version':1,'sha256':hashlib.sha256(Path('/var/lib/seeddesk/maintenance/seeddeskctl').read_bytes()).hexdigest()},f); "
            "f.close(); t.replace(p)") + "; "
        f"{extra_setup}"
        f"{unmount_medium}"
        f"{interactive_input_setup}"
        f"{GUEST_MEMORY_RETURN}"
        f"{GUEST_LLVMPIPE_SETUP}"
        f"{performance_setup}"
        f"{mode_setup}"
        "sudo systemctl daemon-reload; "
        # Mask both getty@ and autovt@ on this VT before chvt so neither races Weston's PAM session
        # (logind spawns autovt@ on free VTs, getty@ on explicit ones). tty7 stays unmasked for the
        # negative graphical-session check.
        f"sudo systemctl mask --runtime --now getty@{HOST_DESKTOP_TTY}.service autovt@{HOST_DESKTOP_TTY}.service; "
        f"sudo chvt {HOST_DESKTOP_VT}; "
        # Start Weston only after mode_setup (VKMS has no DRM device at boot, so an enabled unit
        # would exhaust restart limits before vkms loads). Use idempotent start, not restart, to
        # avoid overlapping active PAM sessions colliding with host-session selection.
        f"sudo rm -f {HOST_DESKTOP_LOG}; "
        f"if ! sudo systemctl start {HOST_DESKTOP_SERVICE}; then "
        f"sudo systemctl status {HOST_DESKTOP_SERVICE} --no-pager; "
        f"sudo journalctl -u {HOST_DESKTOP_SERVICE} --no-pager -o short-monotonic; "
        f"sudo cat {HOST_DESKTOP_LOG} 2>/dev/null || true; "
        "exit 1; fi"
    )


#: Select the sole Weston compositor into $weston, ignoring any `weston` process whose parent is
#: also `weston` (forked keyboard/shell helpers before exec) and vanished PIDs while still failing
#: if a second real compositor exists.
HOST_COMPOSITOR_SELECTION = (
    "weston=; for pid in $(pgrep -x weston); do "
    'parent=$(ps -o ppid= -p "$pid" | tr -d " "); test -n "$parent" || continue; '
    'test "$(ps -o comm= -p "$parent")" = weston && continue; weston="$weston $pid"; '
    'done; set -- $weston; test "$#" = 1 || exit 1; weston=$1; '
)


def host_desktop_session_probe(*, active: bool = True) -> str:
    """Prove the VM fixture is a real local graphical logind session."""
    active_checks = (
        f' && test "$(cat /sys/class/tty/tty0/active)" = {HOST_DESKTOP_TTY}'
        ' && test "$(loginctl show-session "$id" --property=Active --value)" = yes'
        ' && test "$state" = active'
        if active
        else ""
    )
    return (
        f"systemctl is-active --quiet {HOST_DESKTOP_SERVICE} || exit 1; "
        "matches=0; claims=0; selected=; "
        "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
        'vt=$(loginctl show-session "$id" --property=VTNr --value); '
        'tty=$(loginctl show-session "$id" --property=TTY --value); '
        'state=$(loginctl show-session "$id" --property=State --value); '
        # A closing record may outlive its scope. Like the controller, count
        # only State=active records as claims, even in a background probe.
        'if test "$state" = active && { '
        f'test "$vt" = {HOST_DESKTOP_VT} || test "$tty" = {HOST_DESKTOP_TTY}; }}; '
        "then claims=$((claims + 1)); fi; "
        f'if test "$vt" = {HOST_DESKTOP_VT} && '
        f'test "$tty" = {HOST_DESKTOP_TTY} && '
        'test "$(loginctl show-session "$id" --property=User --value)" = 1000 && '
        'test "$(loginctl show-session "$id" --property=Seat --value)" = seat0 && '
        'test "$(loginctl show-session "$id" --property=Remote --value)" = no && '
        'test "$(loginctl show-session "$id" --property=Type --value)" = wayland && '
        'test "$(loginctl show-session "$id" --property=Class --value)" = user'
        f'{active_checks}; then matches=$((matches + 1)); selected="$id"; fi; '
        'done; test "$matches" = 1 || exit 1; test "$claims" = 1 || exit 1; '
        f"{HOST_COMPOSITOR_SELECTION}"
        'grep -Fq "/session-$selected.scope" "/proc/$weston/cgroup"'
    )


def validated_ssh_public_key(
    exact_key: ExactCacheFile, exact_public: ExactCacheFile
) -> str:
    """Validate one already-open SSH pair and return its canonical public key."""

    key = exact_key.path
    public_path = exact_public.path
    references = ExactCacheReferences(
        {key.name: exact_key, public_path.name: exact_public}
    )
    try:
        declared_fields = (
            references.paths[public_path.name]
            .read_text(encoding="utf-8")
            .strip()
            .split()
        )
        require(
            len(declared_fields) >= 2,
            f"the cached SSH public key {public_path} is malformed",
            f"delete both {key} and {public_path}, then rerun the acceptance gate",
            f"ssh-keygen -y -f {key}",
        )
        derived_fields = run(
            ["ssh-keygen", "-y", "-f", str(references.paths[key.name])],
            capture=True,
        ).stdout.strip().split()
        require(
            len(derived_fields) >= 2,
            f"ssh-keygen could not derive a public key from {key}",
            f"delete both {key} and {public_path}, then rerun the acceptance gate",
            f"ssh-keygen -y -f {key}",
        )
        derived = " ".join(derived_fields[:2])
        declared = " ".join(declared_fields[:2])
        require(
            derived == declared,
            "the cached VM SSH private and public keys do not match",
            f"delete both {key} and {public_path}, then rerun the acceptance gate",
            f"ssh-keygen -y -f {key}",
        )
        exact_key.assert_intact()
        exact_public.assert_intact()
        return derived
    finally:
        references.close()


def ensure_ssh_key(*, create: bool = True) -> tuple[Path, str]:
    CACHE.mkdir(parents=True, exist_ok=True)
    key = CACHE / SSH_KEY_NAME
    public_path = key.with_suffix(".pub")
    key_present = os.path.lexists(key)
    public_present = os.path.lexists(public_path)
    require(
        key_present == public_present,
        "the VM cache contains only half of its SSH key pair",
        f"delete both {key} and {public_path}, then rerun the acceptance gate",
        f"test ! -e {key} && test ! -e {public_path}",
    )
    if not key_present and create:
        run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)])
        key_present = public_present = True
    require(
        key_present and public_present,
        "the VM cache has no SSH key pair",
        "let the exclusive provisioned-cache builder create the key pair",
        f"test -f {key} && test -f {public_path}",
    )
    exact_key = ExactCacheFile(key, "provisioned VM SSH private key")
    exact_public = ExactCacheFile(public_path, "provisioned VM SSH public key")
    try:
        return key, validated_ssh_public_key(exact_key, exact_public)
    finally:
        exact_public.close()
        exact_key.close()


def ensure_guest_host_key(*, create: bool = True) -> GuestHostKey:
    """Create or load the shared guest SSH host key pair beside the harness pair. Only the public
    half leaves the cache (as the run's known-hosts entry), except onto a guest's seed disk.
    """

    CACHE.mkdir(parents=True, exist_ok=True)
    key = CACHE / GUEST_HOST_KEY_NAME
    public_path = key.with_suffix(".pub")
    key_present = os.path.lexists(key)
    public_present = os.path.lexists(public_path)
    require(
        key_present == public_present,
        "the VM cache contains only half of the guests' SSH host key pair",
        f"delete both {key} and {public_path}, then rerun the acceptance gate",
        f"test ! -e {key} && test ! -e {public_path}",
    )
    if not key_present and create:
        run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "seeddesk-vm-guest", "-f", str(key)])
        key_present = public_present = True
    require(
        key_present and public_present,
        "the VM cache has no SSH host key pair for its guests",
        "let the exclusive provisioned-cache builder create the key pair",
        f"test -f {key} && test -f {public_path}",
    )
    exact_key = ExactCacheFile(key, "guests' SSH host private key")
    exact_public = ExactCacheFile(public_path, "guests' SSH host public key")
    try:
        public = validated_ssh_public_key(exact_key, exact_public)
        references = ExactCacheReferences({key.name: exact_key})
        try:
            private = references.paths[key.name].read_text(encoding="ascii")
        finally:
            references.close()
        exact_key.assert_intact()
        return GuestHostKey(private=private, public=public)
    finally:
        exact_public.close()
        exact_key.close()


def _open_provisioned_cache_lock(path: Path) -> int:
    try:
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise RuntimeError(
                f"the provisioned VM cache lock must not be a symbolic link: {path}"
            ) from error
        raise
    try:
        metadata = os.fstat(descriptor)
        require(
            stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid(),
            "the provisioned VM cache lock is not a regular file owned by this user",
            f"restore exactly {path} as this user's regular lock file",
            f"stat {shlex.quote(os.fspath(path))}",
        )
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def shared_builder_report(cache_key: str | None) -> str:
    """Return a best-effort summary of shared builders' published progress for waiter reports;
    missing or unreadable status adds nothing and never affects decisions.
    """

    try:
        summary = builder_status.summarize(cache=CACHE, cache_key=cache_key)
    except OSError:
        return ""
    return f" {summary}" if summary else ""


def _acquire_provisioned_cache_flock(
    descriptor: int,
    path: Path,
    mode: LockMode,
    *,
    blocking: bool,
    purpose: LockPurpose,
    description: str,
    cache_key: str | None = None,
    clock: Clock = SYSTEM_CLOCK,
) -> bool:
    """Acquire a cache lock with bounded, visible contention reporting. Because the lock holder may
    be spending tens of minutes downloading packages, progress reports and timeouts include the
    builder's own published status.
    """

    if acquire_flock(
        descriptor,
        mode,
        blocking=False,
        purpose=purpose,
    ):
        return True
    if not blocking:
        return False

    started = clock.monotonic()
    next_report = started
    # Timeout budget matches another builder's full build: package installation
    # (`cache_provisioning_budget()`) plus dilated `CACHE_BUILD_FINISHING_SECONDS` for the remaining
    # steps; beyond that, the holder has stalled or failed.
    with bounded_wait(
        MarginKind.LOCK_ACQUISITION,
        cache_provisioning_budget() + dilated(CACHE_BUILD_FINISHING_SECONDS),
        clock=clock.monotonic,
    ) as wait:
        while True:
            now = clock.monotonic()
            if wait.expired:
                elapsed = round(now - started)
                elapsed_unit = "second" if elapsed == 1 else "seconds"
                raise RuntimeError(
                    f"the {description} did not become available within {elapsed} {elapsed_unit}, "
                    "the whole budget of the build holding it (its package installation's "
                    f"{cache_provisioning_budget():g} seconds and "
                    f"{dilated(CACHE_BUILD_FINISHING_SECONDS):g} for the rest of its work): that build "
                    f"stalled or failed; requested purpose={purpose.value}. Last published context: "
                    f"{describe_lock(path)}"
                    f"{shared_builder_report(cache_key)}"
                )
            if now >= next_report:
                elapsed = round(now - started)
                elapsed_unit = "second" if elapsed == 1 else "seconds"
                print(
                    f"Waiting for the {description}; "
                    f"{elapsed} {elapsed_unit} elapsed. "
                    f"Requested purpose={purpose.value}. Published acquisitions: "
                    f"{describe_lock(path)}"
                    f"{shared_builder_report(cache_key)}",
                    flush=True,
                )
                next_report = now + PROVISIONED_CACHE_LOCK_REPORT_SECONDS
            clock.sleep(min(PROVISIONED_CACHE_LOCK_POLL_SECONDS, wait.remaining))
            if acquire_flock(
                descriptor,
                mode,
                blocking=False,
                purpose=purpose,
            ):
                wait.matched = True
                return True


@contextmanager
def provisioned_cache_lock(*, exclusive: bool, blocking: bool = True):
    """Guard global cache bootstrap and cleanup through a fair turnstile. Shared mode is only for
    rolling-upgrade compatibility with older sessions; new sessions use
    `provisioned_cache_entry_lock` for sealed pairs.
    """
    CACHE.mkdir(parents=True, exist_ok=True)
    lock_path = CACHE / PROVISIONED_CACHE_LOCK_NAME
    turnstile_path = CACHE / PROVISIONED_CACHE_TURNSTILE_NAME
    turnstile = _open_provisioned_cache_lock(turnstile_path)
    try:
        descriptor = _open_provisioned_cache_lock(lock_path)
    except BaseException:
        os.close(turnstile)
        raise
    mode = LockMode.EXCLUSIVE if exclusive else LockMode.SHARED
    purpose = LockPurpose.VM_CACHE_PROVISION if exclusive else LockPurpose.VM_CACHE_READ
    turnstile_acquired = False
    acquired = False
    try:
        turnstile_acquired = _acquire_provisioned_cache_flock(
            turnstile,
            turnstile_path,
            LockMode.EXCLUSIVE,
            blocking=blocking,
            purpose=purpose,
            description="provisioned VM cache queue",
        )
        if not turnstile_acquired:
            yield None
            return
        publish_exclusive_context(turnstile, purpose)
        acquired = _acquire_provisioned_cache_flock(
            descriptor,
            lock_path,
            mode,
            blocking=blocking,
            purpose=purpose,
            description="provisioned VM cache",
        )
        if not acquired:
            yield None
            return
        acquired = True
        if exclusive:
            clear_holder_set(lock_path)
            publish_exclusive_context(descriptor, purpose)
        else:
            with published_holder(lock_path, purpose, mode):
                release_flock(turnstile)
                turnstile_acquired = False
                yield descriptor
                return
        release_flock(turnstile)
        turnstile_acquired = False
        yield descriptor
    finally:
        try:
            if acquired:
                release_flock(descriptor)
        finally:
            try:
                if turnstile_acquired:
                    release_flock(turnstile)
            finally:
                os.close(descriptor)
                os.close(turnstile)


@contextmanager
def provisioned_cache_entry_lock(
    cache_key: str,
    *,
    exclusive: bool,
    blocking: bool = True,
    cache: Path | None = None,
):
    """Lock one exact provisioned image pair without blocking other keys; the lock file lives in
    `cache` (when given) beside the guarded files.
    """

    require(
        re.fullmatch(r"[0-9a-f]{64}", cache_key) is not None,
        "the provisioned VM cache lock received an invalid cache identity",
        "start a new VM validation attempt",
        "inspect the provisioned-cache validation session",
    )
    directory = CACHE if cache is None else cache
    directory.mkdir(parents=True, exist_ok=True)
    lock_path = directory / f"provisioned-{cache_key}.lock"
    descriptor = _open_provisioned_cache_lock(lock_path)
    mode = LockMode.EXCLUSIVE if exclusive else LockMode.SHARED
    purpose = LockPurpose.VM_CACHE_PROVISION if exclusive else LockPurpose.VM_CACHE_READ
    acquired = False
    try:
        acquired = _acquire_provisioned_cache_flock(
            descriptor,
            lock_path,
            mode,
            blocking=blocking,
            purpose=purpose,
            description=f"provisioned VM cache entry {cache_key[:12]}",
            cache_key=cache_key,
        )
        if not acquired:
            yield None
            return
        if exclusive:
            clear_holder_set(lock_path)
            publish_exclusive_context(descriptor, purpose)
            yield descriptor
            return
        with published_holder(lock_path, purpose, mode):
            yield descriptor
    finally:
        try:
            if acquired:
                release_flock(descriptor)
        finally:
            os.close(descriptor)


PROVISIONED_CACHE_ENTRY = re.compile(
    r"provisioned-([0-9a-f]{64})\.(qcow2|json|vmlinuz|initrd)"
)
PROVISIONED_CACHE_PARTIAL = re.compile(
    r"\.provisioned-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
    r"\.partial\.(qcow2|vmlinuz|initrd)"
)

#: Guest kernel and initrd extracted at seal time so acceptance guests direct-boot them, skipping
#: firmware disk boot and GRUB's emulated BIOS reads (~2 s saved per boot).
PROVISIONED_BOOT_FILES = ("vmlinuz", "initrd")
#: The mode of every provisioned image, its boot files and its manifest. The image holds the guests' SSH host
#: private key, so only this account may read it, and nothing may write it once it is sealed.
PROVISIONED_CACHE_MODE = 0o400

#: Added to the sealed guest's own kernel command line. Plymouth draws a boot
#: splash nobody sees and holds units back until it quits; its units are
#: conditioned on this switch, so nothing has to be masked for it.
DIRECT_BOOT_ADDITIONS = ("plymouth.enable=0",)


def provisioned_boot_paths(cache_key: str) -> dict[str, Path]:
    return {
        suffix: CACHE / f"provisioned-{cache_key}.{suffix}"
        for suffix in PROVISIONED_BOOT_FILES
    }


def direct_boot_command_line(proc_command_line: str) -> str:
    """The sealed guest's command line, without what only GRUB says."""

    words = [
        word for word in proc_command_line.split()
        if not word.startswith("BOOT_IMAGE=") and word not in DIRECT_BOOT_ADDITIONS
    ]
    require(
        any(word.startswith("root=") for word in words),
        f"the provisioned guest booted without a root= argument: {proc_command_line!r}",
        "inspect the base image's GRUB configuration",
        "cat /proc/cmdline",
    )
    return " ".join((*words, *DIRECT_BOOT_ADDITIONS))


@dataclass(frozen=True)
class DirectBoot:
    """Direct-boot kernel, initrd, and sealed command line; QEMU appends `held_clock.KERNEL_WORD` at
    launch so root can enable SeedDesk's test clock via a control file before login.
    """

    kernel: Path
    initrd: Path
    command_line: str

    def qemu_arguments(self) -> list[str]:
        # The test clock's kernel word is added here, at the start, never to
        # the sealed line: the manifest and the cache key stay as they were,
        # and only a guest the harness boots carries it.
        from .held_clock import KERNEL_WORD

        return ["-kernel", str(self.kernel), "-initrd", str(self.initrd),
                "-append", f"{self.command_line} {KERNEL_WORD}"]


def _provisioned_cache_entries() -> dict[str, dict[str, tuple[Path, os.stat_result]]]:
    """Return only exact, owned provisioned-cache image and manifest names."""

    entries: dict[str, dict[str, tuple[Path, os.stat_result]]] = {}
    for entry in os.scandir(CACHE):
        match = PROVISIONED_CACHE_ENTRY.fullmatch(entry.name)
        if match is None:
            continue
        try:
            metadata = entry.stat(follow_symlinks=False)
        except FileNotFoundError:
            continue
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
            continue
        entries.setdefault(match.group(1), {})[match.group(2)] = (
            Path(entry.path),
            metadata,
        )
    return entries


def _unlink_unchanged_cache_entry(path: Path, expected: os.stat_result) -> bool:
    """Unlink one entry only while its exact regular-file identity still stands."""

    try:
        current = path.stat(follow_symlinks=False)
    except FileNotFoundError:
        return False
    require(
        stat.S_ISREG(current.st_mode)
        and current.st_uid == os.geteuid()
        and (current.st_dev, current.st_ino) == (expected.st_dev, expected.st_ino),
        f"the provisioned VM cache entry changed while its janitor inspected {path}",
        "let the current cache operation finish, then retry the gate",
        f"stat {shlex.quote(os.fspath(path))}",
    )
    path.unlink()
    return True


def prune_provisioned_cache(cache_key: str) -> int | None:
    """Retain the current and three most recently used sealed cache pairs. Caller holds the global
    exclusive lock (excluding older sessions); each candidate is unlinked only under a nonblocking
    keyed exclusive lock so cleanup never delays a gate verdict.
    """

    require(
        re.fullmatch(r"[0-9a-f]{64}", cache_key) is not None,
        "the VM cache janitor received an invalid current cache identity",
        "start a new VM validation attempt",
        "inspect the provisioned-cache validation session",
    )
    with provisioned_cache_entry_lock(
        cache_key, exclusive=True, blocking=False
    ) as current_lock:
        if current_lock is None:
            return None
        entries = _provisioned_cache_entries()
        current = entries.get(cache_key, {})
        require(
            set(current) == {"qcow2", "json", *PROVISIONED_BOOT_FILES},
            "the current provisioned VM cache pair disappeared before cleanup",
            "start a new VM validation attempt",
            f"ls -l {shlex.quote(os.fspath(CACHE))}",
        )

        # The pair just used becomes the newest pair only after its attempt
        # releases its keyed lifetime lock. Another attempt using the same
        # pair makes the nonblocking acquisition above skip this janitor pass.
        now = time.time_ns()
        for path, _ in current.values():
            os.utime(path, ns=(now, now), follow_symlinks=False)
    entries = _provisioned_cache_entries()

    complete = [
        (
            max(parts["qcow2"][1].st_mtime_ns, parts["json"][1].st_mtime_ns),
            key,
        )
        for key, parts in entries.items()
        if {"qcow2", "json"} <= set(parts)
    ]
    complete.sort(reverse=True)
    # Rebuild the set from the ordered list so a cache entry with a bogus
    # future timestamp cannot force the current pair above the declared cap.
    retained = {cache_key}
    recent_others = [entry for entry in complete if entry[1] != cache_key]
    retained.update(
        key
        for _, key in recent_others[: PROVISIONED_CACHE_RETAINED_PAIRS - 1]
    )

    # Every builder holds the global exclusive lock through publication, so
    # these exact temporary names can only belong to abandoned builds now.
    # Keep the same ownership and identity checks as sealed-entry retirement.
    removed = 0
    for entry in os.scandir(CACHE):
        if PROVISIONED_CACHE_PARTIAL.fullmatch(entry.name) is None:
            continue
        try:
            metadata = entry.stat(follow_symlinks=False)
        except FileNotFoundError:
            continue
        if stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid():
            if _unlink_unchanged_cache_entry(Path(entry.path), metadata):
                removed += 1
    for key, parts in entries.items():
        if key in retained:
            continue
        with provisioned_cache_entry_lock(
            key, exclusive=True, blocking=False
        ) as entry_lock:
            if entry_lock is None:
                continue
            # Because publication writes boot files, then image, then manifest, a killed old builder
            # can leave a partial entry; under both global and keyed locks it is safe to retire.
            for suffix in ("qcow2", "json", *PROVISIONED_BOOT_FILES):
                entry = parts.get(suffix)
                if entry is not None and _unlink_unchanged_cache_entry(*entry):
                    removed += 1
    return removed


def try_prune_provisioned_cache(cache_key: str) -> tuple[bool, int]:
    """Run one nonblocking cache-janitor pass after an attempt releases it."""

    with provisioned_cache_lock(exclusive=True, blocking=False) as descriptor:
        if descriptor is None:
            return False, 0
        removed = prune_provisioned_cache(cache_key)
        if removed is None:
            return False, 0
        return True, removed


def ssh_command(
    key: Path,
    port: int,
    known_hosts: Path,
    command: str,
    *,
    check: bool = True,
    transport_retry_seconds: float = 0.0,
    clock: Clock | None = None,
) -> subprocess.CompletedProcess[str]:
    invocation = [
        "ssh",
        "-F",
        "/dev/null",
        "-q",
        "-i",
        str(key),
        "-p",
        str(port),
        *guest_host_key_options(known_hosts),
        "-o",
        "ConnectTimeout=5",
        # Disable ControlMaster/ControlPath so a user's ssh config cannot leave a background master
        # holding this fallback command's pipes open (the harness's `vm_transport.MultiplexedSsh`
        # uses its own explicit control path).
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "seedtest@127.0.0.1",
        command,
    ]
    timing = clock or SYSTEM_CLOCK
    started = timing.monotonic()
    retry_deadline = started + bounded_seconds(transport_retry_seconds, "standalone SSH retry")
    attempts = 0
    completed: subprocess.CompletedProcess[str] | None = None
    while True:
        attempts += 1
        try:
            completed = run(
                invocation, check=False, capture=True,
                # Written for a quiet machine; stretched by how
                # contended this one is. See scripts/host_pressure.py.
                timeout=bounded_seconds(dilated(SSH_COMMAND_TIMEOUT_SECONDS), "standalone guest command"),
            )
        except subprocess.TimeoutExpired:
            now = timing.monotonic()
            if now >= retry_deadline:
                raise
        else:
            now = timing.monotonic()
            if completed.returncode != 255 or now >= retry_deadline:
                break
        timing.sleep(
            bounded_seconds(min(SSH_TRANSPORT_RETRY_INTERVAL_SECONDS, retry_deadline - now), "standalone SSH recovery")
        )
    assert completed is not None
    if check and completed.returncode != 0:
        transport_detail = (
            f"\nSSH transport remained unavailable after {attempts} attempts "
            f"over {timing.monotonic() - started:.1f} seconds."
            if completed.returncode == 255 and attempts > 1
            else ""
        )
        raise RuntimeError(
            f"command failed with exit status {completed.returncode}: {invocation!r}\n"
            f"stdout:\n{completed.stdout or ''}\nstderr:\n{completed.stderr or ''}"
            f"{transport_detail}"
        )
    return completed


#: How often the wait looks at its guest: whether its look over SSH ended,
#: and (once a second, `boot_progress.READING_INTERVAL_SECONDS`) the guest.
SSH_READY_POLL_SECONDS = 0.2

#: Uncontended hang-guard budget for booting to SSH before `operation.event_seconds` dilation; speed
#: is not judged here, as `boot_progress` distinguishes host contention from an internal guest
#: stall.
SSH_READY_SECONDS = 180.0


#: QEMU 8.2 slirp user-net accepts the host TCP connection immediately and ARPs/SYNs the guest at 0,
#: 6, 18, 30, 42, 54, and 66 s before dropping it at 75.2 s; early probes only connect at those
#: instants.
FORWARDER_RETRY_SECONDS = 12.0

#: How often a fresh look starts beside the ones still open: a boot is found
#: within this long of its sshd answering.
SSH_LOOK_INTERVAL_SECONDS = 2.0

#: Cap concurrent open looks (`12 s / 2 s = 6`) so retries stay spaced by one interval regardless of
#: guest network delay and stay below sshd's default `MaxStartups` (10) drop threshold.
MAX_OPEN_LOOKS = -(-int(FORWARDER_RETRY_SECONDS) // int(SSH_LOOK_INTERVAL_SECONDS))

#: How much earlier than a whole interval a pass may still start a look: ten
#: passes of 0.2 s may add up to a hair under two seconds.
SSH_LOOK_SLACK_SECONDS = 0.01


class GuestNotReady(RuntimeError):
    """A guest's SSH never answered; the words say why, and `evidence` is what was kept."""

    def __init__(self, message: str, evidence: Path | None) -> None:
        super().__init__(message)
        self.evidence = evidence


def ssh_look(key: Path, port: int, known_hosts: Path) -> subprocess.Popen[str]:
    """Spawn one SSH `true` probe without `ConnectTimeout` (OpenSSH counts banner delay against
    `ConnectTimeout`, and loaded guests can take over 5 s; `wait_for_ssh` enforces the bound).
    Disables ControlMaster so a background master cannot hold the probe's pipe and `core.run`
    artifact lease open.
    """
    return subprocess.Popen(
        ["ssh", "-F", "/dev/null", "-q", "-i", str(key), "-p", str(port),
         *guest_host_key_options(known_hosts),
         "-o", "BatchMode=yes", "-o", "ControlMaster=no", "-o", "ControlPath=none",
         "seedtest@127.0.0.1", "true"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
        pass_fds=_active_vm_artifact_pass_fds(),
    )


def _end_look(look: subprocess.Popen[str]) -> str:
    """End a look if it still runs, reap it, and say how it ended; ending one twice changes nothing."""
    if look.poll() is None:
        look.kill()
        look.wait()
    error = ""
    stream = getattr(look, "stderr", None)
    if stream is not None and not stream.closed:
        error = stream.read() or ""
        stream.close()
    words = error.strip().splitlines()
    return words[-1] if words else f"exit status {look.returncode}"


def wait_for_ssh(
    process: subprocess.Popen[str], key: Path, port: int, known_hosts: Path, *, watch: BootWatch
) -> None:
    """Wait for guest SSH readiness by staggering `ssh_look` probes up to `MAX_OPEN_LOOKS` and
    monitoring `boot_progress` once a second. Fails early only when `boot_progress.judge` finds the
    guest stalled with no host contention, capturing hypervisor evidence while QEMU is still running
    and reaping all looks before exit.
    """
    budget = event_seconds(SSH_READY_SECONDS, "guest SSH readiness")
    look_bound = dilated(SSH_COMMAND_TIMEOUT_SECONDS)
    progress = BootProgress(process.pid, watch.console)
    judgement = progress.observe(time.monotonic())
    ended: OperationExpired | None = None
    looks: list[tuple[subprocess.Popen[str], float]] = []
    started, last_look = 0, "no look ended"
    try:
        with bounded_wait(MarginKind.TRANSPORT_READY, budget) as wait:
            while True:
                now = time.monotonic()
                # Every finished look's answer first: one that answered within
                # the last pass before the bound still counts.
                open_looks = []
                for look, began in looks:
                    if look.poll() == 0:
                        wait.matched = True
                        return
                    if look.returncode is not None:
                        last_look = _end_look(look)
                    elif now - began >= look_bound:
                        _end_look(look)
                        last_look = f"a look outlasted its {look_bound:g}-second bound"
                    else:
                        open_looks.append((look, began))
                looks = open_looks
                try:
                    check_operation("guest SSH readiness")
                except OperationExpired as error:
                    # The enclosing operation ran out: the wait is over, and
                    # its guest is still there to be read.
                    ended = error
                    break
                if wait.expired:
                    break
                if process.poll() is not None:
                    raise RuntimeError(f"QEMU exited early with {process.returncode}")
                if len(looks) < MAX_OPEN_LOOKS and (
                    not looks or now - looks[-1][1] >= SSH_LOOK_INTERVAL_SECONDS - SSH_LOOK_SLACK_SECONDS
                ):
                    looks.append((ssh_look(key, port, known_hosts), now))
                    started += 1
                judgement = progress.observe(now)
                if judgement.verdict == boot_progress.STALL:
                    break
                # A refused look ends at once, so looking often costs nothing,
                # while two seconds between looks cost every guest a second on
                # average after its sshd was already listening.
                time.sleep(SSH_READY_POLL_SECONDS)
        for look, _ in looks:
            _end_look(look)
        looks = []
        with suspend_operation():
            try:
                if judgement.verdict != boot_progress.STALL:
                    judgement = progress.read(time.monotonic())
                evidence, document = boot_progress.capture(process.pid, watch, progress, judgement)
            except Exception as error:
                # What could be kept never replaces why the wait failed.
                evidence, document = None, {"unwritten": f"the capture itself failed: {error!r}"}
    finally:
        for look, _ in looks:
            _end_look(look)
    # wall deadline: a booting guest offers no event before its sshd answers;
    # the stall verdict is the guest's own progress, read from the host, over
    # a window in which nothing read held it (`boot_progress.judge`).
    if judgement.verdict == boot_progress.STALL:
        raise GuestNotReady(
            f"{boot_progress.stall_cause(judgement, evidence, document)}; "
            f"{started} looks, the last ended: {last_look}",
            evidence,
        ) from ended
    bound = timeout_report("the wait for the guest's SSH", SSH_READY_SECONDS, budget)
    if ended is not None:
        bound = f"{bound}; it ended at {ended}"
    raise GuestNotReady(
        f"SSH did not become ready: {bound}; {started} looks, the last ended: {last_look}; "
        f"{boot_progress.unready_detail(judgement, evidence, document)}",
        evidence,
    ) from ended


def copy_guest_file(key: Path, port: int, known_hosts: Path, remote: str, destination: Path) -> None:

    with destination.open("xb") as output:
        completed = subprocess.run(
            ["ssh", "-F", "/dev/null", "-q", "-i", str(key), "-p", str(port),
             *guest_host_key_options(known_hosts),
             "-o", "ConnectTimeout=5", "-o", "ControlMaster=no", "-o", "ControlPath=none",
             "seedtest@127.0.0.1", f"sudo cat {remote}"],
            stdout=output, stderr=subprocess.PIPE, text=False,
            timeout=bounded_seconds(dilated(SSH_COMMAND_TIMEOUT_SECONDS), "guest file copy"),
            check=False,
        )
    require(
        completed.returncode == 0 and destination.stat().st_size > 0,
        f"the provisioned guest's {remote} could not be copied out "
        f"(exit {completed.returncode}): {completed.stderr.decode(errors='replace').strip()}",
        "inspect the retained serial log and rebuild the provisioned cache",
        f"ls -l {remote}",
    )


def _validate_provisioned_image(
    image: Path,
    manifest_path: Path,
    base: Path,
    base_name: str,
    cache_key: str,
    identity: dict[str, object],
    image_metadata: os.stat_result,
    manifest_metadata: os.stat_result,
    repair_image: Path,
    repair_manifest: Path,
    boot_files: dict[str, tuple[Path, os.stat_result]],
) -> tuple[str, str]:
    """Validate a sealed cache entry and return its image digest and command line; `boot_files` maps
    each `PROVISIONED_BOOT_FILES` suffix to its descriptor-backed path and stat metadata.
    """
    repair = (
        f"delete exactly {repair_image}, {repair_manifest} and the boot files "
        "beside them, then rerun make test-all"
    )
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise RuntimeError(
            "the provisioned VM cache manifest cannot be read: "
            f"{error}. Repair: {repair}. Verify: python3 -m json.tool {repair_manifest}"
        ) from error
    require(
        manifest.get("cache_key") == cache_key and manifest.get("identity") == identity,
        "the provisioned VM cache manifest does not match the exact requested environment",
        repair,
        f"python3 -m json.tool {repair_manifest}",
    )
    digest = sha256_file(image)
    require(
        manifest.get("provisioned_image_sha256") == digest,
        f"the provisioned VM cache checksum is {digest}, not the recorded value",
        repair,
        f"sha256sum {repair_image}",
    )
    boot = manifest.get("boot")
    require(
        isinstance(boot, dict)
        and isinstance(boot.get("command_line"), str)
        and set(boot_files) == set(PROVISIONED_BOOT_FILES),
        "the provisioned VM cache manifest records no direct boot",
        repair,
        f"python3 -m json.tool {repair_manifest}",
    )
    for suffix, (path, metadata) in boot_files.items():
        boot_digest = sha256_file(path)
        require(
            boot.get(f"{suffix}_sha256") == boot_digest,
            f"the provisioned VM cache's {suffix} checksum is {boot_digest}, not the recorded value",
            repair,
            f"sha256sum {repair_image.with_suffix('.' + suffix)}",
        )
        require(
            stat.S_IMODE(metadata.st_mode) == PROVISIONED_CACHE_MODE,
            "the provisioned VM cache is writable or readable by other accounts",
            f"chmod 0400 {repair_image.with_suffix('.' + suffix)}",
            f"stat -c %a {repair_image.with_suffix('.' + suffix)}",
        )
    # Run `qemu-img info` before `qemu-img check`: `info` reads only the image header, whereas
    # `check` opens the entire backing chain and misreports an unreachable base as corruption in
    # this image.
    described = run(
        ["qemu-img", "info", "--output=json", str(image)],
        check=False,
        capture=True,
    )
    require(
        described.returncode == 0,
        "qemu-img reports structural corruption in the provisioned VM cache",
        repair,
        f"qemu-img check -f qcow2 {repair_image}",
    )
    try:
        info = json.loads(described.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(
            "qemu-img returned malformed structural information for the provisioned "
            f"VM cache. Repair: {repair}. Verify: qemu-img info {repair_image}"
        ) from error
    named = info.get("backing-filename")
    backing = Path(str(info.get("full-backing-filename", named or "")))
    try:
        exact_backing = backing.samefile(base)
    except OSError:
        exact_backing = False
    require(
        named == base_name and exact_backing,
        f"the provisioned VM cache names its base {named!r}, not {base_name!r} beside it",
        repair,
        f"qemu-img info {repair_image}",
    )
    require(
        info.get("virtual-size") == 16 * 1024 * 1024 * 1024,
        "the provisioned VM cache has the wrong virtual size",
        repair,
        f"qemu-img info {repair_image}",
    )
    check = run(
        ["qemu-img", "check", "-q", "-f", "qcow2", str(image)],
        check=False,
        capture=True,
    )
    require(
        check.returncode == 0,
        "qemu-img reports structural corruption in the provisioned VM cache",
        repair,
        f"qemu-img check -f qcow2 {repair_image}",
    )
    require(
        stat.S_IMODE(image_metadata.st_mode) == PROVISIONED_CACHE_MODE
        and stat.S_IMODE(manifest_metadata.st_mode) == PROVISIONED_CACHE_MODE,
        "the provisioned VM cache is writable or readable by other accounts",
        f"chmod 0400 {repair_image} {repair_manifest}",
        f"stat -c %a {repair_image} {repair_manifest}",
    )
    return digest, boot["command_line"]


def validate_provisioned_image(
    image: Path,
    manifest_path: Path,
    base: Path,
    cache_key: str,
    identity: dict[str, object],
) -> None:
    boot_paths = {suffix: image.with_suffix("." + suffix) for suffix in PROVISIONED_BOOT_FILES}
    repair = (
        f"delete exactly {image}, {manifest_path} and the boot files beside "
        "them, then rerun make test-all"
    )
    require(
        image.is_file() and manifest_path.is_file() and base.is_file()
        and all(path.is_file() for path in boot_paths.values()),
        "the provisioned VM cache is incomplete",
        repair,
        f"test -f {image} && test -f {manifest_path} && test -f {base}",
    )
    exact_files: list[ExactCacheFile] = []
    references: ExactCacheReferences | None = None
    try:
        exact_image = ExactCacheFile(image, "provisioned VM cache image")
        exact_files.append(exact_image)
        exact_manifest = ExactCacheFile(
            manifest_path, "provisioned VM cache manifest"
        )
        exact_files.append(exact_manifest)
        exact_base = ExactCacheFile(base, "pinned VM backing image")
        exact_files.append(exact_base)
        exact_boot = {}
        for suffix, path in boot_paths.items():
            exact_boot[suffix] = ExactCacheFile(path, f"provisioned VM cache {suffix}")
            exact_files.append(exact_boot[suffix])
        references = ExactCacheReferences(
            {
                image.name: exact_image,
                manifest_path.name: exact_manifest,
                base.name: exact_base,
                **{exact.path.name: exact for exact in exact_boot.values()},
            }
        )
        _validate_provisioned_image(
            references.paths[image.name],
            references.paths[manifest_path.name],
            references.paths[base.name],
            base.name,
            cache_key,
            identity,
            os.fstat(exact_image.descriptor),
            os.fstat(exact_manifest.descriptor),
            image,
            manifest_path,
            {
                suffix: (references.paths[exact.path.name], os.fstat(exact.descriptor))
                for suffix, exact in exact_boot.items()
            },
        )
        for exact in exact_files:
            exact.assert_intact()
    finally:
        if references is not None:
            references.close()
        for exact in reversed(exact_files):
            exact.close()


def retain_failed_provisioning_journal(work: Path, key: Path, port: int, known_hosts: Path) -> None:
    """Collect the guest boot journal via bounded SSH before deleting its disposable image; an
    unreachable guest is recorded explicitly and never masks the original provisioning failure.
    """
    record = {}
    try:
        result = ssh_command(key, port, known_hosts,
                             'sudo journalctl -b --no-pager -o short-iso', check=False)
        atomic_file.write_text(work / 'failure-journal.log', result.stdout)
        atomic_file.write_text(work / 'failure-journal.stderr', result.stderr or '')
        record = {'exit_status': result.returncode, 'stdout_bytes': len(result.stdout.encode()),
                  'stderr_bytes': len((result.stderr or '').encode())}
    except (OSError, subprocess.SubprocessError) as error:
        record = {'error': str(error)}
    try:
        atomic_file.write_text(work / 'failure-evidence.json', json.dumps(record, indent=2) + '\n')
    except OSError as error:
        print(f'Provisioning failure evidence could not be retained: {error}', flush=True)


def wait_for_cache_provisioning(
    process: subprocess.Popen[str], key: Path, port: int, known_hosts: Path,
    *, clock: Clock | None = None,
    status: builder_status.BuilderStatus | None = None,
) -> None:
    """Wait for guest package installation while publishing store counters and deadline to `status`
    so blocked host gates can distinguish active multi-hundred-MB downloads over user-mode
    networking from a stalled builder.
    """

    timing = clock or SYSTEM_CLOCK
    # No operation is open here and only the guest's markers end the wait: one
    # build's figure made generous catches a stalled build, not a slow one.
    budget = cache_provisioning_budget()
    deadline = timing.monotonic() + budget
    if status is not None:
        status.enter(
            builder_status.Phase.INSTALLING_PACKAGES,
            deadline_seconds=budget,
        )
    while timing.monotonic() < deadline:
        if process.poll() is not None:
            if status is not None:
                status.fail(builder_status.Failure.GUEST_EXITED_EARLY)
            raise RuntimeError(
                f"cache provisioning QEMU exited early with {process.returncode}"
            )
        try:
            observed = ssh_command(
                key, port, known_hosts,
                f"if test -f {CACHE_READY_MARKER}; then printf ready; "
                f"elif test -f {CACHE_FAILURE_MARKER}; then printf 'failed:'; "
                f"cat {CACHE_FAILURE_MARKER}; else printf pending; fi",
                check=False,
            )
        except subprocess.TimeoutExpired:
            # A busy boot can outlast one SSH probe. This is not a successful
            # readiness result; keep checking the guest and existing deadline.
            pass
        else:
            provisioning_state = observed.stdout.strip()
            if observed.returncode == 0 and provisioning_state == "ready":
                if status is not None:
                    status.observe()
                return
            if observed.returncode == 0 and provisioning_state.startswith("failed:"):
                exit_status = provisioning_state.removeprefix("failed:").strip()
                if status is not None:
                    status.fail(builder_status.Failure.GUEST_REPORTED_FAILURE)
                raise RuntimeError(
                    "guest cache provisioning failed"
                    + (f" with exit status {exit_status}" if exit_status else "")
                )
        if status is not None:
            status.observe()
        timing.sleep(min(2, max(0, deadline - timing.monotonic())))
    if status is not None:
        status.fail(builder_status.Failure.PROVISIONING_TIMEOUT)
    raise RuntimeError(
        timeout_report("the guest's package installation for the shared image",
                       CACHE_PROVISIONING_SECONDS, budget)
    )


def cache_provisioning_budget() -> float:
    """What a build of the shared image allows its guest's package
    installation, and a waiter for the image allows it: one build's figure
    made generous, as every wait whose running out fails is."""
    return dilated(CACHE_PROVISIONING_SECONDS)


@cancellation_boundary
def build_provisioned_image(image: Path, manifest_path: Path, base: Path, key: Path, public_key: str, host_key: GuestHostKey, cache_key: str, identity: dict[str, object], port: int, slot_lease: VmSlotLease) -> None:
    ARTIFACTS.mkdir(parents=True, exist_ok=True)
    CACHE.mkdir(parents=True, exist_ok=True)
    build = uuid.uuid4()
    work = ARTIFACTS / f"cache-build-{build}"
    work.mkdir(mode=0o700)
    work.chmod(0o700)
    user_data = work / "user-data"
    meta_data = work / "meta-data"
    seed = work / "seed.img"
    # Stage `partial` directly in `CACHE` rather than `work` so atomic rename to publish cannot fail
    # with EXDEV across filesystems (Mutator worktrees bind-mount `CACHE` from the main checkout's
    # device).
    partial = CACHE / f".provisioned-{build}.partial.qcow2"
    serial_path = work / "serial.log"
    known_hosts = work / "known_hosts"
    store_config = provisioning_store_config(work / "package-store.log")
    boot_partials: dict[str, Path] = {}
    process: subprocess.Popen[str] | None = None
    # The guest's QMP socket, which a boot that never answers is read through.
    # A socket's path is limited to 107 bytes and the build directory's is not.
    control: Path | None = None
    guest_reachable = False
    # Publish `BuilderStatus` into `CACHE` (the only dir waiting gates share, since worktree
    # serial/store logs are private) before creating any resources requiring cleanup.
    status = builder_status.BuilderStatus(
        cache_key, store_log=store_config.log, cache=CACHE
    )
    serial = serial_path.open("w", encoding="utf-8")  # atomic-write: exempt a live log, appended to as it runs

    def report_store() -> None:
        summary = selected_guest_recipe().package_store.summarize_log(store_config.log)
        if summary is not None:
            print(summary, flush=True)

    try:
        control = Path(tempfile.mkdtemp(prefix="seeddesk-vm-control-", dir="/tmp"))
        # The seed carries the guests' host key: it and its user data lie in
        # a build directory only this account may enter.
        atomic_file.write_text(user_data, provisioning_cloud_config(public_key, cache_key, host_key),
                               encoding="utf-8", permissions=0o600)
        write_guest_known_hosts(known_hosts, host_key.public)
        atomic_file.write_text(meta_data, f"instance-id: seeddesk-cache-{cache_key}\nlocal-hostname: seeddesk-cache\n", encoding="utf-8")
        run(["cloud-localds", str(seed), str(user_data), str(meta_data)])
        # Use relative `base.name` for `-b`: qcow2 resolves relative backing paths against the
        # image's directory, whereas an absolute path would hardcode the builder worktree's mount
        # path and break runs from other or deleted worktrees.
        create_private_file(partial)
        run(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", base.name, str(partial)])
        run(["qemu-img", "resize", "-q", str(partial), GUEST_DISK_SIZE])
        if not selected_guest_recipe().package_store.prepare_store(store_config):
            print(
                "The provisioning package store cannot be written; this build "
                "answers the guest from whatever the store already holds and "
                "retains nothing new.",
                flush=True,
            )
        command = [
            "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-machine", "q35,accel=kvm",
            "-m", "3072", "-smp", "2", "-no-reboot", "-display", "none", "-vga", "none",
            "-drive", f"file={partial},if=virtio,format=qcow2",
            "-drive", f"file={seed},if=virtio,format=raw,readonly=on",
            "-netdev", provisioning_netdev(port, store_config), "-device", "virtio-net-pci,netdev=net0",
            "-serial", "stdio", "-qmp", f"unix:{control / 'qmp.sock'},server=on,wait=off",
        ]
        if getattr(selected_guest_recipe(), "provisioning_reboots", False):
            command.remove("-no-reboot")
        parent_pid = os.getpid()
        with current_cancellation().defer():
            process = subprocess.Popen(
                command,
                text=True,
                stdout=serial,
                stderr=subprocess.STDOUT,
                preexec_fn=lambda: arm_parent_death_signal(parent_pid),
                pass_fds=slot_lease.pass_fds,
            )
        current_cancellation().checkpoint()
        require_background_work_process_priority(process.pid)
        status.enter(builder_status.Phase.BOOTING_GUEST)
        wait_for_ssh(process, key, port, known_hosts,
                     watch=BootWatch(console=serial_path, evidence=work, qmp=control / "qmp.sock"))
        guest_reachable = True
        wait_for_cache_provisioning(process, key, port, known_hosts, status=status)
        status.enter(builder_status.Phase.SEALING)
        report_store()
        root_blocks = int(ssh_command(key, port, known_hosts, "df --output=size / | tail -n 1").stdout.strip())
        require(
            root_blocks >= 10 * 1024 * 1024,
            f"provisioned guest root filesystem has only {root_blocks} KiB",
            f"preserve the exact growpart configuration for the {GUEST_DISK_SIZE} cache image",
            "df -h /",
        )
        marker = ssh_command(key, port, known_hosts, f"cat {CACHE_MARKER}").stdout.strip()
        require(marker == cache_key, "the provisioned guest wrote the wrong cache identity", f"inspect {user_data}", f"cat {CACHE_MARKER}")
        command_line = direct_boot_command_line(
            ssh_command(key, port, known_hosts, "cat /proc/cmdline").stdout
        )
        boot_digests = {}
        for suffix, remote in selected_guest_recipe().boot_files:
            boot_partials[suffix] = CACHE / f".provisioned-{build}.partial.{suffix}"
            copy_guest_file(key, port, known_hosts, remote, boot_partials[suffix])
            boot_digests[f"{suffix}_sha256"] = sha256_file(boot_partials[suffix])
        ssh_command(key, port, known_hosts, "sudo sync; sudo poweroff", check=False)
        # The image build opens no operation, and a guest that never powers off gives no other event: a stall
        # budget, and its expiry says so.
        try:
            process.wait(timeout=dilated(60))
        except subprocess.TimeoutExpired as stalled:
            raise RuntimeError(timeout_report("the provisioning guest's poweroff", 60, dilated(60))) from stalled
        require(process.returncode == 0, f"cache provisioning QEMU exited with {process.returncode}", "inspect the retained serial log", f"cat {serial_path}")
        serial.close()
        run(["qemu-img", "check", "-q", "-f", "qcow2", str(partial)])
        digest = sha256_file(partial)
        # The boot files first, then the image, then the manifest: whatever
        # a killed build leaves behind is an incomplete entry, never a
        # manifest naming files that are not there.
        for suffix, boot_partial in boot_partials.items():
            boot_partial.chmod(PROVISIONED_CACHE_MODE)
            boot_partial.replace(image.with_suffix("." + suffix))
        partial.chmod(PROVISIONED_CACHE_MODE)
        partial.replace(image)
        manifest = {
            "cache_key": cache_key,
            "identity": identity,
            "provisioned_image_sha256": digest,
            "boot": {"command_line": command_line, **boot_digests},
        }
        manifest_partial = CACHE / f".{manifest_path.name}.{uuid.uuid4()}.partial"
        atomic_file.write_text(manifest_partial, json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        manifest_partial.chmod(PROVISIONED_CACHE_MODE)
        manifest_partial.replace(manifest_path)
        status.finish()
        shutil.rmtree(work)
    except BaseException as error:
        with current_cancellation().defer():
            status.fail(builder_status.Failure.BUILDER_ERROR)
            if process is not None and process.poll() is None:
                if guest_reachable and not isinstance(error, (KeyboardInterrupt, SystemExit)):
                    retain_failed_provisioning_journal(work, key, port, known_hosts)
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
            if not serial.closed:
                serial.close()
            # The half-built image is not evidence, it is a multi-gigabyte file in
            # a directory every later run reads. The rest of the build stays.
            partial.unlink(missing_ok=True)
            for boot_partial in boot_partials.values():
                boot_partial.unlink(missing_ok=True)
            report_store()
        if isinstance(error, (KeyboardInterrupt, SystemExit)):
            raise
        raise RuntimeError(f"provisioned VM cache creation failed: {error}. Build evidence retained at {work}") from error
    finally:
        if control is not None:
            shutil.rmtree(control, ignore_errors=True)


def prepare_base_image(key: Path, public_key: str, host_key: GuestHostKey) -> Path:
    """Return the selected recipe's base disk (downloaded once, or installed via an installer guest
    under the caller's exclusive provisioned-cache lock and reused while its sealed inputs hash
    matches).
    """
    recipe = selected_guest_recipe()
    builder = base_image_builder(recipe)
    if builder is None:
        return cached_image()
    image = CACHE / recipe.base_image_name
    if os.path.lexists(image) and built_base_manifest(recipe, image) is not None:
        return image
    ARTIFACTS.mkdir(parents=True, exist_ok=True)
    work = ARTIFACTS / f"base-build-{uuid.uuid4()}"
    work.mkdir(mode=0o700)
    print(
        f"The {recipe.name} guest's base disk is missing; installing it once from its pinned "
        "installation medium and packages. This boots one installer guest.",
        flush=True,
    )
    installer = builder.base_installer(work)
    # Every class may be waiting for this disk, as for the image built on it.
    with admitted_guest(every_class_waits_for_this=True), admitted_vm_slot() as slot:
        build_base_image(image, installer, recipe.base_inputs_sha256, key, public_key, host_key,
                         slot_port(slot.index), slot, work)
    print("Base disk installed and sealed.", flush=True)
    return image


@cancellation_boundary
def build_base_image(image: Path, installer, inputs_sha256: str, key: Path, public_key: str,
                     host_key: GuestHostKey, port: int, slot_lease: VmSlotLease, work: Path) -> None:
    """Boot `installer` onto an empty disk and seal it. The manifest is removed before sealing and
    replaced last so an interrupted build leaves an unrecorded disk that the next build replaces and
    no overlay can match.
    """
    manifest_path = image.with_suffix(".json")
    build = uuid.uuid4()
    user_data = work / "user-data"
    meta_data = work / "meta-data"
    seed = work / "seed.img"
    serial_path = work / "serial.log"
    known_hosts = work / "known_hosts"
    # Sealed in the cache directory: publishing is a rename, which cannot
    # cross the file systems a worktree's artifacts and the shared cache are on.
    partial = CACHE / f".base-{build}.partial.qcow2"
    installed = work / "installed.qcow2"
    process: subprocess.Popen[str] | None = None
    control: Path | None = None
    guest_reachable = False
    status = builder_status.BuilderStatus(inputs_sha256, store_log=installer.store_log, cache=CACHE)
    serial = serial_path.open("w", encoding="utf-8")  # atomic-write: exempt a live log, appended to as it runs
    try:
        control = Path(tempfile.mkdtemp(prefix="seeddesk-vm-control-", dir="/tmp"))
        atomic_file.write_text(user_data, installer.user_data(public_key, host_key),
                               encoding="utf-8", permissions=0o600)
        write_guest_known_hosts(known_hosts, host_key.public)
        atomic_file.write_text(meta_data, f"instance-id: seeddesk-base-{inputs_sha256}\nlocal-hostname: seeddesk-base\n", encoding="utf-8")
        run(["cloud-localds", str(seed), str(user_data), str(meta_data)])
        run(["qemu-img", "create", "-q", "-f", "qcow2", str(installed), installer.disk_size])
        command = [
            "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-machine", "q35,accel=kvm",
            "-m", "3072", "-smp", "2", "-no-reboot", "-display", "none", "-vga", "none",
            "-kernel", str(installer.kernel), "-initrd", str(installer.initrd),
            "-append", installer.command_line,
            "-drive", f"file={installed},if=virtio,format=qcow2",
            "-drive", f"file={seed},if=virtio,format=raw,readonly=on",
            "-drive", f"file={installer.medium},media=cdrom,readonly=on",
            "-netdev", installer.netdev(port), "-device", "virtio-net-pci,netdev=net0",
            "-serial", "stdio", "-qmp", f"unix:{control / 'qmp.sock'},server=on,wait=off",
        ]
        parent_pid = os.getpid()
        with current_cancellation().defer():
            process = subprocess.Popen(
                command,
                text=True,
                stdout=serial,
                stderr=subprocess.STDOUT,
                preexec_fn=lambda: arm_parent_death_signal(parent_pid),
                pass_fds=slot_lease.pass_fds,
            )
        current_cancellation().checkpoint()
        require_background_work_process_priority(process.pid)
        status.enter(builder_status.Phase.BOOTING_GUEST)
        wait_for_ssh(process, key, port, known_hosts,
                     watch=BootWatch(console=serial_path, evidence=work, qmp=control / "qmp.sock"))
        guest_reachable = True
        wait_for_cache_provisioning(process, key, port, known_hosts, status=status)
        status.enter(builder_status.Phase.SEALING)
        ssh_command(key, port, known_hosts, "sudo sync; sudo poweroff", check=False)
        # The build opens no operation, and a guest that never powers off
        # gives no other event: a stall budget, and its expiry says so.
        try:
            process.wait(timeout=dilated(60))
        except subprocess.TimeoutExpired as stalled:
            raise RuntimeError(timeout_report("the installer guest's poweroff", 60, dilated(60))) from stalled
        require(process.returncode == 0, f"the base disk installer QEMU exited with {process.returncode}",
                "inspect the retained serial log", f"cat {serial_path}")
        serial.close()
        run(["qemu-img", "check", "-q", "-f", "qcow2", str(installed)])
        # Clusters the installation wrote and freed are not copied.
        run(["qemu-img", "convert", "-q", "-c", "-f", "qcow2", "-O", "qcow2", str(installed), str(partial)])
        digest = sha256_file(partial)
        manifest_path.unlink(missing_ok=True)
        partial.chmod(PROVISIONED_CACHE_MODE)
        partial.replace(image)
        record = {"schema": BUILT_BASE_SCHEMA, "inputs_sha256": inputs_sha256,
                  "base_image_sha256": digest, "packages": list(installer.packages)}
        manifest_partial = CACHE / f".{manifest_path.name}.{uuid.uuid4()}.partial"
        atomic_file.write_text(manifest_partial, json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        manifest_partial.chmod(PROVISIONED_CACHE_MODE)
        manifest_partial.replace(manifest_path)
        status.finish()
        # Only a rebuild needs the medium again, and it fetches it by its pin.
        installer.medium.unlink(missing_ok=True)
        shutil.rmtree(work)
    except BaseException as error:
        with current_cancellation().defer():
            status.fail(builder_status.Failure.BUILDER_ERROR)
            if process is not None and process.poll() is None:
                if guest_reachable and not isinstance(error, (KeyboardInterrupt, SystemExit)):
                    retain_failed_provisioning_journal(work, key, port, known_hosts)
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
            if not serial.closed:
                serial.close()
            # Disks are not evidence; the serial log, journal and seed stay.
            partial.unlink(missing_ok=True)
            installed.unlink(missing_ok=True)
            for name in ("kernel", "initrd"):
                getattr(installer, name).unlink(missing_ok=True)
        if isinstance(error, (KeyboardInterrupt, SystemExit)):
            raise
        raise RuntimeError(f"installing the base disk failed: {error}. Build evidence retained at {work}") from error
    finally:
        if control is not None:
            shutil.rmtree(control, ignore_errors=True)


class ProvisionedImageLease:
    """One layer's descriptor-backed view of an attempt's validated files."""

    def __init__(self, session: ProvisionedImageSession, mode: str):
        self.session = session
        self.mode = mode
        self.references: ExactCacheReferences | None = None
        session.assert_reusable(mode)
        self.references = ExactCacheReferences(
            {
                session.image.path.name: session.image,
                session.base.path.name: session.base,
                session.key.path.name: session.key,
                **{exact.path.name: exact for exact in session.boot.values()},
            }
        )
        self.provisioned = self.references.paths[session.image.path.name]
        self.base = self.references.paths[session.base.path.name]
        self.key = self.references.paths[session.key.path.name]
        self.direct_boot = DirectBoot(
            kernel=self.references.paths[session.boot["vmlinuz"].path.name],
            initrd=self.references.paths[session.boot["initrd"].path.name],
            command_line=session.command_line,
        )
        self.cache_key = session.cache_key
        #: The guests' pinned host key, which this layer's known-hosts file names.
        self.host_public_key = session.host_public_key
        self.original_image = session.image.path

    def assert_intact(self) -> None:
        self.session.assert_reusable(self.mode)

    def close(self) -> None:
        if self.references is not None:
            self.references.close()
            self.references = None


class ProvisionedImageSession:
    """Validate the provisioned cache and hold attempt-long fd-backed locks on the sealed pair.
    Forked workers inherit these open descriptors (unforgeable capability, not an env flag or
    receipt), while unrelated cache builds cannot delay the attempt.
    """

    def __init__(self, modes: tuple[str, ...], *, cache_only: bool = False):
        require(
            bool(modes)
            and len(modes) == len(set(modes))
            and all(mode in REQUIRED_VM_APPLICATIONS for mode in modes),
            "the VM validation attempt has an invalid mode set",
            "declare each VM mode exactly once in this gate invocation",
            "inspect the root gate's VM mode arguments",
        )
        self.modes = modes
        self.cache_only = cache_only
        self.owner_pid = os.getpid()
        self.closed = False
        self.lock_context = None
        self.lock_descriptor = -1
        self.lock_path: Path | None = None
        self.locked_cache_key: str | None = None
        self.files: list[ExactCacheFile] = []
        self.boot: dict[str, ExactCacheFile] = {}
        self.command_line = ""
        self.host_public_key = ""
        self.relocatable_files: dict[
            ExactCacheFile, tuple[FileIdentity, str]
        ] = {}
        self.validated_cache_key: str | None = None

        try:
            # Complete pairs take only the keyed read lock; missing or transitional state falls back
            # to the global builder, which rechecks after older builders/readers finish instead of
            # mistaking in-flight publication for corruption.
            if not self._try_acquire_complete_cache():
                if cache_only:
                    raise RuntimeError("the standalone diagnostic requires a complete provisioned OS cache; no cache builder was started")
                # Maintain lock order: global cache lock -> keyed cache lock -> VM slot. Acquire the
                # keyed shared lock before releasing the global lock so an older global-only janitor
                # cannot prune the newly sealed pair.
                with provisioned_cache_lock(exclusive=True):
                    key_path, public_key = ensure_ssh_key()
                    host_key = ensure_guest_host_key()
                    base_path = prepare_base_image(key_path, public_key, host_key)
                    cache_key, identity = cache_identity(public_key, host_key.public)
                    image_path = CACHE / f"provisioned-{cache_key}.qcow2"
                    manifest_path = CACHE / f"provisioned-{cache_key}.json"
                    image_present = os.path.lexists(image_path)
                    manifest_present = os.path.lexists(manifest_path)
                    boot_present = all(
                        os.path.lexists(path)
                        for path in provisioned_boot_paths(cache_key).values()
                    )
                    require(
                        image_present == manifest_present
                        and (boot_present or not manifest_present),
                        "the provisioned VM cache is incomplete",
                        f"delete exactly {image_path}, {manifest_path} and the boot files "
                        "beside them, then rerun make test-all",
                        f"test -f {image_path} && test -f {manifest_path}",
                    )
                    if not image_present:
                        with provisioned_cache_entry_lock(
                            cache_key, exclusive=True
                        ):
                            print(
                                "Provisioned VM cache is missing; building it once. "
                                "Installing the guest's packages may take tens of minutes.",
                                flush=True,
                            )
                            # Every class may be waiting for this image.
                            with admitted_guest(every_class_waits_for_this=True), \
                                    admitted_vm_slot() as slot:
                                build_provisioned_image(
                                    image_path,
                                    manifest_path,
                                    base_path,
                                    key_path,
                                    public_key,
                                    host_key,
                                    cache_key,
                                    identity,
                                    slot_port(slot.index),
                                    slot,
                                )
                            print(
                                "Provisioned VM cache created and sealed.",
                                flush=True,
                            )
                    require(
                        image_path.exists() and manifest_path.exists(),
                        "the provisioned VM cache is incomplete",
                        f"delete exactly {image_path} and {manifest_path}, then rerun make test-all",
                        f"test -f {image_path} && test -f {manifest_path}",
                    )
                    self._acquire_shared_lock(cache_key)

            key_path = CACHE / SSH_KEY_NAME
            public_key_path = key_path.with_suffix(".pub")
            self.key = self._open(key_path, "provisioned VM SSH private key")
            self.public_key = self._open(
                public_key_path, "provisioned VM SSH public key"
            )
            public_key = validated_ssh_public_key(self.key, self.public_key)
            self.host_public_key = ensure_guest_host_key(create=False).public
            cache_key, identity = cache_identity(public_key, self.host_public_key)
            require(
                cache_key == self.locked_cache_key,
                "the provisioned VM cache identity changed while its session was established",
                "let the current cache operation finish, then retry the gate",
                "inspect the provisioned-cache validation session",
            )
            recipe = selected_guest_recipe()
            base_path = CACHE / recipe.base_image_name
            image_path = CACHE / f"provisioned-{cache_key}.qcow2"
            manifest_path = CACHE / f"provisioned-{cache_key}.json"
            boot_paths = provisioned_boot_paths(cache_key)
            require(
                base_path.exists() and image_path.exists() and manifest_path.exists()
                and all(path.exists() for path in boot_paths.values()),
                "the provisioned VM cache changed before validation could start",
                "let the current cache operation finish, then retry the gate",
                f"test -f {base_path} && test -f {image_path} && test -f {manifest_path}",
            )
            self.base = self._open(base_path, "pinned VM backing image")
            self.image = self._open(image_path, "provisioned VM cache image")
            self.manifest = self._open(
                manifest_path, "provisioned VM cache manifest"
            )
            self.boot = {
                suffix: self._open(path, f"provisioned VM cache {suffix}")
                for suffix, path in boot_paths.items()
            }
            self.cache_key = cache_key
            # Make the identity independent of any mutable caller object.
            self.identity = json.loads(
                json.dumps(identity, separators=(",", ":"), sort_keys=True)
            )
            references = ExactCacheReferences(
                {
                    self.image.path.name: self.image,
                    self.manifest.path.name: self.manifest,
                    self.base.path.name: self.base,
                    **{exact.path.name: exact for exact in self.boot.values()},
                }
            )
            try:
                digest = sha256_file(references.paths[self.base.path.name])
                expected = expected_base_sha256(recipe, self.base.path)
                require(
                    digest == expected,
                    f"VM base disk checksum is {digest}, expected {expected}",
                    f"delete {self.base.path} and allow the exact base disk to download or install again",
                    f"sha256sum {self.base.path}",
                )
                image_digest, self.command_line = _validate_provisioned_image(
                    references.paths[self.image.path.name],
                    references.paths[self.manifest.path.name],
                    references.paths[self.base.path.name],
                    self.base.path.name,
                    self.cache_key,
                    self.identity,
                    os.fstat(self.image.descriptor),
                    os.fstat(self.manifest.descriptor),
                    self.image.path,
                    self.manifest.path,
                    {
                        suffix: (references.paths[exact.path.name], os.fstat(exact.descriptor))
                        for suffix, exact in self.boot.items()
                    },
                )
                manifest_digest = sha256_file(
                    references.paths[self.manifest.path.name]
                )
                boot_digests = {
                    exact: sha256_file(references.paths[exact.path.name])
                    for exact in self.boot.values()
                }
            finally:
                references.close()
            # Older global-lock-only harnesses may rename, touch, or unlink files while a keyed
            # session holds open fds for QEMU; pathname churn is harmless, but preserve validated
            # digests and rehash on fd metadata changes to reject in-place mutation.
            self.relocatable_files = {
                self.image: (self.image.identity, image_digest),
                self.manifest: (self.manifest.identity, manifest_digest),
                **{exact: (exact.identity, digest) for exact, digest in boot_digests.items()},
            }
            self._assert_files_intact()
            self.validated_cache_key = self.cache_key
            print(
                f"Using verified provisioned VM cache {self.cache_key[:12]} for this attempt.",
                flush=True,
            )
        except Exception:
            self.close()
            raise

    def _acquire_shared_lock(self, cache_key: str) -> None:
        lock_context = provisioned_cache_entry_lock(cache_key, exclusive=False)
        lock_descriptor = lock_context.__enter__()
        assert lock_descriptor is not None
        self.lock_context = lock_context
        self.lock_descriptor = lock_descriptor
        self.lock_path = CACHE / f"provisioned-{cache_key}.lock"
        self.locked_cache_key = cache_key

    def _release_shared_lock(self) -> None:
        if self.lock_context is not None:
            self.lock_context.__exit__(None, None, None)
            self.lock_context = None
        self.lock_descriptor = -1
        self.lock_path = None
        self.locked_cache_key = None

    def _try_acquire_complete_cache(self) -> bool:
        """Take the keyed fast path without waiting for unrelated builders."""

        key_path = CACHE / SSH_KEY_NAME
        public_key_path = key_path.with_suffix(".pub")
        key_present = os.path.lexists(key_path)
        public_key_present = os.path.lexists(public_key_path)
        if not key_present or not public_key_present:
            return False
        try:
            _, public_key = ensure_ssh_key(create=False)
        except Exception:
            # An older builder may have made both names visible just before it
            # finished writing them. The global path below waits and repeats
            # the validation, where persistent damage is reported normally.
            return False
        host_key = CACHE / GUEST_HOST_KEY_NAME
        if not os.path.lexists(host_key) or not os.path.lexists(host_key.with_suffix(".pub")):
            return False
        try:
            host_public_key = ensure_guest_host_key(create=False).public
        except Exception:
            return False
        cache_key, _ = cache_identity(public_key, host_public_key)
        image_path = CACHE / f"provisioned-{cache_key}.qcow2"
        manifest_path = CACHE / f"provisioned-{cache_key}.json"
        self._acquire_shared_lock(cache_key)
        complete = (
            os.path.lexists(CACHE / selected_guest_recipe().base_image_name)
            and os.path.lexists(image_path)
            and os.path.lexists(manifest_path)
            and all(os.path.lexists(path) for path in provisioned_boot_paths(cache_key).values())
        )
        if complete:
            return True
        self._release_shared_lock()
        return False

    def _open(self, path: Path, description: str) -> ExactCacheFile:
        exact = ExactCacheFile(path, description)
        self.files.append(exact)
        return exact

    def _assert_files_intact(self) -> None:
        for exact in self.files:
            relocatable = self.relocatable_files.get(exact)
            if relocatable is None:
                exact.assert_intact()
                continue
            accepted_identity, accepted_digest = relocatable
            try:
                current_identity = FileIdentity.from_stat(
                    os.fstat(exact.descriptor)
                )
            except OSError as error:
                raise RuntimeError(
                    f"the validated {exact.description} is no longer available: {error}"
                ) from error
            require(
                stat.S_ISREG(current_identity.mode)
                and current_identity.uid == os.geteuid()
                and stat.S_IMODE(current_identity.mode) == PROVISIONED_CACHE_MODE,
                f"the validated {exact.description} was modified",
                "stop every guest using this cache entry and rebuild it",
                f"stat {shlex.quote(exact.descriptor_target())}",
            )
            if current_identity == accepted_identity:
                continue
            digest = sha256_file(Path(exact.descriptor_target()))
            require(
                digest == accepted_digest,
                f"the validated {exact.description} was modified",
                "stop every guest using this cache entry and rebuild it",
                f"sha256sum {shlex.quote(exact.descriptor_target())}",
            )
            self.relocatable_files[exact] = (
                current_identity,
                accepted_digest,
            )

    def assert_reusable(self, mode: str) -> None:
        require(
            not self.closed and self.lock_descriptor >= 0,
            "the provisioned-image validation session was lost",
            "start a new VM gate attempt so the cache is validated again",
            "inspect the validation-attempt process",
        )
        require(
            mode in self.modes,
            f"the {mode} VM layer does not belong to this validation attempt",
            "pass only this gate route's declared modes to its attempt",
            "inspect the root gate's VM mode arguments",
        )
        if os.getpid() != self.owner_pid:
            require(
                os.getppid() == self.owner_pid,
                "the provisioned-image validation session holder died",
                "start a new VM gate attempt so the cache is validated again",
                "inspect the validation-attempt process",
            )
        try:
            lock_metadata = os.fstat(self.lock_descriptor)
            assert self.lock_path is not None
            lock_path_metadata = os.stat(self.lock_path, follow_symlinks=False)
        except OSError as error:
            raise RuntimeError(
                f"the provisioned-image validation session lock was lost: {error}"
            ) from error
        require(
            stat.S_ISREG(lock_metadata.st_mode)
            and stat.S_ISREG(lock_path_metadata.st_mode)
            and (lock_metadata.st_dev, lock_metadata.st_ino)
            == (lock_path_metadata.st_dev, lock_path_metadata.st_ino),
            "the provisioned-image validation session lock path was replaced",
            "start a new VM gate attempt so the cache is validated again",
            f"stat {self.lock_path}",
        )
        self._assert_files_intact()

    def lease(self, mode: str) -> ProvisionedImageLease:
        return ProvisionedImageLease(self, mode)

    def close(self) -> None:
        if self.closed:
            return
        self.closed = True
        cache_key = self.validated_cache_key
        for exact in reversed(self.files):
            exact.close()
        self.files.clear()
        self.relocatable_files.clear()
        self._release_shared_lock()
        if cache_key is None or self.cache_only:
            return
        try:
            acquired, removed = try_prune_provisioned_cache(cache_key)
            if acquired and removed:
                print(
                    f"Provisioned VM cache janitor retired {removed} superseded files.",
                    flush=True,
                )
        except Exception as error:
            # Cache reclamation is an optimization after the attempt has
            # already reached its verdict. A hostile entry or I/O failure is
            # reported, but can never turn a passing VM layer into a failure.
            print(
                f"Provisioned VM cache janitor skipped cleanup: {error}",
                file=sys.stderr,
            )


def fake_provider_settings_command(project_root: str) -> str:
    """Explicitly opt a conversation fixture into its fake providers."""
    directory = shlex.quote(project_root + "/.git/seeddesk")
    path = shlex.quote(project_root + "/.git/seeddesk/mutator-settings.json")
    contents = shlex.quote(json.dumps({
        "schema": 1,
        "read_only_mounts": [],
        "enabled_providers": ["codex", "claude"],
    }))
    return (
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(directory, owner="seedtest:seedtest")) + "; "
        f"printf '%s' {contents} | sudo runuser -u seedtest -- tee {path} >/dev/null; "
        f"sudo chmod 0600 {path}; "
    )
