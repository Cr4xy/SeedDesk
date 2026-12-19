"""
Diagnostic snapshot repetition: pays prerequisite closure once, then restores before each seeded
trial without creating acceptance proof.
Detaches host transports around savevm/loadvm, re-baselines observers and input state, and fails
invalid if boot/PID/activation/backwards-uptime proof fails.
"""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
import hashlib
import json
import math
import os
import random
import secrets
import shutil
import stat
import sys
import time
from time import clock_gettime_ns
from typing import TYPE_CHECKING

import job_trace
from host_pressure import dilated, dilation

from .configuration import ROOT
from .core import require_background_work_process_priority
from .margins import MarginLedger, recording_margins, rolled_up
from .scenario_graph import VmFixture, VmRepetition, VmRepetitionPlan, VM_FIXTURE_SPECS, vm_case_identity
from .fixture_values import FrozenFixtures
from .scheduling import RepetitionJitter, active_jitter, injecting_jitter, jitter_pause, jitter_seconds
import atomic_file
import private_directories

if TYPE_CHECKING:  # pragma: no cover - imports for annotations only
    from .guest import Guest


# Where a completed repetition run keeps its records. `work` is deleted when a
# layer passes, and the whole point of the record is that a passing run's
# margins remain readable.
REPETITION_ROOT = ROOT / ".artifacts" / "vm-repetitions"

# Cap per invocation: the admission lane uses 5, while 64 allows hand-driven soaks without turning a
# diagnostic run unbounded.
MAX_REPETITIONS = 64

# Writing a multi-gigabyte guest's RAM into the qcow2 overlay, and reading it
# back, are the two operations in this module that are genuinely slow. Both
# are stretched by host pressure like every other budget the harness writes.
SNAPSHOT_SECONDS = 300.0

# Fixed post-restore settle window for clock-discontinuity catch-up; intentionally not dilated by
# host pressure since nothing should happen during it.
RESTORE_QUIET_SECONDS = 0.75

MAX_DETAIL_CHARACTERS = 4096

_SNAPSHOT_TAG = "seeddesk-repetition"


class RestoreFailure(RuntimeError):
    """The guest could not be shown to have returned to its snapshot."""


@dataclass(frozen=True)
class MachineProfile:
    """Narrows QEMU process CPU affinity rather than using root-only cgroup CPU quotas (read-only in
    gate sandboxes); `host_cpus=0` keeps all allowed CPUs.
    """

    name: str
    host_cpus: int = 0
    jitter_milliseconds: int = 0

    def __post_init__(self) -> None:
        if (type(self.host_cpus) is not int or type(self.jitter_milliseconds) is not int
                or self.host_cpus < 0 or self.jitter_milliseconds < 0):
            raise ValueError("a machine profile declares nonnegative integer capacity")

    def dictionary(self) -> dict[str, object]:
        return {
            "name": self.name,
            "host_cpus": self.host_cpus,
            "jitter_milliseconds": self.jitter_milliseconds,
        }


MACHINE_PROFILES: dict[str, MachineProfile] = {
    # The machine the host happened to hand out, with nothing added. The
    # comparison every other profile is read against.
    "inherited": MachineProfile("inherited"),
    # Two vCPUs contending for one host CPU. What a check assumes about how
    # promptly the guest answers is what this profile finds.
    "narrow": MachineProfile("narrow", host_cpus=1),
    # Full capacity, with seeded delays at the shared scheduling boundaries.
    # Timing observers preserve sleeps; legacy direct waits do not gain hidden
    # perturbations merely because observation is enabled.
    "paced": MachineProfile("paced", jitter_milliseconds=10),
    "narrow-paced": MachineProfile("narrow-paced", host_cpus=1, jitter_milliseconds=10),
}

DEFAULT_MACHINE_PROFILE = "inherited"


def derived_seed(root: str, index: int) -> str:
    """Folds the trial index into a hash rather than advancing a stateful stream so a single trial
    (e.g. `--repeat 1 --repetition-first 7`) is directly reproducible.
    """

    digest = hashlib.blake2b(
        f"{root}/{index}".encode("utf-8"), digest_size=16
    ).hexdigest()
    return digest


def cpu_list(cpus: frozenset[int] | tuple[int, ...]) -> str:
    """Formats CPUs in kernel `cpuset.cpus` compact range notation for readability across many cores
    and direct comparison with `cpuset.cpus.effective`.
    """

    ordered = sorted(cpus)
    if not ordered:
        return ""
    ranges: list[tuple[int, int]] = []
    for cpu in ordered:
        if ranges and cpu == ranges[-1][1] + 1:
            ranges[-1] = (ranges[-1][0], cpu)
        else:
            ranges.append((cpu, cpu))
    return ",".join(
        str(first) if first == last else f"{first}-{last}"
        for first, last in ranges
    )


def _thread_ids(pid: int) -> tuple[int, ...]:
    try:
        return tuple(
            int(entry) for entry in os.listdir(f"/proc/{pid}/task") if entry.isdigit()
        )
    except OSError as error:
        raise RestoreFailure(
            f"the guest process {pid} no longer has readable threads: {error}"
        ) from error


def _thread_affinity(pid: int) -> dict[int, frozenset[int]]:
    affinity: dict[int, frozenset[int]] = {}
    for thread in _thread_ids(pid):
        try:
            affinity[thread] = frozenset(os.sched_getaffinity(thread))
        except (OSError, ProcessLookupError):
            # A worker thread that finished between listing and reading is
            # not evidence about the profile; the next pass sees the truth.
            continue
    return affinity


def apply_machine_profile(
    profile: MachineProfile, pid: int, permitted: frozenset[int], seed: str
) -> frozenset[int]:
    """Narrows the guest process to a subset of `permitted` CPUs, so a profile can only reduce
    capacity and never widen the shared background policy.
    """

    if not permitted:
        raise RestoreFailure("the guest process is allowed no CPU at all")
    if profile.host_cpus <= 0 or profile.host_cpus >= len(permitted):
        chosen = permitted
    else:
        chooser = random.Random(f"{seed}/cpus")
        chosen = frozenset(chooser.sample(sorted(permitted), profile.host_cpus))
    if not chosen <= permitted:
        raise RestoreFailure(
            "a machine profile tried to widen the guest beyond its allowed CPUs"
        )
    # Twice: a thread QEMU starts during the first pass, from one the pass had
    # not narrowed yet, is born outside the set; every later one is born in it.
    for _attempt in range(2):
        for thread in _thread_ids(pid):
            try:
                os.sched_setaffinity(thread, chosen)
            except (OSError, ProcessLookupError):
                continue
        observed = _thread_affinity(pid)
        if observed and all(value == chosen for value in observed.values()):
            # The profile must sit inside the shared policy rather than
            # replace it: prove the process is still the enrolled, idle-class,
            # correctly niced background worker it was before.
            require_background_work_process_priority(pid)
            return chosen
    raise RestoreFailure(
        "the guest process kept threads outside the declared CPU set "
        f"{cpu_list(chosen)}"
    )


@dataclass(frozen=True)
class GuestFingerprint:

    boot: str
    uptime_seconds: float
    seeddesk_state: str
    seeddesk_main_pid: str
    seeddesk_activated: str
    seeddesk_start_ticks: str = "0"

    @classmethod
    def from_probe(cls, probe):
        boot, state, pid, ticks, activated = probe["identity"]
        return cls(hashlib.blake2b(boot.encode(), digest_size=8).hexdigest(),
                   probe["uptime_after_ns"] / 1e9, state, pid, activated, ticks)

    def identity(self):
        return self.boot, self.seeddesk_state, self.seeddesk_main_pid, self.seeddesk_start_ticks, self.seeddesk_activated

    # `systemctl show` outputs properties alphabetically rather than in requested order; reading by
    # name avoids `--value` field shifts (which once read ActiveState as MainPID).
    _SERVICE_PROPERTIES = ("ActiveState", "MainPID", "ActiveEnterTimestampMonotonic")
    _PROBE = (
        "cat /proc/sys/kernel/random/boot_id; "
        "cut -d' ' -f1 /proc/uptime; "
        "/opt/seeddesk/account-session show "
        + " ".join(f"-p {name}" for name in _SERVICE_PROPERTIES)
    )

    @classmethod
    def read(cls, guest: Guest) -> GuestFingerprint:
        answer = guest.ssh(cls._PROBE, retry_read_only_transport=True)
        lines = [line.strip() for line in answer.stdout.splitlines()]
        if len(lines) < 2 + len(cls._SERVICE_PROPERTIES):
            raise RestoreFailure(
                f"the guest answered an unreadable state probe: {lines!r}"
            )
        try:
            uptime = float(lines[1])
        except ValueError as error:
            raise RestoreFailure(
                f"the guest reported an unreadable uptime {lines[1]!r}"
            ) from error
        properties: dict[str, str] = {}
        for line in lines[2:]:
            name, separator, value = line.partition("=")
            if separator and name in cls._SERVICE_PROPERTIES:
                properties[name] = value
        missing = [name for name in cls._SERVICE_PROPERTIES if name not in properties]
        if missing:
            raise RestoreFailure(
                f"the guest did not report its session {missing}: {lines[2:]!r}"
            )
        return cls(
            # A boot ID is a random per-boot value; only its digest is kept,
            # because the record beside it must stay content-free.
            boot=hashlib.blake2b(
                lines[0].encode("utf-8"), digest_size=8
            ).hexdigest(),
            uptime_seconds=uptime,
            seeddesk_state=properties["ActiveState"],
            seeddesk_main_pid=properties["MainPID"],
            seeddesk_activated=properties["ActiveEnterTimestampMonotonic"],
        )

    def restored_from(self, snapshot: GuestFingerprint, *, slack: float) -> str | None:

        if self.boot != snapshot.boot:
            return "the guest rebooted rather than returning to its snapshot"
        if self.seeddesk_state != snapshot.seeddesk_state:
            return (
                f"SeedDesk is {self.seeddesk_state!r} where the snapshot recorded "
                f"{snapshot.seeddesk_state!r}"
            )
        if self.seeddesk_main_pid != snapshot.seeddesk_main_pid:
            return (
                f"SeedDesk runs as process {self.seeddesk_main_pid} where the "
                f"snapshot recorded {snapshot.seeddesk_main_pid}"
            )
        if self.seeddesk_activated != snapshot.seeddesk_activated:
            return "the SeedDesk session was activated again after the snapshot"
        if self.seeddesk_start_ticks != snapshot.seeddesk_start_ticks:
            return "the SeedDesk process incarnation changed after the snapshot"
        if self.uptime_seconds > snapshot.uptime_seconds + slack:
            return (
                f"the guest has been up {self.uptime_seconds:.1f} seconds, past "
                f"the {snapshot.uptime_seconds:.1f} the snapshot recorded: it "
                "kept running rather than going back"
            )
        if self.uptime_seconds < snapshot.uptime_seconds - slack:
            return (
                f"the guest has been up {self.uptime_seconds:.1f} seconds, before "
                f"the {snapshot.uptime_seconds:.1f} the snapshot recorded"
            )
        return None

    def dictionary(self) -> dict[str, object]:
        return {
            "boot": self.boot,
            "uptime_seconds": round(self.uptime_seconds, 2),
            "seeddesk_state": self.seeddesk_state,
            "seeddesk_main_pid": self.seeddesk_main_pid,
            "seeddesk_activated_monotonic": self.seeddesk_activated,
            "seeddesk_start_ticks": self.seeddesk_start_ticks,
        }


def _monitor(guest: Guest, command: str, *, seconds: float) -> None:
    """QMP `human-monitor-command` reports refused `savevm`/`loadvm`/`delvm` as plain text in
    `return` with no QMP `error` member, so any non-empty reply must fail.
    """

    budget = dilated(seconds)
    with guest.qmp_session.extended_timeout(budget):
        response = guest.qmp("human-monitor-command", {"command-line": command})
    if "error" in response:
        raise RestoreFailure(f"QEMU refused {command!r}: {response['error']}")
    answer = response.get("return")
    if not isinstance(answer, str):
        raise RestoreFailure(f"QEMU answered {command!r} with {answer!r}")
    if answer.strip():
        raise RestoreFailure(f"QEMU answered {command!r} with {answer.strip()}")


class GuestSnapshot:
    """Manages one saved guest snapshot: success publishes a new observation epoch, while failure
    retires all transports and the QEMU process so no partial restore escapes.
    """

    def __init__(self, guest: Guest, *, tag: str = _SNAPSHOT_TAG,
                 restart_powered_off: bool = False, fixture_digest: str = "") -> None:
        self.guest = guest
        self.nonce = secrets.token_hex(16)
        self.tag = tag + "-" + self.nonce
        self.fixture_digest = fixture_digest
        self.manifest = ""
        self.fingerprint: GuestFingerprint | None = None
        self.permitted_cpus: frozenset[int] = frozenset()
        self.applied_cpus: frozenset[int] = frozenset()
        self.uptime_interval = (0.0, 0.0)
        self.uptime_interval_ns = (0, 0)
        self.capture_bounds: dict[str, float] = {}
        self.restore_bounds: dict[str, float] = {}
        self._input_state: tuple[set[str], int | None] | None = None
        self._captured = False
        self.restart_powered_off = restart_powered_off
        self._challenge = self.nonce

    def _require_live_process(self) -> int:
        process = self.guest.process
        if process is None or process.poll() is not None:
            raise RestoreFailure("the QEMU process is gone, so there is nothing to snapshot or restore into")
        return process.pid

    @contextmanager
    def _detached(self) -> Iterator[None]:
        self.guest.detach_host_transports()
        try:
            yield
        finally:
            self.guest.attach_host_transports()

    def _probe(self, *, challenge=None, write=False):
        expected = self.nonce if challenge is None else challenge
        state = self.guest.snapshot_state(self.nonce, self.manifest, expected, write=write)
        if state.get("marker") != {"snapshot": self.nonce, "manifest": self.manifest, "challenge": expected}:
            raise RestoreFailure("the guest did not restore its saved memory challenge")
        return state

    def _rotate_challenge(self):
        self._challenge = secrets.token_hex(16)
        return self._probe(challenge=self._challenge, write=True)

    def capture(self) -> GuestFingerprint:
        """Saves once under an owned stop fence and resumes once; any failure retires the guest so
        no unvalidated partial capture escapes.
        """
        pid = self._require_live_process()
        self.permitted_cpus = frozenset(os.sched_getaffinity(pid))
        self._input_state = (set(self.guest.held_keys), self.guest.pointer_button_mask)
        self.manifest = hashlib.sha256(json.dumps({
            "snapshot": self.nonce, "fixtures": self.fixture_digest,
            "input": [sorted(self._input_state[0]), self._input_state[1]],
            "devices": [identity for _path, identity in getattr(self.guest, "_qemu_files", ())],
        }, sort_keys=True).encode()).hexdigest()
        self.capture_bounds["started"] = time.monotonic()
        try:
            before = self._probe(write=True)
            self.guest.detach_host_transports()
            pause = self.guest.pause_for_snapshot()
            self.capture_bounds["paused"] = time.monotonic()
            _monitor(self.guest, f"savevm {self.tag}", seconds=SNAPSHOT_SECONDS)
            self.guest.require_snapshot_paused(pause)
            self.capture_bounds["resume_started"] = time.monotonic()
            self.guest.resume_snapshot(pause)
            self.guest.attach_host_transports(publish=False)
            after = self._probe()
            left, right = GuestFingerprint.from_probe(before), GuestFingerprint.from_probe(after)
            if left.identity() != right.identity():
                raise RestoreFailure("guest identity changed across the paused snapshot capture bracket")
            if after["uptime_after_ns"] < before["uptime_before_ns"]:
                raise RestoreFailure("guest monotonic time went backwards across snapshot capture")
            self.uptime_interval_ns = (before["uptime_before_ns"], after["uptime_after_ns"])
            self.uptime_interval = tuple(value / 1e9 for value in self.uptime_interval_ns)
            self.fingerprint = left
            challenge = self._rotate_challenge()
            if GuestFingerprint.from_probe(challenge).identity() != left.identity():
                raise RestoreFailure("guest identity changed before snapshot capture publication")
            self.capture_bounds["finished"] = time.monotonic()
            self._captured = True
            self.guest.publish_observations()
            return left
        except BaseException as error:
            self._abandon_restart(error)
            raise

    def restore(self, *, profile: MachineProfile | None = None, seed: str = "", prelaunch: bool = False) -> GuestFingerprint:
        if not self._captured or self.fingerprint is None:
            raise RestoreFailure("no snapshot has been captured to restore")
        restored_at = time.monotonic()
        self.restore_bounds = {"started": restored_at}
        process = self.guest.process
        restarting = process is not None and process.poll() is not None
        try:
            if restarting and self.restart_powered_off:
                self.guest.restart_after_poweroff()
                self.guest.wait_qmp_ready()
                # QEMU preserves a fresh -S process's prelaunch runstate
                # across loadvm. Carry its owned stop fence through the load;
                # the memory challenge separately proves what was restored.
                pause = self.guest.pause_for_snapshot(allow_prelaunch=True)
            else:
                self._require_live_process()
                self.guest.detach_host_transports()
                pause = self.guest.pause_for_snapshot(allow_prelaunch=prelaunch)
            _monitor(self.guest, f"loadvm {self.tag}", seconds=SNAPSHOT_SECONDS)
            self.guest.require_snapshot_paused(pause)
            pid = self._require_live_process()
            permitted = self.permitted_now()
            self.applied_cpus = (apply_machine_profile(profile, pid, permitted, seed)
                                 if profile is not None else permitted)
            assert self._input_state is not None
            held, mask = self._input_state
            self.guest.held_keys = set(held)
            self.guest.pointer_button_mask = mask
            self.restore_bounds["resume_started"] = time.monotonic()
            self.guest.resume_snapshot(pause)
            self.guest.attach_host_transports(publish=False)
            # A live machine still carrying the previous challenge is not a
            # restored world, even if its PID and uptime look plausible.
            probe = self._probe()
            self._require_identity(probe, restored_at)
            self._rotate_challenge()
            settled = self._settle(restored_at)
            self.restore_bounds["validated"] = time.monotonic()
            self.guest.publish_observations()
            return settled
        except BaseException as error:
            self._abandon_restart(error)
            raise

    def permitted_now(self) -> frozenset[int]:
        """Intersects captured CPUs with `sched_getaffinity(0)` because Task Manager Dedicated cores
        dynamically removes/restores cgroup cores mid-run, preventing false kernel rejections while
        never widening past capture.
        """
        return self.permitted_cpus & frozenset(os.sched_getaffinity(0))

    def _abandon_restart(self, error: BaseException) -> None:
        try:
            self.guest.abandon_snapshot_restart()
        except BaseException as cleanup:
            error.add_note(f"snapshot cleanup also failed: {type(cleanup).__name__}: {cleanup}")

    def _require_identity(self, probe, restored_at):
        observed = GuestFingerprint.from_probe(probe)
        assert self.fingerprint is not None
        if observed.identity() != self.fingerprint.identity():
            reason = observed.restored_from(self.fingerprint, slack=float("inf"))
            raise RestoreFailure(reason or "the restored guest identity changed")
        low, high = self.uptime_interval_ns
        # Preserve the integer CLOCK_BOOTTIME lower endpoint. Elapsed host
        # time can only extend the upper endpoint; ceil covers float rounding.
        elapsed_ns = math.ceil((time.monotonic() - restored_at) * 1e9)
        if probe["uptime_before_ns"] < low:
            raise RestoreFailure("the restored guest uptime precedes its captured interval")
        if probe["uptime_after_ns"] > high + elapsed_ns:
            raise RestoreFailure("the guest kept running rather than going back to its captured interval")
        return observed

    def _settle(self, restored_at: float) -> GuestFingerprint:
        # Identity was already established by the nonce and saved-state
        # bracket. Keep ordinary desktop readiness and quiet-window evidence.
        assert self.fingerprint is not None
        if self.fingerprint.seeddesk_state == "active":
            self.guest.observe_desktop()
        time.sleep(RESTORE_QUIET_SECONDS)
        try:
            return self._require_identity(self._probe(challenge=self._challenge), restored_at)
        except RestoreFailure as error:
            raise RestoreFailure(f"the restored guest did not stay settled: {error}") from error

    def evidence(self):
        return {"manifest": self.manifest, "fixtures": self.fixture_digest,
                "uptime_interval_ns": list(self.uptime_interval_ns),
                "capture_host_monotonic": dict(self.capture_bounds)}

    def discard(self) -> None:
        if not self._captured:
            return
        self._captured = False
        if self.guest.process is None or self.guest.process.poll() is not None:
            # A terminal case left no monitor. The run owns this disposable
            # overlay, whose deletion also removes its internal snapshot.
            return
        try:
            with self._detached():
                _monitor(self.guest, f"delvm {self.tag}", seconds=SNAPSHOT_SECONDS)
        except Exception:
            # The overlay is deleted with the run. Failing to tidy it is never
            # the reason a diagnostic reports anything.
            pass


def _validate_repetition_indices(repetitions: int, first_index: int) -> None:
    if type(repetitions) is not int or not 1 <= repetitions <= MAX_REPETITIONS:
        raise ValueError(
            f"a VM repetition count must be between 1 and {MAX_REPETITIONS}"
        )
    if type(first_index) is not int or not 1 <= first_index <= MAX_REPETITIONS:
        raise ValueError(
            f"a first repetition index must be between 1 and {MAX_REPETITIONS}"
        )


@dataclass(frozen=True)
class RepetitionRequest:

    repetitions: int
    first_index: int
    profile: MachineProfile | None
    seed: str
    profile_plan: tuple[tuple[MachineProfile, int], ...] | None = None

    def __post_init__(self) -> None:
        _validate_repetition_indices(self.repetitions, self.first_index)
        if self.profile_plan is None:
            if not isinstance(self.profile, MachineProfile):
                raise ValueError("a repetition request must declare its machine profile")
            return
        if self.profile is not None:
            raise ValueError("a single profile and a profile plan are mutually exclusive")
        if (type(self.profile_plan) is not tuple
                or not 1 <= len(self.profile_plan) <= MAX_REPETITIONS):
            raise ValueError("a repetition profile plan must contain bounded immutable segments")
        for segment in self.profile_plan:
            if (type(segment) is not tuple or len(segment) != 2
                    or not isinstance(segment[0], MachineProfile)
                    or type(segment[1]) is not int or not 1 <= segment[1] <= MAX_REPETITIONS):
                raise ValueError("a repetition profile plan requires a profile and positive integer count")
        if sum(count for _profile, count in self.profile_plan) != self.repetitions:
            raise ValueError("the repetition profile plan counts must sum to --repeat")

    def dictionary(self) -> dict[str, object]:
        value = {
            "repetitions": self.repetitions,
            "first_index": self.first_index,
            "profile": self.profile.dictionary() if self.profile is not None else None,
            "seed": self.seed,
        }
        if self.profile_plan is not None:
            value["profile_plan"] = [
                {"profile": profile.dictionary(), "repetitions": count}
                for profile, count in self.profile_plan
            ]
        return value


def profile_for_index(request: RepetitionRequest, index: int) -> MachineProfile:
    if type(index) is not int or not request.first_index <= index < request.first_index + request.repetitions:
        raise ValueError("a repetition index must belong to its request")
    offset = index - request.first_index
    if request.profile_plan is None:
        if request.profile is None:
            raise ValueError("a repetition request must declare its machine profile")
        return request.profile
    for profile, count in request.profile_plan:
        if offset < count:
            return profile
        offset -= count
    raise ValueError("the repetition profile plan does not cover its request")


@dataclass
class RepetitionOutcome:

    index: int
    outcome: str
    seed: str
    profile: MachineProfile
    cpus: tuple[int, ...] = ()
    restore_seconds: float = 0.0
    case_seconds: float = 0.0
    jitter_draws: int = 0
    detail: str | None = None
    margins: dict[str, object] = field(default_factory=dict)
    guest_process: dict[str, int] = field(default_factory=dict)
    poweroff: dict[str, int] | None = None
    schedule: dict[str, object] | None = None
    restoration: dict[str, object] = field(default_factory=dict)

    def dictionary(self) -> dict[str, object]:
        value: dict[str, object] = {
            "index": self.index,
            "outcome": self.outcome,
            "seed": self.seed,
            "profile": self.profile.dictionary(),
            "host_cpus": cpu_list(self.cpus),
            "restore_seconds": round(self.restore_seconds, 3),
            "case_seconds": round(self.case_seconds, 3),
            "jitter_draws": self.jitter_draws,
            "margins": self.margins,
            "guest_process": self.guest_process,
            "poweroff": self.poweroff,
            "restoration": self.restoration,
        }
        if self.detail is not None:
            value["detail"] = self.detail[:MAX_DETAIL_CHARACTERS]
        if self.schedule is not None:
            value["schedule"] = self.schedule
        return value


PASSED = "passed"
FAILED = "failed"
INVALID = "invalid"
NOT_RUN = "not-run"


@dataclass
class RepetitionReport:
    """Every repetition's outcome, and nothing that averages them together."""

    mode: str
    case_id: str
    prerequisites: tuple[str, ...]
    request: RepetitionRequest
    snapshot: GuestFingerprint | None = None
    outcomes: list[RepetitionOutcome] = field(default_factory=list)
    ledgers: list[MarginLedger] = field(default_factory=list)
    snapshot_transaction: dict[str, object] = field(default_factory=dict)

    def counted(self, outcome: str) -> int:
        return sum(1 for record in self.outcomes if record.outcome == outcome)

    @property
    def complete(self) -> bool:
        return bool(self.outcomes) and all(
            record.outcome == PASSED for record in self.outcomes
        )

    def summary_line(self) -> str:
        return (
            f"{self.counted(PASSED)} passed, {self.counted(FAILED)} failed, "
            f"{self.counted(INVALID)} invalid, {self.counted(NOT_RUN)} not run"
        )

    def document(self) -> dict[str, object]:
        return {
            "schema": 1,
            "standing": "diagnostic_only",
            "mode": self.mode,
            "case": self.case_id,
            "prerequisites": list(self.prerequisites),
            "request": self.request.dictionary(),
            "budget_dilation": round(dilation(), 3),
            "snapshot": (
                None if self.snapshot is None else self.snapshot.dictionary()
            ),
            "snapshot_transaction": self.snapshot_transaction,
            "summary": {
                "passed": self.counted(PASSED),
                "failed": self.counted(FAILED),
                "invalid": self.counted(INVALID),
                "not_run": self.counted(NOT_RUN),
            },
            "repetitions": [record.dictionary() for record in self.outcomes],
            "margins": rolled_up(self.ledgers),
        }

    def write(self, directory: Path) -> Path:
        private_directories.private_directory(directory, exist_ok=True)
        destination = directory / "repetitions.json"
        atomic_file.write_text(destination,
            json.dumps(self.document(), indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        return destination


def machine_profile(name: str) -> MachineProfile:
    profile = MACHINE_PROFILES.get(name)
    if profile is None:
        choices = ", ".join(sorted(MACHINE_PROFILES))
        raise ValueError(
            f"unknown VM machine profile {name!r}; choose one of: {choices}"
        )
    return profile


#: The machine one whole VM run is on, as whoever starts the run declares it:
#: a profile name from `MACHINE_PROFILES` and the seed its CPU choice and
#: delays derive from. Absent, a run is on the machine the host handed out.
RUN_PROFILE_ENV = "SEEDDESK_VM_MACHINE_PROFILE"
RUN_SEED_ENV = "SEEDDESK_VM_MACHINE_SEED"
RUN_PROFILE_APPLIED = "VM machine profile {profile} applied with seed {seed}"


def declared_run_machine(
    environment: dict[str, str] | None = None,
) -> tuple[MachineProfile, str] | None:

    values = os.environ if environment is None else environment
    name = values.get(RUN_PROFILE_ENV, "")
    seed = values.get(RUN_SEED_ENV, "")
    if not name and not seed:
        return None
    if not name or not seed:
        raise ValueError(
            f"a declared VM run machine needs both {RUN_PROFILE_ENV} and {RUN_SEED_ENV}"
        )
    if len(seed) > 64 or not all(character in "0123456789abcdef" for character in seed):
        raise ValueError(f"{RUN_SEED_ENV} is 1 to 64 lowercase hexadecimal characters")
    return machine_profile(name), seed


@contextmanager
def on_declared_machine(
    guest: Guest, declared: tuple[MachineProfile, str] | None
) -> Iterator[None]:
    """Applies the declared machine profile for the whole run: narrows QEMU CPU affinity to a seeded
    subset and injects seeded delays at shared scheduling boundaries.
    """

    if declared is None:
        yield
        return
    profile, seed = declared
    process = guest.process
    if process is None or process.poll() is not None:
        raise RestoreFailure("the guest process is gone, so it cannot be put on its declared machine")
    permitted = frozenset(os.sched_getaffinity(process.pid))
    applied = apply_machine_profile(profile, process.pid, permitted, seed)
    print(
        RUN_PROFILE_APPLIED.format(profile=profile.name, seed=seed)
        + f" on CPUs {cpu_list(applied)}",
        flush=True,
    )
    if profile.jitter_milliseconds > 0:
        with injecting_jitter(RepetitionJitter(seed, profile.jitter_milliseconds)):
            yield
    else:
        yield


def new_seed() -> str:
    return secrets.token_hex(16)


def parse_profile_plan(value: str, repetitions: int) -> tuple[tuple[MachineProfile, int], ...]:
    """Read bounded ordered profile counts without inferring missing trials."""
    segments = value.split(",")
    if not 1 <= len(segments) <= MAX_REPETITIONS:
        raise ValueError("a repetition profile plan has too many segments")
    result = []
    for segment in segments:
        name, separator, count = segment.partition(":")
        if (not separator or not count.isascii() or not count.isdecimal()
                or len(count) > len(str(MAX_REPETITIONS))
                or not 1 <= int(count) <= MAX_REPETITIONS):
            raise ValueError("a repetition profile plan requires profile:positive-count segments")
        result.append((machine_profile(name), int(count)))
    if sum(count for _profile, count in result) != repetitions:
        raise ValueError("the repetition profile plan counts must sum to --repeat")
    return tuple(result)


def repetition_request(
    *,
    repetitions: int,
    first_index: int = 1,
    profile: str | None = None,
    seed: str | None = None,
    profile_plan: str | None = None,
) -> RepetitionRequest:
    _validate_repetition_indices(repetitions, first_index)
    if profile is not None and profile_plan is not None:
        raise ValueError("--repetition-profile and --repetition-profile-plan are mutually exclusive")
    plan = parse_profile_plan(profile_plan, repetitions) if profile_plan is not None else None
    if seed is not None and (
        not seed
        or len(seed) > 64
        or not all(character in "0123456789abcdef" for character in seed)
    ):
        raise ValueError(
            "a VM repetition seed is 1 to 64 lowercase hexadecimal characters"
        )
    return RepetitionRequest(
        repetitions=repetitions,
        first_index=first_index,
        profile=None if plan is not None else machine_profile(
            DEFAULT_MACHINE_PROFILE if profile is None else profile
        ),
        seed=seed or new_seed(),
        profile_plan=plan,
    )


def repetition_record_directory(work: Path) -> Path:
    """Where this run's records outlive the disposable artifact directory."""
    return REPETITION_ROOT / work.name.removeprefix(".").removesuffix(".active")


def execute_repetitions(
    guest: Guest,
    graph: object,
    plan: VmRepetitionPlan,
    request: RepetitionRequest,
    *,
    work: Path,
    record_directory: Path,
    case_scope: object | None = None,
) -> RepetitionReport:
    """Runs prerequisites once, snapshots, and repeats the target case; records every outcome
    (including invalid/unrun) without averaging, retrying, or hiding failures.
    """

    report = RepetitionReport(
        mode=plan.mode,
        case_id=plan.case_id,
        prerequisites=plan.prerequisite_ids,
        request=request,
    )
    try:
        _execute_repetitions(guest, graph, plan, request, report, work, case_scope)
    finally:
        try:
            written = report.write(record_directory)
            print(f"Repetition records retained at {written}")
        except Exception as error:
            # Failing to write the record must never replace whatever the
            # repetitions themselves reported, including a cancellation.
            print(
                f"The repetition record could not be written: {error}",
                file=sys.stderr,
            )
    return report


def _execute_repetitions(
    guest: Guest,
    graph: object,
    plan: VmRepetitionPlan,
    request: RepetitionRequest,
    report: RepetitionReport,
    work: Path,
    case_scope: object | None,
) -> None:
    scope = case_scope or (lambda _case: _nothing())
    # The closure is paid again on every attempt; only each completed
    # repetition's own mark below is durable.
    fixtures = graph.execute(guest, plan.prerequisites, case_scope)
    arguments = FrozenFixtures.capture(
        {fixture: fixtures[fixture] for fixture in plan.target.requires}, VM_FIXTURE_SPECS
    )

    snapshot = GuestSnapshot(guest, restart_powered_off=(plan.target.repetition is VmRepetition.ENDS_THE_MACHINE),
                             fixture_digest=arguments.digest())
    report.snapshot = snapshot.capture()
    report.snapshot_transaction = snapshot.evidence()
    profile_description = (
        ",".join(f"{profile.name}:{count}" for profile, count in request.profile_plan)
        if request.profile_plan is not None else profile_for_index(request, request.first_index).name
    )
    print(
        f"Snapshotted the {plan.mode} guest after "
        f"{' -> '.join(plan.prerequisite_ids) or 'no prerequisite'}; repeating "
        f"{plan.case_id} {request.repetitions} times under machine profile "
        f"{profile_description} with seed {request.seed}."
    )
    try:
        repetitions = range(
            request.first_index, request.first_index + request.repetitions
        )
        # The prerequisite run declared its own plan; replace it so a person
        # watching a repetition run sees where it has got to
        # instead of a display that stopped at the last prerequisite.
        job_trace.plan(
            [f"{plan.mode}: {plan.case_id} {index}" for index in repetitions]
        )
        stopped = False
        profile_failed = False
        profile_boundaries = set()
        boundary = request.first_index
        for _profile, count in request.profile_plan or ():
            boundary += count
            profile_boundaries.add(boundary)
        for index in repetitions:
            profile = profile_for_index(request, index)
            if profile_failed and index in profile_boundaries:
                stopped = True
            if stopped:
                report.outcomes.append(
                    RepetitionOutcome(
                        index=index,
                        outcome=NOT_RUN,
                        seed=derived_seed(request.seed, index),
                        profile=profile,
                        detail=("an earlier profile failed" if profile_failed
                                else "an earlier repetition left the guest unusable"),
                    )
                )
                continue
            with job_trace.span(
                f"{plan.mode}: {plan.case_id} {index}", kind="vm",
                check=vm_case_identity(plan.mode, plan.case_id), repetition=index,
            ):
                record, ledger = _one_repetition(
                    guest, plan, request, snapshot, index, arguments, work, scope, report
                )
            print(
                f"  repetition {index}: {record.outcome} "
                f"(restore {record.restore_seconds:.1f}s, case "
                f"{record.case_seconds:.1f}s)"
                + (
                    f" - {(record.detail.splitlines() or [''])[0]}"
                    if record.detail
                    else ""
                )
            )
            if record.outcome == INVALID:
                stopped = True
            elif record.outcome == FAILED:
                profile_failed = True
    finally:
        snapshot.discard()


@contextmanager
def _nothing() -> Iterator[None]:
    yield


def _one_repetition(
    guest: Guest,
    plan: VmRepetitionPlan,
    request: RepetitionRequest,
    snapshot: GuestSnapshot,
    index: int,
    arguments: FrozenFixtures,
    work: Path,
    scope: object,
    report: RepetitionReport,
) -> tuple[RepetitionOutcome, MarginLedger]:
    seed = derived_seed(request.seed, index)
    profile = profile_for_index(request, index)
    ledger = MarginLedger()
    record = RepetitionOutcome(index=index, outcome=INVALID, seed=seed, profile=profile)
    # Retain the mutable record before any work can cancel this active trial.
    report.outcomes.append(record)
    report.ledgers.append(ledger)
    started = time.monotonic()
    try:
        realized = arguments.realize(work / "trial-inputs" / f"{index:03d}")
        case_arguments = [realized[fixture] for fixture in plan.target.requires]
        snapshot.restore(profile=profile, seed=seed)
        record.restoration = {"manifest": snapshot.manifest,
                              "host_monotonic": dict(snapshot.restore_bounds)}
        pid = guest.process.pid if guest.process is not None else 0
        record.guest_process = {"pid": pid, "incarnation": getattr(guest, "_qemu_incarnation", 0)}
        record.cpus = tuple(sorted(snapshot.applied_cpus))
    except Exception as error:
        # Pre-case failures (unreachable transport or mismatched fingerprint) leave
        # `outcome=INVALID` rather than failing the case, since the restore itself is untrusted.
        record.restore_seconds = time.monotonic() - started
        record.restoration = {"manifest": snapshot.manifest,
                              "host_monotonic": dict(snapshot.restore_bounds)}
        record.detail = (
            str(error)
            if isinstance(error, RestoreFailure)
            else f"{type(error).__name__}: {error}"
        )
        record.margins = ledger.document()
        return record, ledger
    record.restore_seconds = time.monotonic() - started

    jitter = RepetitionJitter(seed, profile.jitter_milliseconds)
    case_started = time.monotonic()
    case_started_wall = case_began_ns()
    try:
        with recording_margins(ledger), injecting_jitter(jitter):
            with scope(plan.target):  # type: ignore[operator]
                import test_capabilities
                capabilities = {}
                if plan.target.checks:
                    from .guest_recipes import selected_guest_recipe
                    capabilities = selected_guest_recipe().capabilities
                with test_capabilities.vm_check_scope(plan.mode, plan.target, capabilities):
                    plan.target.invoke(guest, *case_arguments)
        if plan.target.repetition is VmRepetition.ENDS_THE_MACHINE:
            record.poweroff = guest.poweroff_evidence()
            if record.poweroff is None:
                raise RuntimeError("the terminal case returned without a confirmed guest poweroff")
        record.outcome = PASSED
    except BaseException as error:  # noqa: BLE001 - every outcome is reported
        record.outcome = FAILED
        record.detail = f"{type(error).__name__}: {error}"
        record.case_seconds = time.monotonic() - case_started
        record.jitter_draws = jitter.draws
        record.margins = ledger.document()
        _retain_failure(guest, work, index, since=case_started_wall)
        # Cancellation is the attempt ending, not a repetition result. Keep
        # the record that was already built and let the layer unwind.
        if isinstance(error, (KeyboardInterrupt, SystemExit)) or type(
            error
        ).__name__ == "LayerTermination":
            raise
        return record, ledger
    finally:
        _retain_schedule(record, jitter, work)
    record.case_seconds = time.monotonic() - case_started
    record.jitter_draws = jitter.draws
    record.margins = ledger.document()
    return record, ledger


def _retain_schedule(record: RepetitionOutcome, jitter: RepetitionJitter, work: Path) -> None:
    """Keep bounded timing evidence outside the individual-result receipt."""
    try:
        document = jitter.document()
        contents = (json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n").encode()
        directory = repetition_record_directory(work) / "schedules"
        directory.mkdir(parents=True, exist_ok=True)
        name = f"{record.index:03}.json"
        path = directory / name
        temporary = path.with_suffix(".tmp")
        atomic_file.write_bytes(temporary, contents)
        temporary.replace(path)
        record.schedule = {"file": f"schedules/{name}",
                           "sha256": hashlib.sha256(contents).hexdigest(),
                           "recorded": document["recorded"], "omitted": document["omitted"]}
    except Exception as error:
        # This is observational evidence. Losing it cannot change the case's
        # verdict or authorize replay; cancellation still unwinds normally.
        print(f"repetition {record.index} delay evidence unavailable: {type(error).__name__}",
              file=sys.stderr)


def _retain_failure(
    guest: Guest, work: Path, index: int, *, since: int | None = None
) -> None:
    directory = work / "repetitions" / f"{index:03d}"
    try:
        directory.mkdir(parents=True, exist_ok=True)
        guest.capture_failure(directory)
    except Exception as error:  # pragma: no cover - evidence is best effort
        try:
            atomic_file.write_text(work / f"repetition-{index:03d}-evidence-error.txt",
                f"repetition evidence could not be collected: {error}\n",
                encoding="utf-8",
            )
        except OSError:
            pass
    if since is not None:
        retain_case_files(work, directory / "case", since)


# What one failed repetition may keep of the files its case wrote: each file,
# and all of them together. A frame is a few megabytes; a guest disk is not
# evidence and is never copied.
CASE_FILE_BYTES = 16 * 1024 * 1024
CASE_FILES_BYTES = 256 * 1024 * 1024
NOT_CASE_EVIDENCE = (".qcow2", ".iso")


# Linux's CLOCK_REALTIME_COARSE, which Python does not name.
CLOCK_REALTIME_COARSE = 5


def case_began_ns() -> int:
    """
    Uses `CLOCK_REALTIME_COARSE` because kernel file mtimes are coarse-stamped and a fine clock can
    lead by up to a tick (previously dropping new observer logs).
    Calls `clock_gettime_ns` directly rather than `time` because tests mock `time` for pacing.
    """
    return clock_gettime_ns(CLOCK_REALTIME_COARSE)


def retain_case_files(work: Path, destination: Path, since: int) -> None:
    """Copies top-level files modified since `since` (`case_began_ns`) before the next repetition
    overwrites shared `work` paths (observed losing logs in `fullscreen-focus` and `mouse-control`).
    """
    kept = 0
    try:
        entries = sorted(work.iterdir())
    except OSError:
        return
    for path in entries:
        try:
            info = path.lstat()
        except OSError:
            continue
        if (not stat.S_ISREG(info.st_mode) or info.st_mtime_ns < since
                or path.suffix in NOT_CASE_EVIDENCE or info.st_size > CASE_FILE_BYTES
                or kept + info.st_size > CASE_FILES_BYTES):
            continue
        try:
            destination.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, destination / path.name)
        except OSError:
            continue
        kept += info.st_size
