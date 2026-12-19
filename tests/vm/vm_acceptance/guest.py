from __future__ import annotations

from . import account_locations as locations

import argparse
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from host_pressure import dilated, timeout_report
from vm_transport import InputStateFollower
from vm_transport import JsonStateObserver
from vm_transport import JournalFollower
from vm_transport import GuestCommandExpired
from vm_transport import MultiplexedSsh
from vm_transport import QmpSession
from vm_transport import TransportMetrics
import hashlib
import runtime_assets
import json
import os
import shlex
import shutil
import subprocess
import tempfile
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .emulator_devices import EmulatorDeviceOwner

from .configuration import (
    CACHE,
    CACHE_MARKER,
    write_guest_known_hosts,
    GUEST_DISK_SIZE,
    HOST_DESKTOP_ACTIVE_COMMAND,
    HOST_DESKTOP_LOG,
    HOST_DESKTOP_SERVICE,
    HOST_DESKTOP_TTY,
    MUTATOR_PERFORMANCE_INTERVAL_SECONDS,
    READ_ONLY_TRANSPORT_RETRY_SECONDS,
    ROOT,
    SCREENDUMP_READY_SECONDS,
    SYSTEM_CLOCK,
)
from .causal_trace import (
    ActionKind,
    ActionOutcome,
    FixedCallSites,
    action_boundary,
    next_frame_identity,
)
from .core import (
    arm_parent_death_signal,
    create_private_file,
    require,
    require_background_work_process_priority,
    run,
)
from .light_observer import guest_control_span
from .margins import MarginKind, bounded_wait
from .scenario_transport import check_transport, check_hmp, check_qmp
from .operation import (
    Deadline, ObservationAuthority, OperationExpired, bounded_seconds, check_observations, check_operation,
    current_deadline, event_seconds, operation_caller, operation_ended,
    operation_scope, operation_step,
)
from .observation_epoch import ObservationEpoch
from .snapshot_state import probe as snapshot_probe
from .repetition import jitter_pause
from .overlay_placement import capacity_pass_fds, place_overlay, typical_overlay_bytes
from .staging_placement import pass_fds as staging_pass_fds, place as place_staging

from .guest_recipes import selected_guest_recipe
from .guest_time import register_guest_pid, unregister_guest_pid
from .failure_runtime_facts import publication_state_command, renderer_journal_command
from .boot_progress import BootWatch
from .provisioning import (
    ARTIFACT_SHARE_TAG,
    GUEST_OUTPUT,
    OUTPUT_SHARE_TAG,
    ProvisionedImageLease,
    host_desktop_session_probe,
    runtime_setup_command,
    ssh_command,
    wait_for_ssh,
)
from .slot_locking import VmSlotLease, slot_port
from .visual import wait_for_complete_screendump
from .visual_constants import (
    BWRAP_PROBE_COMMAND,
    SECOND_DISPLAY_DEVICE,
)
from .vm_config import (
    GRAPHICS_VM_MODES,
    KEYBOARD_DEVICE,
    RELATIVE_POINTER_DEVICE,
    graphics_arguments,
)
import atomic_file

#: What QEMU gives each acceptance guest, which its overlay's placement counts.
GUEST_MEMORY_MIB = 3072


def hmp_screendump_path(command: str) -> Path | None:
    try:
        arguments = shlex.split(command)
    except ValueError:
        return None
    if len(arguments) not in (2, 3) or arguments[0] != "screendump":
        return None
    return Path(arguments[1])


_COMMAND_CALL_SITES = FixedCallSites()
OBSERVATION_ROOT = ROOT / ".artifacts" / "vm-observations"


def observation_directory(work: Path) -> Path:
    """Keep diagnostic timing outside disposable rich failure artifacts."""
    return OBSERVATION_ROOT / work.name.removeprefix(".").removesuffix(".active")


@dataclass(frozen=True)
class SnapshotPause:

    process: subprocess.Popen[str] = field(repr=False)
    incarnation: int
    state: str


EVIDENCE_COMMAND_SECONDS = 60
# How long QEMU gets to exit once killed in a teardown that has outlived its operation, on a machine doing one
# thing at a time; waited for as a stall budget (`dilated`).
QEMU_EXIT_SECONDS = 20
# How long an accepted poweroff takes the guest on a machine doing one thing at a time; waited for through
# `event_seconds`, so what is left of the operation, or this made generous outside one.
GUEST_POWEROFF_SECONDS = 60.0


def write_evidence(path: Path, status: int, stdout: str, stderr: str) -> None:
    atomic_file.write_text(path, f"exit status: {status}\n\nstdout:\n{stdout}\n\nstderr:\n{stderr}", encoding="utf-8")


def stage_payload_file(source: Path, target: Path) -> int:
    """
    Hard-link build artifacts into the read-only 9p staging directory (`runtime_setup_command`, same
    mount via `staging_placement`) because copying across 8 guests caused >100 MB/s host writes and
    multi-second disk stalls; rebuilds replace binaries rather than rewriting in place.
    Copy and chmod 0o755 non-executable files (e.g., portal client) so staging never mutates
    permissions in the source checkout.
    """
    if os.stat(source).st_mode & 0o111 == 0:
        shutil.copyfile(source, target)
        os.chmod(target, 0o755)
        return os.stat(target).st_size
    try:
        os.link(source, target)
    except OSError:
        shutil.copy2(source, target)
        return os.stat(target).st_size
    return 0


def build_host_kernel_package(directory: Path) -> Path:
    return selected_guest_recipe().build_host_policy(directory)


ARTIFACT_MEDIA = CACHE / "artifact-media"
#: Its name in that cache: its content is fixed, so a new version is a new name.
HARNESS_DISC = "harness-disc-v1.iso"


def build_artifact_medium(directory: Path, target: Path) -> None:
    partial = target.with_name(f".{target.name}.{os.getpid()}.{time.monotonic_ns()}.partial")
    try:
        run(["genisoimage", "-quiet", "-R", "-V", "SEEDDESK", "-o", str(partial), str(directory)])
        partial.chmod(0o444)
        partial.replace(target)
    finally:
        partial.unlink(missing_ok=True)


def provide_harness_disc(target: Path, media: Path | None = None) -> None:
    """
    Attach a tiny shared read-only SEEDDESK ISO (`HARNESS_DISC`, hard-linked per run or built
    locally if linking fails) because the removable-media case borrows the optical drive while files
    travel over 9p.
    Remove older cached discs left from whole-build media; active runs keep their own hard links.
    """
    media = ARTIFACT_MEDIA if media is None else media
    shared = media / HARNESS_DISC
    try:
        media.mkdir(parents=True, exist_ok=True)
        for stale in media.glob("*.iso"):
            if stale.name != HARNESS_DISC:
                stale.unlink(missing_ok=True)
        if not shared.exists():
            with tempfile.TemporaryDirectory(dir=media) as directory:
                atomic_file.write_text(Path(directory) / "README",
                    "The SeedDesk VM harness's optical disc. The guest's files arrive over a 9p share.\n")
                build_artifact_medium(Path(directory), shared)
        os.link(shared, target)
    except OSError:
        with tempfile.TemporaryDirectory(dir=target.parent) as directory:
            atomic_file.write_text(Path(directory) / "README", "The SeedDesk VM harness's optical disc.\n")
            build_artifact_medium(Path(directory), target)


HOST_SESSION_LOOK_SECONDS = 0.25


def host_session_wait_command(probe: str) -> str:
    """
    Wait for the local Wayland session using `event_seconds(15.0, ...)` rather than a fixed 15 s,
    which expired during 12-20 s host-load freezes and failed `require(host_session_ready)`.
    The trailing `({probe})` check decides the outcome after the final sleep.
    """
    seconds = event_seconds(15.0, "the guest's local Wayland session becoming active")
    looks = max(1, int(seconds / HOST_SESSION_LOOK_SECONDS))
    return (f"for _ in $(seq {looks}); do ({probe}) && exit 0; sleep {HOST_SESSION_LOOK_SECONDS:g}; done; "
            f"({probe})")

class Guest:
    def vcpus(self):
        # The installed dedication witness needs room for a reserve, a
        # dedication and background work. This is a launch parameter only;
        # the sealed guest-image identity and all other modes stay the same.
        return 4 if self.args.mode == 'full' and 'shell-input' in self.planned_cases else 2

    def __init__(
        self,
        args: argparse.Namespace,
        work: Path,
        slot: VmSlotLease,
        provisioned: Path,
        key: Path,
        cache_key: str,
        validation_lease: ProvisionedImageLease | None = None,
        artifact_run_lease_descriptor: int | None = None,
        *,
        graphics_output_count: int = 2,
        host_public_key: str | None = None,
    ):
        self.args = args
        self.graphics_output_count = graphics_output_count
        self._graphics_arguments = tuple(graphics_arguments(args.mode, output_count=graphics_output_count))
        self.observation_authority = ObservationAuthority()
        self._observation_epoch = ObservationEpoch(self.observation_authority)
        self.work = work
        self.observation_directory = observation_directory(work)
        self.journal_observations: dict[str, object] | None = None
        # The guest is created inside the slot it runs in, and the slot's own
        # port range is what keeps two concurrent guests from ever being
        # offered the same forwarding port.
        self.provisioned = provisioned
        self.cache_key = cache_key
        self.slot_lease = slot
        self.port = slot_port(slot.index)
        # Linux `AF_UNIX` paths are capped at 107 bytes, which Mutator worktree paths (repo, chat
        # ID, UUID) can exceed for QMP sockets.
        # Place only this ephemeral control socket under `/tmp` while keeping all durable
        # diagnostics in `work`.
        self.control_directory = Path(
            tempfile.mkdtemp(prefix="seeddesk-vm-control-", dir="/tmp")
        )
        self.qmp_path = self.control_directory / "qmp.sock"
        self.serial = (work / "serial.log").open("w", encoding="utf-8")  # atomic-write: exempt a live log, appended to as it runs
        self.process: subprocess.Popen[str] | None = None
        self._qemu_command: tuple[str, ...] | None = None
        self._qemu_incarnation = 0
        # The cases this guest runs, for its drive-write record; the runner
        # names them once it has planned them.
        self.planned_cases: tuple[str, ...] = ()
        self._drive_writes_recorded = 0
        self._emulator_device_owners: list[EmulatorDeviceOwner] = []
        self._snapshot_pause: SnapshotPause | None = None
        self._poweroff_evidence: dict[str, int] | None = None
        self._qemu_files: tuple[tuple[Path, tuple[int, ...]], ...] = ()
        self.output_share: Path | None = None
        self.repeated = False
        self.key = key
        # Pin the cache's host public key under a single alias in `known_hosts` so clients never
        # connect to an impostor on the forwarded port.
        # If no key is provided, omit `known_hosts` intentionally so no client can authenticate.
        if host_public_key is None and validation_lease is not None:
            host_public_key = getattr(validation_lease, "host_public_key", None)
        if host_public_key is not None:
            write_guest_known_hosts(work / "known_hosts", host_public_key)
        self.validation_lease = validation_lease
        self.artifact_run_lease_descriptor = artifact_run_lease_descriptor
        self.cpu_lease_descriptor: int | None = None
        self.application_ids = tuple(
            identifier for identifier, _ in getattr(args, "application", [])
        )
        # Physical keys sent down and not yet released. `send_key_transition`
        # owns this set and `press_key` reads it, because which transport can
        # deliver a press depends on whether anything is already held.
        self.held_keys: set[str] = set()
        # QMP `btn` states on the relative mouse are durable; track the last acknowledged mask so
        # redundant recovery releases before a press can be skipped.
        # Keep `None` (unknown) conservatively at startup and after failed commands.
        self.pointer_button_mask: int | None = None
        # The last position the display-addressed absolute device was given.
        # That device suppresses a report equal to its last one, so a probe
        # that needs a drawn change must not lead with this position.
        self.absolute_pointer_target: tuple[int, int] | None = None
        # Track cumulative expected movement on the virtio relative mouse because the persistent
        # evdev observer reports against that running total.
        # Using an absolute target prevents a late packet from a prior walk from satisfying the next
        # walk.
        self.relative_pointer_expected = (0, 0)
        self.relative_pointer_identity = None
        self.transport_metrics = TransportMetrics()
        self.ssh_transport = MultiplexedSsh(
            self.key,
            self.port,
            self.work / "known_hosts",
            self.control_directory / "ssh-control",
            self.work / "ssh-master.log",
            self.transport_metrics,
            pass_fds=(
                ()
                if artifact_run_lease_descriptor is None
                else (artifact_run_lease_descriptor,)
            ),
        )
        self.ssh_transport_active = False
        self.journal_follower: JournalFollower | None = None
        self.input_state_follower: InputStateFollower | None = None
        self.json_state_observer: JsonStateObserver | None = None
        self.qmp_session = QmpSession(
            self.qmp_path,
            self.transport_metrics,
        )

    def start(self) -> None:
        with guest_control_span(self.args.mode, "connection_setup"):
            self._start()

    def _start(self) -> None:
        provisioned, cache_key = self.provisioned, self.cache_key
        # A repeated case saves and restores the guest's memory, which QEMU
        # refuses while a 9p share is mounted: such a guest copies its files
        # and keeps no output share.
        self.repeated = bool(getattr(self.args, "repeat", None))
        self.output_share = None if self.repeated else self.work / "guest-output"
        if self.validation_lease is not None:
            self.validation_lease.assert_intact()
        artifact_source = place_staging(self.work, Path(self.args.compositor))
        self.data_assets = runtime_assets.present(Path(self.args.compositor).parent)
        artifacts = [
            (self.args.compositor, "seeddesk"),
            (self.args.controller, "seeddeskctl"),
            (Path(self.args.controller).parent / "sdscheduler", "sdscheduler"),
            (self.args.desktop, "seeddesk-desktop"),
            (self.args.renderer, "seeddesk-renderer"),
            (self.args.xwayland, "Xwayland"),
            (self.args.wayland_probe, "seeddesk-wayland-probe"),
            (self.args.shutdown_probe, "seeddesk-shutdown-probe"),
            *(
                [(self.args.mutator_seed, "seeddesk-mutator-seed")]
                if getattr(self.args, "mutator_seed", None) is not None
                else []
            ),
            (self.args.fault_compositor, "seeddesk-fault"),
            (self.args.fault_controller, "seeddeskctl-fault"),
            (self.args.fault_desktop, "seeddesk-desktop-fault"),
            (self.args.fault_renderer, "seeddesk-renderer-fault"),
            (ROOT / "tests/vm/fake_codex.py", "fake-codex"),
            (ROOT / "tests/vm/fake_claude.py", "fake-claude"),
            (ROOT / "tests/vm/fake_mcp.py", "fake-mcp.py"),
            (
                ROOT / "tests/vm/fake_provider_timing.py",
                "fake-provider-timing.py",
            ),
            (ROOT / "tests/vm/portal_client.py", "portal-client"),
            (ROOT / "tests/vm/capture_marker.py", "capture_marker.py"),
            (ROOT / "tests/vm/interactive_input.py", "interactive-input.py"),
            (ROOT / "tests/vm/closed_gesture.py", "closed_gesture.py"),
            (ROOT / "Makefile", "operational-Makefile"),
            (ROOT / "scripts/account.mk", "operational-account.mk"),
            (ROOT / "scripts/stop.sh", "operational-stop.sh"),
            (ROOT / "src/locations.conf", "locations.conf"),
            (
                ROOT / "scripts/crash-report.sh",
                "operational-crash-report.sh",
            ),
        ]
        artifacts.extend(
            (path, f"seeddesk-{identifier}")
            for identifier, path in self.args.application
        )
        artifacts.extend(
            (path, f"seeddesk-{identifier}-fault")
            for identifier, path in self.args.fault_application
        )
        artifacts.extend((path, name) for name, path in self.data_assets.items())
        copied = []

        def stage_file(source: Path, target: Path) -> None:
            copied.append(stage_payload_file(Path(source), target))

        for source, name in artifacts:
            stage_file(Path(source), artifact_source / name)
        if "account-install" in self.planned_cases:
            from .account_install_payload import stage
            stage(ROOT, artifact_source, self.args, stage_file)
        from . import file_ops_probe
        if file_ops_probe.required(self.planned_cases):
            file_ops_probe.stage(ROOT, artifact_source, stage_file)
        from .maintenance_fixture import stage as stage_maintenance_fixture
        stage_maintenance_fixture(ROOT, artifact_source, stage_file)
        archive = build_host_kernel_package(self.work / "host-package")
        stage_file(archive, artifact_source / selected_guest_recipe().host_policy_filename)
        print(f"{self.args.mode} VM staged {len(copied)} files in {artifact_source}: "
              f"{sum(1 for size in copied if size)} copied ({sum(copied) / (1 << 20):.1f} MiB), the others linked",
              flush=True)
        artifact_iso = self.work / "artifacts.iso"
        provide_harness_disc(artifact_iso)
        overlay, placement = place_overlay(self.work, self.args.mode, guest_memory=GUEST_MEMORY_MIB << 20)
        print(f"{self.args.mode} VM overlay {placement}", flush=True)
        self._overlay = (overlay, "ram" if placement.startswith("in RAM") else "disk",
                         typical_overlay_bytes(self.args.mode))
        create_private_file(overlay)
        run(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", str(provisioned), str(overlay)])
        if self.validation_lease is not None:
            self.validation_lease.assert_intact()
        # Use `cache=unsafe` on the disposable overlay (QEMU flushes caches on clean exit for
        # post-poweroff restarts): honoring guest flushes (~4/s) turned 2.3 GB of guest writes into
        # 4.0 GB of host writes vs 2.4 GB with flushes ignored.
        # Pair guest root `discard` with `discard=unmap` so deleted files actually shrink the
        # overlay.
        command = [
            "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-machine", "q35,accel=kvm,i8042=off",
            "-m", str(GUEST_MEMORY_MIB), "-smp", str(self.vcpus()), "-no-reboot", "-display", "none",
            "-drive", f"file={overlay},if=virtio,format=qcow2,cache=unsafe,discard=unmap",
            "-drive", f"file={artifact_iso},media=cdrom,format=raw,readonly=on",
            "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{self.port}-:22", "-device", "virtio-net-pci,netdev=net0",
            "-device", "qemu-xhci", "-device", KEYBOARD_DEVICE, "-device", RELATIVE_POINTER_DEVICE,
            "-serial", "stdio", "-qmp", f"unix:{self.qmp_path},server=on,wait=off",
        ]
        # The sealed guest's own kernel and ramdisk, started directly: the
        # firmware's disk boot and GRUB reading both through emulated BIOS
        # disk calls took about two seconds of every start.
        if self.validation_lease is not None:
            command += self.validation_lease.direct_boot.qemu_arguments()
        command += self._graphics_arguments
        # Add the silent `intel-hda` device last so graphics devices keep their PCI addresses.
        # It exists solely so the guest kernel creates `/dev/snd` nodes for SeedDesk's desktop
        # device-opening test.
        command += ["-audiodev", "none,id=silent", "-device", "intel-hda", "-device", "hda-output,audiodev=silent"]
        # Place `virtio-balloon-pci` with `free-page-reporting=on` after the sound card to preserve
        # PCI addresses; without it, guests needing ~1.2 GiB held all 3 GiB within a minute of
        # booting.
        # It returns freed cold file cache pages reclaimed by provisioning's `GUEST_MEMORY_RETURN`
        # setup.
        command += ["-device", "virtio-balloon-pci,free-page-reporting=on"]
        # After the balloon, for the same reason: the staged files, shared
        # read-only rather than copied onto a disc and from it onto the
        # guest's disk, which lives in the host's memory when it can.
        command += ["-virtfs", f"local,path={artifact_source},mount_tag={ARTIFACT_SHARE_TAG},"
                               "security_model=none,readonly=on"]
        # Mount `output_share` for live-streamed journals and immediate host-side failure evidence.
        # Snapshot-restored guests mount neither 9p share (`runtime_setup_command`) and fall back to
        # SSH.
        if self.output_share is not None:
            self.output_share.mkdir()
            command += ["-virtfs", f"local,path={self.output_share},mount_tag={OUTPUT_SHARE_TAG},"
                                   "security_model=none"]
        self._qemu_command = tuple(command)
        overlay_stat, artifact_stat = overlay.stat(), artifact_iso.stat()
        source_stat = artifact_source.stat()
        self._qemu_files = (
            (overlay, (overlay_stat.st_dev, overlay_stat.st_ino)),
            (artifact_iso, (artifact_stat.st_dev, artifact_stat.st_ino,
                            artifact_stat.st_size, artifact_stat.st_mtime_ns)),
            (artifact_source, (source_stat.st_dev, source_stat.st_ino)),
        )
        self._launch_qemu(paused=False)
        self.wait_ssh()
        self.ssh_transport.start()
        self.ssh_transport_active = True
        self._prepare_running_guest(cache_key)

    def _launch_qemu(self, *, paused: bool = False) -> None:
        if self._qemu_command is None:
            raise RuntimeError("the guest has no retained QEMU launch intent")
        if self.validation_lease is not None:
            self.validation_lease.assert_intact()
        for path, expected in self._qemu_files:
            value = path.stat()
            observed = (value.st_dev, value.st_ino, value.st_size, value.st_mtime_ns)
            if observed[:len(expected)] != expected:
                raise RuntimeError("the guest's retained disk or artifact device changed before launch")
        parent_pid = os.getpid()
        self._poweroff_evidence = None
        self._snapshot_pause = None
        self._qemu_incarnation += 1
        self.process = subprocess.Popen(
            [*self._qemu_command, *(["-S"] if paused else [])],
            text=True,
            stdout=self.serial,
            stderr=subprocess.STDOUT,
            preexec_fn=lambda: arm_parent_death_signal(parent_pid),
            pass_fds=(*self.slot_lease.pass_fds, *capacity_pass_fds(self.work), *staging_pass_fds(self.work), *(fd for fd in (self.artifact_run_lease_descriptor, self.cpu_lease_descriptor) if fd is not None)),
        )
        register_guest_pid(self.process.pid)
        try:
            require_background_work_process_priority(self.process.pid)
            if self.validation_lease is not None:
                self.validation_lease.assert_intact()
        except BaseException:
            if self.process.poll() is None:
                self.process.kill()
            self.process.wait(timeout=20)
            unregister_guest_pid(self.process.pid)
            raise

    def restart_after_poweroff(self) -> None:
        """
        Recreate a paused QEMU process after a proven poweroff; the caller must restore the saved
        disk and memory snapshot before resuming or attaching observers.
        Staging and guest setup are never rerun over the restored snapshot.
        """
        if self.poweroff_evidence() is None:
            raise RuntimeError("QEMU cannot restart without a confirmed guest poweroff")
        assert self.process is not None
        self.process.wait(timeout=0)
        self.record_drive_writes()
        self.detach_host_transports()
        self.qmp_session.close()
        self.qmp_path.unlink(missing_ok=True)
        self._launch_qemu(paused=True)

    def wait_qmp_ready(self, seconds: float = 15.0) -> None:
        """Wait for the paused machine's QMP listener with a generous stall budget because launching
        many guests concurrently delays monitor startup.
        """
        with operation_scope(Deadline.after(seconds), guest=self):
            while True:
                check_operation("QMP startup")
                if self.process is None or self.process.poll() is not None:
                    raise RuntimeError("QEMU exited before its monitor was ready")
                try:
                    self.qmp_session.connect()
                    return
                except (FileNotFoundError, ConnectionRefusedError):
                    # No monitor accepted a command. Only listener creation
                    # is retried; a bad greeting or failed exchange is final.
                    time.sleep(bounded_seconds(0.05, "QMP listener readiness"))

    def poweroff_evidence(self) -> dict[str, int] | None:
        evidence = self._poweroff_evidence
        if (evidence is None or self.process is None
                or self.process.poll() != 0
                or evidence["pid"] != self.process.pid
                or evidence["incarnation"] != self._qemu_incarnation):
            return None
        return dict(evidence)

    def abandon_snapshot_restart(self) -> None:
        self._snapshot_pause = None
        try:
            self.detach_host_transports()
        finally:
            try:
                self.qmp_session.close()
            finally:
                if self.process is not None and self.process.poll() is None:
                    self.process.kill()
                if self.process is not None:
                    self.process.wait(timeout=20)
                self._poweroff_evidence = None

    def _prepare_running_guest(self, cache_key: str) -> None:
        repair_image = (
            self.validation_lease.original_image
            if self.validation_lease is not None
            else self.provisioned
        )
        recipe = selected_guest_recipe()
        facts = self.ssh(recipe.boot_fact_command()).stdout.splitlines()
        recipe.verify_boot_facts(facts, cache_key, repair_image)
        self.ssh(
            runtime_setup_command(
                self.args.mode,
                cache_key,
                self.application_ids,
                performance_snapshot_seconds=(
                    MUTATOR_PERFORMANCE_INTERVAL_SECONDS
                    if self.args.mode == "mutator"
                    else None
                ),
                medium="share-copied" if self.repeated else "share",
                output_share=self.output_share is not None,
                data_assets=tuple(getattr(self, "data_assets", ())),
                include_mutator_seed=getattr(self.args, "mutator_seed", None) is not None,
            )
        )
        self._start_observers()
        # The real Wayland fixture registers with logind asynchronously after
        # its service starts and the kernel switches to its deliberately
        # non-VT7 terminal. Wait for the exact graphical-session precondition.
        host_session = host_desktop_session_probe()
        with guest_control_span(
            self.args.mode,
            "state_observation_wait",
            purpose="login_session_activation",
        ) as observation:
            host_session_result = self.ssh(host_session_wait_command(host_session), check=False)
            assert observation is not None
            observation.outcome = (
                "matched" if host_session_result.returncode == 0 else "deadline"
            )
        host_session_ready = host_session_result.returncode == 0
        diagnostics = self.ssh(
            "printf '%s\\n' '--- active tty ---'; cat /sys/class/tty/tty0/active; "
            f"printf '%s\\n' '--- host service ---'; systemctl status {HOST_DESKTOP_SERVICE} --no-pager; "
            "printf '%s\\n' '--- logind sessions ---'; loginctl list-sessions --no-legend --no-pager; "
            "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
            "printf '\\n--- %s ---\\n' \"$id\"; loginctl show-session \"$id\"; done; "
            "printf '%s\\n' '--- weston processes ---'; pgrep -a weston || true; "
            f"printf '%s\\n' '--- host journal ---'; journalctl -u {HOST_DESKTOP_SERVICE} --no-pager -o short-monotonic; "
            f"printf '%s\\n' '--- host Weston log ---'; cat {HOST_DESKTOP_LOG} 2>/dev/null || true",
            check=False,
        )
        host_diagnostics_path = self.work / "host-desktop-session.txt"
        atomic_file.write_text(host_diagnostics_path,
            diagnostics.stdout + diagnostics.stderr, encoding="utf-8"
        )
        if not host_session_ready:
            failure_diagnostics = self.ssh(
                "printf '\\n--- authentication log ---\\n'; "
                "sudo tail -n 120 /var/log/auth.log 2>/dev/null || true; "
                "printf '\\n--- recent boot journal ---\\n'; "
                "sudo journalctl -b --no-pager -o short-monotonic -n 240",
                check=False,
            )
            with host_diagnostics_path.open("a", encoding="utf-8") as output:
                output.write(
                    failure_diagnostics.stdout + failure_diagnostics.stderr
                )
        require(
            host_session_ready,
            f"the provisioned guest has no active local Wayland session on {HOST_DESKTOP_TTY}; "
            f"the exact logind and service state is in {host_diagnostics_path}",
            f"inspect {HOST_DESKTOP_SERVICE} and its logind session",
            "loginctl list-sessions --no-legend --no-pager",
        )
        stack = self.ssh(recipe.stack_command())
        atomic_file.write_text(self.work / "guest-stack.txt", stack.stdout, encoding="utf-8")

    @property
    def observations(self) -> ObservationEpoch:
        return self._observation_epoch

    def publish_observations(self) -> None:
        self._observation_epoch.publish()

    def snapshot_state(self, nonce: str, manifest: str, challenge: str, *, write=False):
        return snapshot_probe(self, nonce, manifest, challenge, write=write)

    def pause_for_snapshot(self, *, allow_prelaunch: bool = False) -> SnapshotPause:
        if any(owner.has_custody for owner in getattr(self, "_emulator_device_owners", ())):
            raise RuntimeError("emulator device custody does not yet support snapshot transfer")
        self._snapshot_pause = None
        process, incarnation = self.process, self._qemu_incarnation
        if process is None or process.poll() is not None:
            raise RuntimeError("There is no live QEMU instance to pause for a snapshot")
        answer = self.qmp("stop")
        if answer.get("return") != {} or "error" in answer:
            raise RuntimeError("QEMU refused the snapshot pause")
        state = self._snapshot_stopped_state(
            {"paused", "prelaunch"} if allow_prelaunch else {"paused"}
        )
        if (self.process is not process or self._qemu_incarnation != incarnation
                or process.poll() is not None):
            raise RuntimeError("The QEMU instance changed while acquiring its snapshot pause")
        pause = SnapshotPause(process, incarnation, state)
        self._snapshot_pause = pause
        return pause

    def _snapshot_stopped_state(self, permitted: set[str]) -> str:
        answer = self.qmp("query-status")
        status = answer.get("return")
        if ("error" in answer or not isinstance(status, dict)
                or status.get("running") is not False
                or not isinstance(status.get("status"), str)
                or status["status"] not in permitted):
            state = status.get("status") if isinstance(status, dict) else None
            running = status.get("running") if isinstance(status, dict) else None
            state = state if isinstance(state, str) and len(state) <= 64 else "invalid"
            running = running if type(running) is bool else "invalid"
            raise RuntimeError(
                "QEMU did not remain stopped at its snapshot fence: "
                f"status={state!r}, running={running!r}, expected={sorted(permitted)!r}"
            )
        return status["status"]

    def require_snapshot_paused(self, pause: SnapshotPause) -> None:
        if (not isinstance(pause, SnapshotPause)
                or getattr(self, "_snapshot_pause", None) is not pause
                or self.process is not pause.process
                or self._qemu_incarnation != pause.incarnation
                or pause.process.poll() is not None):
            raise RuntimeError("The snapshot pause no longer belongs to this live QEMU instance")
        try:
            self._snapshot_stopped_state({pause.state})
            if (self._snapshot_pause is not pause
                    or self.process is not pause.process
                    or self._qemu_incarnation != pause.incarnation
                    or pause.process.poll() is not None):
                raise RuntimeError("The QEMU instance changed at its snapshot fence")
        except BaseException:
            self._snapshot_pause = None
            raise

    def resume_snapshot(self, pause: SnapshotPause) -> None:
        self.require_snapshot_paused(pause)
        # A lost reply cannot authorize another resume with the old token.
        self._snapshot_pause = None
        answer = self.qmp("cont")
        if answer.get("return") != {} or "error" in answer:
            raise RuntimeError("QEMU refused to resume the restored snapshot")

    def _start_observers(self, *, publish: bool = True) -> None:
        """
        Create every observer fresh because each captures guest-state baselines (journal cursor,
        evdev key/pointer state, JSON-state directory scan).
        Reusing observers across a snapshot restore would validate against state that no longer
        exists.
        """
        # Share one evdev stream for input acknowledgements while still injecting every real QEMU
        # press/release.
        # Avoids thousands of short SSH/Python polls to confirm kernel sampling.
        self._observation_epoch = ObservationEpoch(self.observation_authority)
        self._start_input_observer()
        # Use one cursor-tracked journal follower seeded from the existing session log that resumes
        # from its last cursor after transport drops.
        # This preserves transient events without thousands of full-journal SSH polls.
        self.journal_follower = JournalFollower(
            self.ssh_transport,
            self.transport_metrics,
            self.work / "journal-stream.log",
            timing_enabled=self.observation_directory is not None,
        )
        self.journal_follower.start()
        if publish:
            self.publish_observations()

    def _start_input_observer(self) -> None:
        if getattr(self, "input_state_follower", None) is not None:
            raise RuntimeError("the previous input attachment has not retired")
        self.relative_pointer_identity = None
        self.input_state_follower = InputStateFollower(
            self.ssh_transport,
            self.transport_metrics,
            self.work / "input-state-stream.log",
        )
        try:
            self.input_state_follower.start()
            try:
                self.relative_pointer_identity = self.input_state_follower.relative_identity()
            except RuntimeError as error:
                if (self.input_state_follower._relative_available is True
                        and "no unique retained relative device" not in str(error)):
                    raise
        except BaseException as error:
            self.relative_pointer_identity = None
            try:
                self.input_state_follower.close()
            except BaseException as cleanup:
                error.add_note("input attachment cleanup also failed: " + str(cleanup))
            else:
                self.input_state_follower = None
            raise
        # Reset `relative_pointer_expected` to `(0, 0)` because each fresh input follower counts raw
        # virtio mouse deltas from zero.
        # Carrying an earlier total across a snapshot restore would leave relative walks waiting for
        # an unreachable sum.
        self.relative_pointer_expected = (0, 0)

    def _close_observers(self) -> Exception | None:
        authority = getattr(self, "observation_authority", None)
        if authority is not None:
            authority.invalidate()
        epoch = getattr(self, "_observation_epoch", None)
        if epoch is not None:
            epoch.retire()
        follower_error: Exception | None = None
        self.relative_pointer_identity = None
        if self.json_state_observer is not None:
            try:
                self.json_state_observer.close()
            except Exception as error:
                follower_error = error
            self.json_state_observer = None
        if self.journal_follower is not None:
            try:
                self.journal_follower.close()
                self.write_journal_observations()
            except Exception as error:
                if follower_error is None:
                    follower_error = error
            self.journal_follower = None
        if self.input_state_follower is not None:
            try:
                self.input_state_follower.close()
            except Exception as error:
                if follower_error is None:
                    follower_error = error
            self.input_state_follower = None
        return follower_error

    def detach_host_transports(self) -> None:
        """
        Close all host-to-guest transports before both `savevm` and `loadvm` because snapshots
        restore guest TCP state and leave post-snapshot host sockets dangling against a guest that
        forgot them.
        Leave QMP open since it talks to QEMU itself and drives the snapshot.
        """
        error = self._close_observers()
        self.ssh_transport.close()
        self.ssh_transport_active = False
        if error is not None:
            raise error

    def attach_host_transports(self, *, publish: bool = True) -> None:
        if self.process is None or self.process.poll() is not None:
            raise RuntimeError(
                "the guest process is gone, so its host transports cannot attach"
            )
        self.wait_ssh()
        self.ssh_transport.start()
        self.ssh_transport_active = True
        self._start_observers(publish=publish)

    @operation_step
    def ssh(
        self,
        command: str,
        *,
        check: bool = True,
        retry_read_only_transport: bool = False,
    ) -> subprocess.CompletedProcess[str]:
        check_transport(self)
        caller = operation_caller()
        purpose_id = _COMMAND_CALL_SITES.code_name(caller.f_code)
        call_site_id = _COMMAND_CALL_SITES.identity(caller, "guest_command")
        del caller
        if (
            command == "sudo journalctl -t seeddesk --no-pager -o cat"
            and getattr(self, "journal_follower", None) is not None
        ):
            with action_boundary(
                ActionKind.JOURNAL_OBSERVATION,
                default_outcome=ActionOutcome.OBSERVED,
            ):
                from .journal import journal_snapshot
                return subprocess.CompletedProcess(
                    ["journal-follower"],
                    0,
                    # Preserve a direct journalctl read's causal boundary: this
                    # snapshot includes every record committed before the call,
                    # while outcome waits below remain notification-only.
                    stdout=journal_snapshot(self, purpose_id=purpose_id, call_site_id=call_site_id),
                    stderr="",
                )
        # The journal read is polled throughout the long full-system layer;
        # another idempotent probe may opt in explicitly. A transient SSH
        # transport loss must not discard the guest when repeating the command
        # has no side effect. Never opt a command which could mutate it in.
        # One retained loaded run kept both displays responsive while every SSH
        # connection timed out for at least 55 seconds. The recovery budget is
        # still bounded below the initial three-minute guest boot budget.
        transport_retry_seconds = (
            READ_ONLY_TRANSPORT_RETRY_SECONDS
            if retry_read_only_transport
            or command == "sudo journalctl -t seeddesk --no-pager -o cat"
            else 0.0
        )
        probe_tokens = (
            "journalctl",
            "systemctl is-",
            "systemctl show",
            "loginctl ",
            "pgrep ",
            "test ",
            locations.expand("@PERFORMANCE_DIRECTORY@/"),
        )
        category = (
            "journal_probe_wait"
            if any(token in command for token in probe_tokens)
            else "command_execution"
        )
        # Small harness tests construct just the transport-facing part of a
        # Guest, so keep the ordinary SSH path independent of the full VM
        # argument namespace.
        args = getattr(self, "args", None)
        with guest_control_span(
            getattr(args, "mode", "full"),
            category,
            purpose="guest_command",
            purpose_id=purpose_id,
            call_site_id=call_site_id,
        ) as observation:
            assert observation is not None
            timing = observation.timing
            if getattr(self, "ssh_transport_active", False):
                completed: subprocess.CompletedProcess[str] | None = None
                started = time.monotonic()
                attempts = 0
                # Busiest bounded wait in the harness (every guest command passes here).
                # Its `TRANSPORT_READY` margin exposes remaining retry budget, surfacing early
                # transport retry degradation.
                with bounded_wait(
                    MarginKind.TRANSPORT_READY, transport_retry_seconds
                ) as transport:
                    while True:
                        check_operation("SSH transport attempt")
                        attempts += 1
                        completed = self.ssh_transport.command(
                            command, check=False,
                            **({"timing": timing} if timing is not None else {}),
                        )
                        if completed.returncode != 255:
                            transport.matched = True
                            break
                        if transport.expired:
                            break
                        retry_started = time.monotonic_ns()
                        time.sleep(bounded_seconds(min(0.25, transport.remaining), "SSH recovery"))
                        if timing is not None:
                            timing.host_retry_sleep_ns += (
                                time.monotonic_ns() - retry_started
                            )
                assert completed is not None
                observation.outcome = "completed" if completed.returncode == 0 else "nonzero"
                if check and completed.returncode != 0:
                    transport_detail = (
                        f"\nSSH transport remained unavailable after {attempts} attempts "
                        f"over {time.monotonic() - started:.1f} seconds."
                        if completed.returncode == 255 and attempts > 1
                        else ""
                    )
                    raise RuntimeError(
                        f"guest command failed with exit status {completed.returncode}: "
                        f"\nstderr (tail):\n{(completed.stderr or '')[-8192:]}"
                        f"\nstdout (tail):\n{(completed.stdout or '')[-4096:]}"
                        f"{transport_detail}\ncommand:\n{command[:2048]}"
                    )
                return completed
            observation.outcome = "standalone_fallback"
            if timing is not None:
                timing.polling_fallback = 1
            return ssh_command(
                self.key,
                self.port,
                self.work / "known_hosts",
                command,
                check=check,
                transport_retry_seconds=transport_retry_seconds,
            )

    @operation_step
    def ssh_in_isolated_login(
        self, command: str, *, check: bool = True
    ) -> subprocess.CompletedProcess[str]:
        check_transport(self)
        args = getattr(self, "args", None)
        caller = operation_caller()
        purpose_id = _COMMAND_CALL_SITES.code_name(caller.f_code)
        call_site_id = _COMMAND_CALL_SITES.identity(caller, "guest_command")
        del caller
        with guest_control_span(
            getattr(args, "mode", "full"),
            "command_execution",
            purpose="isolated_guest_command",
            purpose_id=purpose_id,
            call_site_id=call_site_id,
        ) as observation:
            assert observation is not None
            timing = observation.timing
            if getattr(self, "ssh_transport_active", False):
                completed = self.ssh_transport.command_in_isolated_login(
                    command, check=check,
                    **({"timing": timing} if timing is not None else {}),
                )
                observation.outcome = "completed" if completed.returncode == 0 else "nonzero"
                return completed
            observation.outcome = "standalone_fallback"
            return ssh_command(
                self.key,
                self.port,
                self.work / "known_hosts",
                command,
                check=check,
            )

    def wait_for_journal(
        self, predicate: Callable[[str], bool], seconds: float,
        *, negative: bool = False, branches: bool = False,
    ) -> tuple[str, bool]:
        """
        Wait until `predicate` holds or the operation deadline expires, checking operation status
        before waiting and before accepting any match.
        Reject late evidence, truncated negative windows, and replaced observers; on deadline
        expiry, return `(journal, False)` (if `operation_ended()`) so callers fail with their own
        context.
        """
        args = getattr(self, "args", None)
        caller = operation_caller()
        purpose_id = _COMMAND_CALL_SITES.code_name(caller.f_code)
        call_site_id = _COMMAND_CALL_SITES.identity(caller, "journal_publication")
        del caller
        # Dilate positive event waits for loaded guests (`dilated(seconds)`), capped by the open
        # operation deadline.
        # Keep declared `negative` quiet windows and `branches` waits at their exact written
        # duration.
        seconds = bounded_seconds(
            seconds if negative or branches else dilated(seconds), "journal observation", negative=negative
        )
        with action_boundary(ActionKind.JOURNAL_OBSERVATION) as causal, guest_control_span(
            getattr(args, "mode", "full"),
            "state_observation_wait",
            purpose="journal_publication",
            purpose_id=purpose_id,
            call_site_id=call_site_id,
        ) as observation:
            assert observation is not None
            timing = observation.timing
            if timing is not None:
                timing.negative_window = int(negative)
            # Record declared negative waits under `MarginKind.JOURNAL_QUIET` rather than
            # `MarginKind.JOURNAL` because running out undisturbed is success, not margin
            # starvation.
            kind = MarginKind.JOURNAL_QUIET if negative else MarginKind.JOURNAL
            follower = getattr(self, "journal_follower", None)
            if follower is not None:
                with bounded_wait(kind, seconds) as margin:
                    try:
                        result = follower.wait(
                            predicate, seconds,
                            **({"timing": timing} if timing is not None else {}),
                        )
                    except (OperationExpired, GuestCommandExpired):
                        # A recovery barrier checks the operation, and its
                        # command's bound is capped by it: one that runs as
                        # the operation ends raises, and that is this wait,
                        # capped by the same end, running out.
                        if negative or not operation_ended():
                            raise
                        journal = follower.snapshot()
                        result = (journal, predicate(journal))
                    margin.matched = result[1]
            else:
                if timing is not None:
                    timing.polling_fallback = 1
                journal = ""
                with bounded_wait(kind, seconds) as margin:
                    while True:
                        try:
                            journal = self.ssh(
                                "sudo journalctl -t seeddesk --no-pager -o cat"
                            ).stdout
                            if predicate(journal) or margin.expired:
                                result = (journal, predicate(journal))
                                margin.matched = result[1]
                                break
                            time.sleep(bounded_seconds(min(0.1, margin.remaining), "journal polling"))
                        except (OperationExpired, GuestCommandExpired):
                            # If a polling read or inter-read sleep hits the operation deadline
                            # (`operation_ended()` and not `negative`), return `(journal, False)`
                            # with the last timely read.
                            if negative or not operation_ended():
                                raise
                            result = (journal, False)
                            break
            assert observation is not None
            observation.outcome = "matched" if result[1] else "deadline"
            causal.outcome = (
                ActionOutcome.MATCHED if result[1] else ActionOutcome.DEADLINE
            )
        if result[1]:
            check_operation("Guest.wait_for_journal")
        else:
            check_observations()
        return result

    @operation_step
    def observe_json_state(self, path: str) -> JsonStateObserver:
        state_path = Path(path)
        directory = os.fspath(state_path.parent)
        prefix = "seeddesk-portal-vm-"
        if (
            not state_path.name.startswith(prefix)
            or not state_path.name.endswith(".json")
        ):
            raise RuntimeError("portal state has an invalid generated filename")
        observer = self.json_state_observer
        if observer is None:
            observer = JsonStateObserver(
                self.ssh_transport,
                self.transport_metrics,
                self.work / "json-state-stream.log",
                directory,
                prefix,
            )
            self.json_state_observer = observer
            try:
                observer.start()
            except BaseException:
                self.json_state_observer = None
                raise
        elif observer.directory != directory or observer.filename_prefix != prefix:
            raise RuntimeError("portal state escaped its fixed observation scope")
        return observer

    @operation_step
    def json_state_snapshot(self, path: str) -> dict[str, object]:
        with action_boundary(
            ActionKind.STATE_OBSERVATION,
            default_outcome=ActionOutcome.OBSERVED,
        ):
            observer = self.observe_json_state(path)
            return observer.snapshot(path)

    @operation_step
    def wait_for_json_state(
        self,
        path: str,
        predicate: Callable[[dict[str, object]], bool],
        seconds: float,
    ) -> tuple[dict[str, object], bool]:
        args = getattr(self, "args", None)
        with action_boundary(ActionKind.STATE_OBSERVATION) as causal, guest_control_span(
            getattr(args, "mode", "full"),
            "state_observation_wait",
            purpose="portal_state_publication",
        ) as observation:
            with bounded_wait(MarginKind.JSON_STATE, seconds) as margin:
                result = self.observe_json_state(path).wait(
                    path, predicate, seconds
                )
                margin.matched = result[1]
            assert observation is not None
            observation.outcome = "matched" if result[1] else "deadline"
            causal.outcome = (
                ActionOutcome.MATCHED if result[1] else ActionOutcome.DEADLINE
            )
            return result

    @operation_step
    def wait_for_input_state(
        self, evdev_code: int, held: bool, seconds: float
    ) -> tuple[bool, bool]:
        with action_boundary(ActionKind.INPUT_ACKNOWLEDGEMENT) as causal:
            follower = getattr(self, "input_state_follower", None)
            if follower is None:
                causal.outcome = ActionOutcome.UNAVAILABLE
                return False, False
            with bounded_wait(MarginKind.INPUT_STATE, seconds) as margin:
                result = follower.wait(evdev_code, held, seconds)
                margin.matched = result == (True, True)
            causal.outcome = (
                ActionOutcome.ACKNOWLEDGED
                if result == (True, True)
                else (
                    ActionOutcome.DEADLINE
                    if result[0]
                    else ActionOutcome.UNAVAILABLE
                )
            )
            return result

    @operation_step
    def input_relative_cursor(self, evdev_code: int) -> tuple[bool, int] | None:
        follower = getattr(self, "input_state_follower", None)
        if follower is None:
            return None
        return follower.relative_cursor(evdev_code)

    @operation_step
    def wait_for_relative_input(
        self, evdev_code: int, after: int, seconds: float
    ) -> tuple[bool, bool, int]:
        follower = getattr(self, "input_state_follower", None)
        if follower is None:
            return False, False, after
        with bounded_wait(MarginKind.INPUT_RELATIVE, seconds) as margin:
            result = follower.wait_relative(evdev_code, after, seconds)
            margin.matched = result[0] and result[1]
        return result

    @operation_step
    def wait_for_relative_pointer_delivery(
        self, seconds: float
    ) -> tuple[bool, bool]:

        follower = getattr(self, "input_state_follower", None)
        identity = getattr(self, "relative_pointer_identity", None)
        if follower is None or identity is None:
            return False, False
        with bounded_wait(MarginKind.INPUT_TRANSITION, seconds) as margin:
            try:
                result = follower.wait_for_relative_delta(
                    identity,
                    (0, 0),
                    self.relative_pointer_expected[0],
                    self.relative_pointer_expected[1],
                    seconds,
                )
            except RuntimeError as error:
                if str(error) == "the original relative input observer or device was replaced":
                    raise RuntimeError(
                        "the input observer was replaced; movement it did not see cannot be counted"
                    ) from error
                raise
            margin.matched = result == (True, True)
        return result

    def ssh_ending_session(
        self, command: str, *, check: bool = True
    ) -> subprocess.CompletedProcess[str]:
        check_transport(self)
        args = getattr(self, "args", None)
        caller = operation_caller()
        purpose_id = _COMMAND_CALL_SITES.code_name(caller.f_code)
        call_site_id = _COMMAND_CALL_SITES.identity(caller, "session_retirement")
        del caller
        with guest_control_span(
            getattr(args, "mode", "full"), "command_execution",
            purpose="session_retirement", purpose_id=purpose_id, call_site_id=call_site_id,
        ) as observation:
            assert observation is not None
            # Retire `input_state_follower` and clear `relative_pointer_identity` before this
            # planned session end closes the SSH master so the next action starts from a zero
            # baseline.
            # Keep journal/JSON followers and Guest authority intact so unexpected input reconnects
            # still fail.
            follower = getattr(self, "input_state_follower", None)
            if follower is not None:
                self.relative_pointer_identity = None
                follower.close()
                self.input_state_follower = None
            result = self.ssh_transport.command_ending_remote_session(
                command,
                check=check,
                **({"timing": observation.timing} if observation.timing is not None else {}),
                reconnect_probe=(
                    "state=$(/opt/seeddesk/account-session show "
                    "--property=ActiveState --value) && "
                    'case "$state" in inactive|failed) ;; *) exit 1;; esac && '
                    + HOST_DESKTOP_ACTIVE_COMMAND
                ),
            )
            observation.outcome = "completed" if result.returncode == 0 else "nonzero"
            if follower is not None and result.returncode == 0:
                self._start_input_observer()

        return result

    def observe_desktop(self) -> dict:
        """Read current canonical geometry without changing focus or input."""
        # Dilate the 10 s `observe-desktop` timeout (`dilated(10.0)`) against host contention.
        # At load 25 on a 16-core host, a fixed 10 s killed healthy broker calls even when the outer
        # step still had budget.
        call_seconds = max(1, round(dilated(10.0)))
        answer = self.ssh(f"timeout {call_seconds} /opt/seeddesk/seeddeskctl observe-desktop")
        observation = json.loads(answer.stdout)
        require(
            observation.get("schema") == 1
            and observation.get("windows_complete") is True
            and observation.get("windows_total") == len(observation.get("windows", [])),
            "the broker did not return a complete current window observation",
            "retain canonical window identity and geometry in the bounded observation",
            "/opt/seeddesk/seeddeskctl observe-desktop",
        )
        return observation

    def write_transport_metrics(self) -> str:
        # A few focused failure-evidence tests construct only the observable
        # Guest surface they exercise. Their empty counters are still a valid
        # diagnostic document.
        metrics = getattr(self, "transport_metrics", TransportMetrics())
        summary = json.dumps(
            metrics.dictionary(), sort_keys=True, separators=(",", ":")
        )
        atomic_file.write_text(self.work / "transport-metrics.json",
            json.dumps(metrics.dictionary(), indent=2, sort_keys=True)
            + "\n",
            encoding="utf-8",
        )
        self.write_journal_observations()
        return summary

    def write_journal_observations(self) -> None:
        directory = getattr(self, "__dict__", {}).get("observation_directory")
        if directory is None:
            return
        follower = getattr(self, "journal_follower", None)
        if follower is not None:
            self.journal_observations = follower.observation_records()
        if self.journal_observations is not None:
            directory.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(directory / "journal-observations.json",
                json.dumps(self.journal_observations, separators=(",", ":")) + "\n",
                encoding="utf-8",
            )

    def wait_ssh(self) -> None:
        if self.process is None:
            raise RuntimeError("QEMU was not started")
        # The harness's own QMP session is the one client QEMU's socket takes:
        # a capture through a second connection would queue behind it.
        wait_for_ssh(self.process, self.key, self.port, self.work / "known_hosts",
                     watch=BootWatch(console=self.work / "serial.log", evidence=self.work,
                                     qmp=self.qmp_path, session=self.qmp_session))

    @operation_step
    def qmp(
        self,
        execute: str,
        arguments: dict[str, object] | None = None,
        *,
        _profile_category: str | None = None,
    ) -> dict[str, object]:
        check_qmp(self, execute, arguments)
        category = _profile_category or (
            "input_action" if execute == "input-send-event" else "command_execution"
        )
        frame = None
        if execute == "screendump" and arguments is not None:
            filename = arguments.get("filename")
            if isinstance(filename, str):
                frame = Path(filename)
                frame.unlink(missing_ok=True)
        args = getattr(self, "args", None)
        if category == "input_action":
            # The harness already pauses between input packets. A repetition's
            # seeded jitter varies that pause, so what a check assumes about
            # how closely two events arrive is exercised.
            jitter_pause()
        with action_boundary(ActionKind.QMP_SEND) as causal, guest_control_span(
            getattr(args, "mode", "full"),
            category,
        ):
            response = self.qmp_session.execute(execute, arguments)
            causal.outcome = (
                ActionOutcome.REFUSED
                if "error" in response
                else ActionOutcome.ACKNOWLEDGED
            )
        if "error" not in response:
            self._record_qmp_input_state(execute, arguments)
        if frame is not None and "error" not in response:
            frame_id = next_frame_identity()
            with action_boundary(
                ActionKind.ARTIFACT_FRAME, frame_id=frame_id
            ) as artifact:
                publication = event_seconds(SCREENDUMP_READY_SECONDS, "screen publication")
                with bounded_wait(
                    MarginKind.SCREEN_FRAME, publication
                ) as margin:
                    ready = wait_for_complete_screendump(
                        frame,
                        seconds=publication,
                        clock=SYSTEM_CLOCK,
                    )
                    margin.matched = ready
                artifact.outcome = (
                    ActionOutcome.READY if ready else ActionOutcome.DEADLINE
                )
            require(
                ready,
                f"QEMU answered the screendump command, but {frame.name} never "
                f"became a complete PPM; reply={response.get('return')!r}",
                "finish writing each requested screen frame before the harness reads it",
                "inspect the retained QEMU serial log and available host storage",
            )
        return response

    @operation_step
    def qmp_many(
        self,
        commands: list[tuple[str, dict[str, object] | None]],
        *,
        _profile_category: str | None = None,
        _packet_gap: float = 0.0,
    ) -> list[dict[str, object]]:
        for command, arguments in commands:
            check_qmp(self, command, arguments, batched=True)
        if not commands:
            return []
        require(
            all(execute != "screendump" for execute, _arguments in commands),
            "a batched QMP request tried to capture a screen",
            "keep file-producing monitor commands on their individually fenced path",
            "inspect the VM harness caller",
        )
        category = _profile_category or (
            "input_action"
            if all(execute == "input-send-event" for execute, _ in commands)
            else "command_execution"
        )
        args = getattr(self, "args", None)
        if category == "input_action":
            jitter_pause()
        with action_boundary(ActionKind.QMP_SEND) as causal, guest_control_span(
            getattr(args, "mode", "full"),
            category,
            purpose="qmp_batch",
        ) as observation:
            responses = self.qmp_session.execute_many(
                commands, packet_gap=_packet_gap
            )
            assert observation is not None
            observation.outcome = (
                "accepted"
                if all("error" not in response for response in responses)
                else "refused"
            )
            causal.outcome = (
                ActionOutcome.ACKNOWLEDGED
                if all("error" not in response for response in responses)
                else ActionOutcome.REFUSED
            )
            for (execute, arguments), response in zip(commands, responses):
                if "error" not in response:
                    self._record_qmp_input_state(execute, arguments)
            return responses

    _QMP_BUTTON_BITS = {"left": 1, "right": 2, "middle": 4, "side": 0x100}
    _STANDARD_BUTTON_NAMES = frozenset({"left", "right", "middle"})

    def _record_relative_movement(self, delta_x: int, delta_y: int) -> None:
        self.relative_pointer_expected = (
            self.relative_pointer_expected[0] + delta_x,
            self.relative_pointer_expected[1] + delta_y,
        )

    def _record_qmp_input_state(
        self, execute: str, arguments: dict[str, object] | None
    ) -> None:
        if execute != "input-send-event" or not isinstance(arguments, dict):
            return
        if "device" in arguments:
            return
        events = arguments.get("events")
        if not isinstance(events, list):
            return
        dx = dy = 0
        released_buttons: set[str] = set()
        for event in events:
            if not isinstance(event, dict):
                continue
            kind = event.get("type")
            data = event.get("data")
            if not isinstance(data, dict):
                continue
            if kind == "rel":
                axis = data.get("axis")
                value = data.get("value")
                if type(value) is int:
                    if axis == "x":
                        dx += value
                    elif axis == "y":
                        dy += value
            elif kind == "btn":
                button = data.get("button")
                bit = self._QMP_BUTTON_BITS.get(button)
                down = data.get("down")
                if bit is not None and isinstance(down, bool):
                    if down:
                        self.pointer_button_mask = (self.pointer_button_mask or 0) | bit
                        released_buttons.discard(button)
                    else:
                        released_buttons.add(button)
                        if self.pointer_button_mask is not None:
                            self.pointer_button_mask &= ~bit
        if self.pointer_button_mask is None and self._STANDARD_BUTTON_NAMES.issubset(
            released_buttons
        ):
            self.pointer_button_mask = 0
        if dx or dy:
            self._record_relative_movement(dx, dy)

    @operation_step
    def hmp(self, command: str) -> None:
        check_hmp(self, command)
        screendump = hmp_screendump_path(command)
        if screendump is not None:
            # QMP/HMP may reply before QEMU's display worker creates or finishes writing the PPM.
            # Unlink any prior frame first so readiness below proves this command wrote the file
            # rather than reading a stale dump.
            screendump.unlink(missing_ok=True)
        self.transport_metrics.hmp_commands += 1
        self.transport_metrics.hmp_exchanges += 1
        response = self.qmp(
            "human-monitor-command",
            {"command-line": command},
            _profile_category="command_execution",
        )
        require("error" not in response, f"QMP command failed: {response}", "inspect retained VM logs", "rerun make test-all")
        if screendump is not None:
            reply = response.get("return")
            require(
                not (isinstance(reply, str) and reply.lstrip().startswith("Error:")),
                f"QEMU rejected the screendump command for {screendump.name}: monitor reply={reply!r}",
                "pass an existing display device and writable frame path to screendump",
                "inspect the retained QEMU monitor command and device topology",
            )
            frame_id = next_frame_identity()
            with action_boundary(
                ActionKind.ARTIFACT_FRAME, frame_id=frame_id
            ) as artifact:
                publication = event_seconds(SCREENDUMP_READY_SECONDS, "screen publication")
                with bounded_wait(
                    MarginKind.SCREEN_FRAME, publication
                ) as margin:
                    ready = wait_for_complete_screendump(
                        screendump,
                        seconds=publication,
                        clock=SYSTEM_CLOCK,
                    )
                    margin.matched = ready
                artifact.outcome = (
                    ActionOutcome.READY if ready else ActionOutcome.DEADLINE
                )
            require(
                ready,
                f"QEMU answered the screendump command, but {screendump.name} never "
                f"became a complete PPM; monitor reply={response.get('return')!r}",
                "finish writing each requested screen frame before the harness reads it",
                "inspect the retained QEMU serial log and available host storage",
            )

    def pointer_button_release_is_acknowledged(self, evdev_code: int) -> bool:
        qemu_bit = {0x110: 1, 0x111: 2, 0x112: 4, 0x113: 0x100}.get(evdev_code)
        if (
            qemu_bit is None
            or self.pointer_button_mask is None
            or self.pointer_button_mask & qemu_bit
        ):
            return False
        follower = self.input_state_follower
        if follower is None:
            return False
        return follower.acknowledged_state(evdev_code) == (True, False)

    def await_guest_poweroff(self, timeout: float | None = None) -> None:
        """
        Send no SSH or QMP commands after the final user choice, as either would race the guest
        tearing down.
        Because QEMU runs with `-no-reboot`, a clean process exit is the host-observable proof of
        `systemctl poweroff`.
        """
        require(
            self.process is not None,
            "the polite-shutdown check has no QEMU process to wait for",
            "start the VM before exercising its desktop",
            "inspect the retained VM serial log",
        )
        assert self.process is not None
        timed_out: subprocess.TimeoutExpired | None = None
        with action_boundary(ActionKind.DEADLINE) as causal, guest_control_span(
            self.args.mode,
            "journal_probe_wait",
        ):
            # Inside an operation the wait takes what is left of it; outside one, a stall budget reported as a stall.
            nominal = GUEST_POWEROFF_SECONDS if timeout is None else timeout
            budget = event_seconds(nominal, "guest poweroff")
            stall = timeout_report("the guest's poweroff", nominal, budget) if current_deadline() is None else None
            try:
                self.process.wait(timeout=budget)
                causal.outcome = ActionOutcome.COMPLETED
            except subprocess.TimeoutExpired as error:
                timed_out = error
                causal.outcome = ActionOutcome.DEADLINE
        if timed_out is not None:
            raise RuntimeError(
                "the accepted polite shutdown never powered off the guest"
                + ("; " + stall if stall else "")
            ) from timed_out
        require(
            self.process.returncode == 0,
            f"QEMU exited with {self.process.returncode} after polite shutdown",
            "inspect the final session directive and guest poweroff path",
            "inspect the retained VM serial log",
        )
        self._poweroff_evidence = {
            "pid": self.process.pid,
            "incarnation": self._qemu_incarnation,
            "exit_status": self.process.returncode,
        }

    def stop(self) -> None:
        with guest_control_span(self.args.mode, "connection_setup"):
            self._stop()

    def _stop(self) -> None:
        errors = []
        try:
            try:
                follower_error = self._close_observers()
                if follower_error is not None:
                    errors.append(follower_error)
            except BaseException as error:
                errors.append(error)
            try:
                self.record_drive_writes()
            except BaseException as error:
                errors.append(error)
            try:
                if self.process is not None and self.process.poll() is None:
                    try:
                        self.qmp("quit")
                        self.process.wait(timeout=20)
                    except Exception:
                        if self.process.poll() is None:
                            self.process.kill()
                        # The case's operation has ended; QEMU's exit after SIGKILL is the event, but a QEMU stuck
                        # in uninterruptible sleep never gives it: a stall budget, and its expiry says so.
                        budget = dilated(QEMU_EXIT_SECONDS)
                        try:
                            self.process.wait(timeout=budget)
                        except subprocess.TimeoutExpired as stalled:
                            raise RuntimeError(timeout_report(
                                "QEMU's exit after SIGKILL", QEMU_EXIT_SECONDS, budget)) from stalled
            except BaseException as error:
                errors.append(error)
            finally:
                if self.process is not None:
                    unregister_guest_pid(self.process.pid)
            # Each retained owner checks its own exact Popen birth. A changed
            # Guest.process, observer failure or another owner cannot donate
            # exit proof or prevent an independently safe retirement attempt.
            from .emulator_devices import EmulatorDeviceOwner
            from .transfer_emulator import TransferDeviceOwner
            for owner in getattr(self, "_emulator_device_owners", ()):
                try:
                    if type(owner) not in (EmulatorDeviceOwner, TransferDeviceOwner):
                        raise TypeError("the Guest retained an invalid emulator device owner")
                    owner.after_emulator_exit()
                except BaseException as error:
                    errors.append(error)
        finally:
            for resource in (self.qmp_session, self.ssh_transport, self.serial):
                try:
                    resource.close()
                except BaseException as error:
                    errors.append(error)
            self.ssh_transport_active = False
            try:
                shutil.rmtree(self.control_directory, ignore_errors=True)
            except BaseException as error:
                errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]

    def record_drive_writes(self) -> None:
        """Record drive writes once for this QEMU incarnation via one bounded monitor exchange;
        observation-only and never fails (exited QEMU is recorded as unobserved).
        """
        from . import drive_writes

        try:
            process = getattr(self, "process", None)
            incarnation = getattr(self, "_qemu_incarnation", 0)
            if process is None or getattr(self, "_drive_writes_recorded", 0) == incarnation:
                return
            self._drive_writes_recorded = incarnation
            drives, unobserved = None, drive_writes.EXITED
            if process.poll() is None:
                unobserved = drive_writes.UNANSWERED
                try:
                    drives = drive_writes.drives_from_blockstats(self.qmp_session.execute("query-blockstats"))
                except Exception:
                    drives = None
            overlay = getattr(self, "_overlay", None)
            document = drive_writes.run_document(
                getattr(getattr(self, "args", None), "mode", "unknown"),
                tuple(getattr(self, "planned_cases", ())), incarnation, drives, unobserved,
                None if overlay is None else drive_writes.overlay_document(*overlay))
            drive_writes.record(document, work=getattr(self, "work", None))
            print(drive_writes.summary_line(document), flush=True)
        except Exception:
            return

    def _capture_through_output_share(self, evidence: dict[str, str], directory: Path) -> None:
        """
        Batch all evidence commands into one guest script writing to `output_share` instead of
        separate SSH round-trips.
        Timed-out commands are recorded as incomplete, and the streamed journal remains intact
        regardless.
        """
        assert self.output_share is not None
        capture = self.output_share / f"capture-{time.monotonic_ns()}"
        capture.mkdir()
        guest = f"{GUEST_OUTPUT}/{capture.name}"
        lines = ["#!/bin/sh"]
        for index, command in enumerate(evidence.values()):
            lines.append(f"timeout {EVIDENCE_COMMAND_SECONDS} sh -c {shlex.quote(command)} "
                         f"> {guest}/{index}.out 2> {guest}/{index}.err; echo $? > {guest}/{index}.status")  # atomic-write: exempt the host reads these only after the ssh running this script returned
        atomic_file.write_text(capture / "capture.sh", "\n".join(lines) + "\n", encoding="utf-8")
        failure = None
        try:
            self.ssh(f"sh {guest}/capture.sh", check=False)
        except Exception as error:
            failure = error
        for index, name in enumerate(evidence):
            try:
                status = int((capture / f"{index}.status").read_text().strip())
                write_evidence(directory / name, status,
                               (capture / f"{index}.out").read_text(encoding="utf-8", errors="replace"),
                               (capture / f"{index}.err").read_text(encoding="utf-8", errors="replace"))
            except (OSError, ValueError):
                atomic_file.write_text(directory / name,
                    f"evidence collection failed: {failure or 'the guest never finished this command'}\n",
                    encoding="utf-8")
        shutil.rmtree(capture, ignore_errors=True)

    def capture_failure(self, directory: Path | None = None) -> None:
        """
        Collect guest-side failure evidence into `directory` (defaulting to `self.work`).
        Repeated cases pass per-repetition directories so later repetitions never overwrite a
        failing repetition's journal, process state, or frames.
        """
        evidence_directory = self.work if directory is None else directory
        if self.process is None or self.process.poll() is not None:
            self.write_transport_metrics()
            return
        from .display_manager_owner import login_evidence_command
        evidence = {
            "unit-status.txt": "sudo systemctl status seeddesk-login@seedtest.service --no-pager -l",
            "unit-properties.txt": "sudo /opt/seeddesk/account-session show --no-pager",
            "login-preparation.txt": "sudo systemctl status seeddesk-login-preparer.socket 'seeddesk-login-preparer@*' --no-pager -l; sudo journalctl -b -u seeddesk-login-preparer.socket -u 'seeddesk-login-preparer@*' --no-pager -o short-precise; sudo ls -ld /run/seeddesk-login /run/seeddesk-login/display-manager /run/seeddesk/login-session /run/seeddesk/running-v1",
            "background-unit.txt": "sudo systemctl status seeddesk-background-work.service --no-pager -l; sudo systemctl show seeddesk-background-work.service --no-pager",
            "background-cgroup.txt": "sudo find /sys/fs/cgroup -maxdepth 3 -type d -name 'seeddesk-background*' -print; for group in /sys/fs/cgroup/seeddesk-background-work.service /sys/fs/cgroup/system.slice/seeddesk-background-work.service; do if test -d \"$group\"; then echo \"$group\"; sudo cat \"$group/cpu.idle\" \"$group/cpu.max\" \"$group/cpuset.cpus.effective\" \"$group/cgroup.events\" \"$group/io.weight\" \"$group/memory.high\" \"$group/cgroup.subtree_control\"; sudo find \"$group\" -name cgroup.procs -printf '%p %u\\n' -exec cat {} \\;; fi; done",
            "journal.txt": "sudo journalctl -t seeddesk --no-pager -o short-precise",
            "display-manager.txt": (
                "sudo journalctl -b -u lightdm.service --no-pager -o short-precise; "
                "sudo sh -c 'for log in /var/log/lightdm/*.log; do printf \"\\n--- %s ---\\n\" \"$log\"; cat \"$log\"; done'"
            ),
            # Capture `journalctl -k` explicitly for silent worker deaths (segfault, OOM kill,
            # external signal).
            # The display-confirmation worker crash left nothing in the seeddesk journal or
            # coredumps, and serial console stops carrying kernel logs after boot.
            "kernel.txt": "sudo journalctl -k -b --no-pager -o short-precise",
            "journal-recent.txt": "sudo journalctl -b --no-pager -o short-precise -n 600",
            # Capture the session performance snapshot and 256 KiB tail (`262144`) per
            # `docs/agents/reference/PERFORMANCE.md`.
            # Diagnoses which broker phase, output, or desktop generation stalled when a worker
            # stops answering mid-trial.
            "performance.txt": (
                locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json 2>/dev/null; echo; "
                "tail -c 262144 @PERFORMANCE_DIRECTORY@/history.jsonl 2>/dev/null")
            ),
            "coredumps.txt": "sudo coredumpctl list --no-pager",
            "guest-devices.txt": "cat /sys/class/tty/tty0/active; ls -l /dev/dri /dev/input; find /sys/class/drm -maxdepth 2 -name status -print -exec cat {} \\;",
            "target-vt-occupants.txt": (
                "printf '%s\\n' '--- active tty ---'; cat /sys/class/tty/tty0/active; "
                "printf '%s\\n' '--- tty9 users ---'; "
                "sudo fuser -v /dev/tty9 2>&1 || true; "
                "printf '%s\\n' '--- process snapshot ---'; "
                "ps -eo pid,ppid,sid,tty,stat,comm,args --sort=pid"
            ),
            "guest-storage.txt": locations.expand("df -h /; du -sh @PRIVATE_ROOT@ 2>/dev/null || true"),
            "artifact-exec.txt": locations.expand("findmnt -T @ARTIFACT_DIRECTORY@; ls -la @ARTIFACT_DIRECTORY@; ldd @BROKER_PATH@"),
            "host-desktop-after-failure.txt": (
                "cat /sys/class/tty/tty0/active; "
                f"systemctl status {HOST_DESKTOP_SERVICE} --no-pager -l; "
                "loginctl list-sessions --no-legend --no-pager; "
                "for id in $(loginctl list-sessions --no-legend --no-pager | awk '{print $1}'); do "
                "printf '\\n--- %s ---\\n' \"$id\"; loginctl show-session \"$id\"; done; "
                "printf '\\n--- weston processes ---\\n'; pgrep -a weston || true; "
                "for pid in $(pgrep -x weston); do printf '\\n--- /proc/%s/cgroup ---\\n' \"$pid\"; "
                "cat \"/proc/$pid/cgroup\"; done; "
                f"printf '\\n--- host Weston log ---\\n'; cat {HOST_DESKTOP_LOG} 2>/dev/null || true"
            ),
            "graphics-startup-inventory.txt": (
                "{ printf '\\n--- Vulkan ICD manifests ---\\n'; "
                "for directory in /usr/share/vulkan/icd.d /etc/vulkan/icd.d; do "
                "if test -d \"$directory\"; then "
                "find \"$directory\" -maxdepth 1 -type f -print -exec cat {} \\;; fi; done; "
                "printf '\\n--- declared graphics packages ---\\n'; "
                "if command -v pacman; then pacman -Q mesa vulkan-icd-loader vulkan-swrast vulkan-tools; "
                "elif command -v rpm && { test -s /usr/lib/sysimage/rpm/rpmdb.sqlite || test -s /var/lib/rpm/rpmdb.sqlite || test -s /var/lib/rpm/Packages; }; then "
                "rpm -q vulkan-loader mesa-vulkan-drivers vulkan-tools mesa-libEGL mesa-dri-drivers; "
                "elif command -v dpkg-query; then "
                "dpkg-query -W libvulkan1 mesa-vulkan-drivers vulkan-tools libegl-mesa0 libgl1-mesa-dri; "
                "else printf '%s\\n' 'No supported package query is available'; fi; "
                "printf '\\n--- available Vulkan adapters ---\\n'; "
                "if command -v vulkaninfo; then vulkaninfo --summary; fi; "
                "printf '\\n--- guest CPUs and memory ---\\n'; nproc; cat /proc/cpuinfo /proc/meminfo; "
                "printf '\\n--- cgroup resource limits ---\\n'; cat /proc/self/cgroup; "
                "for limit in cpu.max cpu.weight cpuset.cpus.effective memory.high memory.max; do "
                "find /sys/fs/cgroup -maxdepth 3 -name \"$limit\" -print -exec cat {} \\;; done; "
                "} 2>&1 | head -c 262144"
            ),
            "generation-publication-state.json": publication_state_command(),
            "renderer-journal.json": renderer_journal_command(),
            "display-manager-login-evidence.json": login_evidence_command(),
        }
        output_share = getattr(self, "output_share", None)
        if output_share is not None and output_share.is_dir():
            self._capture_through_output_share(evidence, evidence_directory)
        else:
            for name, command in evidence.items():
                try:
                    result = self.ssh(command, check=False)
                    write_evidence(evidence_directory / name, result.returncode, result.stdout, result.stderr)
                except Exception as error:
                    atomic_file.write_text(evidence_directory / name, f"evidence collection failed: {error}\n", encoding="utf-8")
        # Dump display framebuffers (`GRAPHICS_VM_MODES`) on failure because most checks—especially
        # keyboard/pointer tests—do not retain frames otherwise.
        # Headless guests without a display device are skipped.
        if getattr(self.args, "mode", None) in GRAPHICS_VM_MODES:
            displays = [("failure-display0.ppm", "")]
            if getattr(self, "graphics_output_count", 2) >= 2:
                displays.append(("failure-display1.ppm", SECOND_DISPLAY_DEVICE))
            for leaf, device in displays:
                frame = evidence_directory / leaf
                try:
                    self.hmp(f"screendump {frame}{f' {device}' if device else ''}")
                except Exception as error:
                    atomic_file.write_text(evidence_directory / f"{leaf}.txt",
                        f"screen capture failed: {error}\n", encoding="utf-8"
                    )
        self.write_transport_metrics()
