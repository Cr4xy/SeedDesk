"""Records content-free scenario/guest-control spans under .artifacts/vm-observations/<run>/ (sealed
by scripts/diagnostic_lifetime.py; spec in VM_OBSERVATION_TIMING.md). Only active inside
observe_scenario_phases and never logs args, commands, paths, titles, or guest output.
"""

from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager, nullcontext
import fcntl
import functools
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import subprocess
import sys
import threading
import time
from types import ModuleType
from typing import TYPE_CHECKING
import uuid

from diagnostic_summary import bounded_summary
import rust_toolchain
from vm_observation import ObservationTiming

from . import configuration
from .causal_trace import (
    ActionKind,
    ActionOutcome,
    FixedCallSites,
    action_boundary,
    case_boundary,
    helper_boundary,
)
from .configuration import ROOT
import atomic_file

if TYPE_CHECKING:
    from .scenario_graph import VmCase


# The version every span record carries. It is the version the records have
# always had, so every existing reader of `vm-observations.jsonl` reads them.
SPAN_SCHEMA = 2
GUEST_CONTROL_CATEGORIES = (
    "connection_setup",
    "command_execution",
    "journal_probe_wait",
    "state_observation_wait",
    "input_action",
    "sleep_deadline",
)
_SAFE_SPAN_LABEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9 _.:-]{0,239}\Z")
_SAFE_SPAN_IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_.-]{0,239}\Z")
_SAFE_CONTROL_NAME = re.compile(r"[a-z][a-z0-9_]{0,79}\Z")
_SPAN_STATE = threading.local()


class GuestControlObservation:

    def __init__(self, *, timed: bool = False) -> None:
        self.outcome: str | None = None
        self.timing = ObservationTiming() if timed else None


@contextmanager
def diagnostic_vm_spans(sink: Callable[[dict[str, object]], None] | None):
    previous = getattr(_SPAN_STATE, "diagnostic_sink", None)
    _SPAN_STATE.diagnostic_sink = sink
    try:
        yield
    finally:
        _SPAN_STATE.diagnostic_sink = previous


@contextmanager
def observation_span(
    label: str,
    *,
    span_kind: str = "phase",
    control_category: str | None = None,
    control_purpose: str | None = None,
    control_observation: GuestControlObservation | None = None,
    purpose_id: str | None = None,
    call_site_id: str | None = None,
    record_sink: Callable[[dict[str, object]], None] | None = None,
) -> Iterator[str | None]:

    record_sink = record_sink or getattr(_SPAN_STATE, "diagnostic_sink", None)
    if record_sink is None:
        yield None
        return
    process_identity = os.getpid()
    if getattr(_SPAN_STATE, "process_identity", None) != process_identity:
        _SPAN_STATE.process_identity = process_identity
        _SPAN_STATE.stack = []
        _SPAN_STATE.lane = uuid.uuid4().hex
    if _SAFE_SPAN_LABEL.fullmatch(label) is None:
        raise RuntimeError("observation span label must be one bounded content-free line")
    if re.fullmatch(r"[a-z][a-z0-9_]{0,39}", span_kind) is None:
        raise RuntimeError("observation span kind is not a fixed identifier")
    if control_category is not None and control_category not in GUEST_CONTROL_CATEGORIES:
        raise RuntimeError("observation span declares an unknown guest-control category")
    if control_purpose is not None and _SAFE_CONTROL_NAME.fullmatch(control_purpose) is None:
        raise RuntimeError("observation span declares an invalid guest-control purpose")
    if (control_purpose is None) != (control_observation is None):
        raise RuntimeError(
            "observation span must declare guest-control purpose and observation together"
        )
    if (purpose_id is None) != (call_site_id is None):
        raise RuntimeError(
            "observation span helper identity requires both purpose and call site"
        )
    for field, value in (
        ("purpose", purpose_id),
        ("call site", call_site_id),
    ):
        if value is not None and _SAFE_SPAN_IDENTIFIER.fullmatch(value) is None:
            raise RuntimeError(
                f"observation span {field} is not a fixed content-free identifier"
            )
    stack = _SPAN_STATE.stack
    span_id = str(uuid.uuid4())
    parent = stack[-1] if stack else None
    depth = len(stack)
    stack.append(span_id)
    started_monotonic_ns = time.monotonic_ns()
    started_unix_ns = time.time_ns()
    status = "passed"
    try:
        yield span_id
    except BaseException:
        status = "failed"
        if control_observation is not None and control_observation.outcome is None:
            control_observation.outcome = "raised"
        raise
    finally:
        finished_monotonic_ns = time.monotonic_ns()
        finished_unix_ns = time.time_ns()
        popped = stack.pop()
        if popped != span_id:
            raise RuntimeError("observation span nesting became inconsistent")
        record = {
            "schema": SPAN_SCHEMA,
            "id": span_id,
            "parent": parent,
            "depth": depth,
            "lane": _SPAN_STATE.lane,
            "category": "vm",
            "span_kind": span_kind,
            "label": label,
            "status": status,
            "duration_seconds": max(
                0.0,
                (finished_monotonic_ns - started_monotonic_ns) / 1_000_000_000,
            ),
            "started_unix_ns": started_unix_ns,
            "started_monotonic_ns": started_monotonic_ns,
            "finished_unix_ns": finished_unix_ns,
            "finished_monotonic_ns": finished_monotonic_ns,
        }
        if control_category is not None:
            record["control_category"] = control_category
            record["content_free"] = True
        if control_purpose is not None and control_observation is not None:
            outcome = control_observation.outcome
            if outcome is None or _SAFE_CONTROL_NAME.fullmatch(outcome) is None:
                raise RuntimeError(
                    "observation span did not finish with a fixed guest-control outcome"
                )
            record["control_purpose"] = control_purpose
            record["control_outcome"] = outcome
            if control_observation.timing is not None:
                record["causal_timing"] = control_observation.timing.dictionary()
        if purpose_id is not None and call_site_id is not None:
            record["purpose_id"] = purpose_id
            record["call_site_id"] = call_site_id
            record["content_free"] = True
        record_sink(record)


@contextmanager
def guest_control_span(
    mode: str,
    control_category: str,
    *,
    purpose: str | None = None,
    purpose_id: str | None = None,
    call_site_id: str | None = None,
) -> Iterator[GuestControlObservation | None]:
    """Times a guest-control boundary without retaining commands or content; when purpose is set,
    yields GuestControlObservation even without a sink, while causal timing is collected only when a
    sink is active.
    """

    if mode not in {"vkms", "mutator", "desktop", "full"}:
        raise RuntimeError(f"invalid guest-control mode: {mode!r}")
    if control_category not in GUEST_CONTROL_CATEGORIES:
        raise RuntimeError(f"invalid guest-control category: {control_category!r}")
    if purpose is not None and _SAFE_CONTROL_NAME.fullmatch(purpose) is None:
        raise RuntimeError("guest-control purpose is not a fixed identifier")
    observation = (
        GuestControlObservation(
            timed=getattr(_SPAN_STATE, "diagnostic_sink", None) is not None
        )
        if purpose is not None else None
    )
    with observation_span(
        f"{mode}: guest control {control_category}",
        span_kind="guest_control",
        control_category=control_category,
        control_purpose=purpose,
        control_observation=observation,
        purpose_id=purpose_id,
        call_site_id=call_site_id,
    ):
        yield observation


def vm_observation_summary(spans: list[dict[str, object]]) -> dict[str, object]:
    """Describe causal evidence without inventing a guest/host clock offset."""
    rows = []
    for span in spans:
        timing = span.get("causal_timing")
        if not isinstance(timing, dict) or timing.get("schema") != 1:
            continue
        row = {
            "purpose": span.get("control_purpose"),
            "call_site_id": span.get("call_site_id"),
            "parent": span.get("parent"),
            "outcome": span.get("control_outcome"),
            "wall_seconds": span.get("duration_seconds"),
            "timing": timing,
        }
        attempts = timing.get("command_attempts", 0)
        if attempts:
            row["command_role"] = (
                "recovery_barrier" if timing.get("recovery_barriers")
                else "journal_barrier" if row["purpose"] == "journal_barrier"
                else "requested_command"
            )
        if attempts and attempts == timing.get("command_timed_attempts"):
            operation = timing["guest_operation_ns"]
            round_trip = timing["host_round_trip_ns"]
            row["guest_operation_seconds"] = operation / 1e9
            row["host_round_trip_seconds"] = round_trip / 1e9
            # Even elapsed guest/host intervals can disagree under VM clock
            # drift or suspend. Retain both measurements, never call their
            # difference a transport-latency estimate or bound.
            row["command_envelope_residual"] = "unmeasured_distinct_clock_rates"
        journal = timing.get("guest_frontier_journal_ns", 0)
        relay = timing.get("guest_frontier_relay_ns", 0)
        if journal and relay >= journal:
            row["frontier_journal_to_relay_seconds"] = (relay - journal) / 1e9
        arrival = timing.get("host_frontier_arrival_ns", 0)
        visible = timing.get("host_frontier_visible_ns", 0)
        if arrival and visible >= arrival:
            row["frontier_host_decode_lock_seconds"] = (visible - arrival) / 1e9
        reply = timing.get("host_response_ns", 0)
        barrier = timing.get("host_barrier_arrival_ns", 0)
        if reply and barrier:
            row["barrier_arrived_before_command_reply"] = barrier <= reply
            row["barrier_stream_after_reply_seconds"] = max(0, barrier - reply) / 1e9
        rows.append(row)
    return {
        "schema": 1,
        "clock_domains": ["host_monotonic", "guest_boot_monotonic", "guest_boottime"],
        "one_way_delivery": "unmeasured_unsynchronized_clocks",
        "journal_timestamp_means": "journald_receipt_not_product_operation_start",
        "frontier_means": "last_record_in_evaluated_snapshot_not_unique_matching_event",
        "command_host_envelope_includes": ["login", "dispatch", "transport", "pipe_drain", "observer"],
        "guest_host_elapsed_intervals_are_not_subtracted": True,
        "rows_are_non_additive": True,
        "operations": sorted(rows, key=lambda row: -float(row["wall_seconds"] or 0)),
    }


class _ObservedScenarioTime:

    def __init__(self, original: object, mode: str) -> None:
        self.original = original
        self.mode = mode

    def __getattr__(self, name: str) -> object:
        return getattr(self.original, name)

    def sleep(self, seconds: float) -> None:
        # Perturbation belongs to the explicit scheduling owner. In particular
        # a deadline-clamped sleep must not receive another delay here.
        caller = sys._getframe(1)
        while caller is not None and caller.f_code.co_name in {
            "sleep",
            "_system_sleep",
            "<lambda>",
        }:
            caller = caller.f_back
        raw_purpose = caller.f_code.co_name if caller is not None else "unknown_wait"
        purpose = re.sub(r"[^a-z0-9_]+", "_", raw_purpose.lower()).strip("_")
        if not purpose or not purpose[0].isalpha():
            purpose = "wait_" + purpose
        purpose = purpose[:80].rstrip("_")
        del caller
        control = guest_control_span(self.mode, "sleep_deadline", purpose=purpose)
        with action_boundary(
            ActionKind.DEADLINE, default_outcome=ActionOutcome.ELAPSED
        ), control as observation:
            if observation is not None and observation.timing is not None:
                observation.timing.requested_window_ns = max(0, round(seconds * 1e9))
            getattr(self.original, "sleep")(seconds)
            if observation is not None:
                observation.outcome = "elapsed"


@contextmanager
def observe_scenario_phases(
    mode: str,
    diagnostic_directory: Path | None = None,
    planned_cases: tuple[str, ...] = (),
):
    """Instruments registered helpers, cases, and sleeps, writing spans, summary, and before/after
    provenance to diagnostic_directory regardless of outcome. Identifies call sites via fixed
    purpose, caller co_name, and bytecode offset without inspecting args, locals, paths, or guest
    content.
    """

    # Read when a scenario starts rather than when this module is imported:
    # the registry imports every scenario module, and they import this one.
    from .registry import PROFILED_MODULES, SCENARIO_HELPER_REGISTRY

    if diagnostic_directory is not None:
        diagnostic_directory.mkdir(parents=True, exist_ok=True)
    provenance = _environment_provenance(ROOT) if diagnostic_directory is not None else None
    source_fingerprint = _source_fingerprint(ROOT) if diagnostic_directory is not None else None
    restored: list[tuple[ModuleType, str, object]] = []
    call_sites = FixedCallSites()
    retained_spans: list[dict[str, object]] = []
    retained_spans_lock = threading.Lock()

    def retain_span(record: dict[str, object]) -> None:
        with retained_spans_lock:
            retained_spans.append(record)

    def timed(name: str, function: Callable[..., object]) -> Callable[..., object]:
        @functools.wraps(function)
        def observed(*arguments: object, **keywords: object) -> object:
            caller = sys._getframe(1)
            try:
                call_site_id = call_sites.identity(caller, name)
                span = (
                    observation_span(
                        f"{mode}: phase {name}",
                        span_kind="scenario_phase",
                        purpose_id=name,
                        call_site_id=call_site_id,
                        record_sink=retain_span,
                    )
                    if diagnostic_directory is not None
                    else nullcontext()
                )
                with helper_boundary(name, call_site_id), span:
                    return function(*arguments, **keywords)
            finally:
                del caller

        return observed

    for name, function in SCENARIO_HELPER_REGISTRY.items():
        replacement = timed(name, function)
        for module in PROFILED_MODULES:
            if vars(module).get(name) is function:
                restored.append((module, name, function))
                setattr(module, name, replacement)

    observed_time = _ObservedScenarioTime(time, mode)
    # SYSTEM_CLOCK's callables resolve `configuration.time` dynamically, so
    # clock-based waits and direct `time.sleep` calls share this same audited
    # proxy while a scenario runs.
    for module in (*PROFILED_MODULES, configuration):
        if vars(module).get("time") is time:
            restored.append((module, "time", time))
            setattr(module, "time", observed_time)

    @contextmanager
    def observe_case(case: VmCase):
        purpose = f"{mode}.{case.case_id}"
        span = (
            observation_span(
                f"{mode}: case {case.case_id}",
                span_kind="scenario_case",
                purpose_id=purpose,
                call_site_id=f"case.{purpose}",
                record_sink=retain_span,
            )
            if diagnostic_directory is not None
            else nullcontext()
        )
        with case_boundary(mode, case.case_id), span:
            yield

    try:
        with diagnostic_vm_spans(retain_span if diagnostic_directory is not None else None):
            yield observe_case
    finally:
        for module, name, original in reversed(restored):
            setattr(module, name, original)
        if diagnostic_directory is not None:
            _append_records(diagnostic_directory / "vm-observations.jsonl", retained_spans)
            atomic_file.write_text(diagnostic_directory / "observation-provenance.json",
                json.dumps({
                    "schema": 1,
                    "standing": "diagnostic_only",
                    "observer": "light_causal_spans_and_shell_boottime_timer",
                    "workload": mode,
                    "planned_cases": list(planned_cases),
                    "source_fingerprint": source_fingerprint,
                    "finished_source_fingerprint": _source_fingerprint(ROOT),
                    "cache_control": "uncontrolled_shared_caches_runtime_built_before_guest",
                    "before": provenance,
                    "after": _environment_provenance(ROOT),
                }, sort_keys=True, indent=2) + "\n", encoding="utf-8",
            )
            atomic_file.write_text(diagnostic_directory / "observation-summary.json",
                json.dumps(bounded_summary(vm_observation_summary(retained_spans)), sort_keys=True)
                + "\n", encoding="utf-8",
            )


def _write_all(descriptor: int, payload: bytes) -> None:
    while payload:
        written = os.write(descriptor, payload)
        if written <= 0:
            raise OSError("observation record write made no progress")
        payload = payload[written:]


def _append_records(path: Path, values: list[object]) -> None:

    if not values:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    descriptor = os.open(path, flags, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise RuntimeError(f"observation record is not a regular file: {path}")
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        try:
            payload = "".join(
                json.dumps(value, separators=(",", ":"), sort_keys=True) + "\n"
                for value in values
            ).encode("utf-8")
            _write_all(descriptor, payload)
        finally:
            # Unlock before closing: a child another observer thread is
            # starting holds a copy of this description until its exec, and
            # a close alone would keep every reader of the trace out that long.
            fcntl.flock(descriptor, fcntl.LOCK_UN)
    finally:
        os.close(descriptor)


def _source_fingerprint(root: Path) -> str | None:
    """Return the exact checkout identity used by SeedDesk's long transactions."""

    helper = root / "scripts/source-fingerprint.sh"
    if not helper.exists():
        return None
    if helper.is_symlink() or not helper.is_file():
        raise RuntimeError(f"source fingerprint helper is not a real file: {helper}")
    completed = subprocess.run(
        ["/bin/sh", os.fspath(helper), "--print"],
        cwd=root,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    fingerprint = completed.stdout.strip()
    if re.fullmatch(r"[0-9a-f]{64}", fingerprint) is None:
        raise RuntimeError("source fingerprint helper returned an invalid identity")
    return fingerprint


def _pressure(resource_name: str) -> dict[str, float | int] | None:
    try:
        result: dict[str, float | int] = {}
        for line in Path(f"/proc/pressure/{resource_name}").read_text(
            encoding="ascii"
        ).splitlines():
            kind, *fields = line.split()
            for field in fields:
                name, value = field.split("=", 1)
                result[f"{kind}_{name}"] = int(value) if name == "total" else float(value)
        return result
    except (OSError, ValueError):
        return None


def _memory_total_kib() -> int | None:
    try:
        for line in Path("/proc/meminfo").read_text(encoding="ascii").splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        pass
    return None


def _rustup_output(*arguments: str) -> dict[str, object]:

    try:
        command = rust_toolchain.rustup_command(*arguments)
    except rust_toolchain.SelectorUnavailable as error:
        return {"available": False, "failure_kind": type(error).__name__}
    return _bounded_tool_output(command)


def _bounded_tool_output(arguments: list[str]) -> dict[str, object]:
    """Read one fixed tool identity without retaining diagnostics or paths."""

    try:
        completed = subprocess.run(
            arguments,
            cwd="/",
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return {"available": False, "failure_kind": type(error).__name__}
    lines = []
    for raw_line in completed.stdout.splitlines()[:20]:
        line = raw_line.strip()
        if line and re.fullmatch(r"[A-Za-z0-9 ._+():=#-]{1,200}", line):
            lines.append(line)
    return {
        "available": completed.returncode == 0,
        "exit_status": completed.returncode,
        "identity_lines": lines,
    }


def _bounded_control_file(path: Path) -> int | str | None:
    try:
        value = path.read_text(encoding="ascii").strip()
    except OSError:
        return None
    if value == "max":
        return value
    if value.isdecimal():
        return int(value)
    return None


def _cargo_target_initial_state(cargo_timing: Path) -> str:
    """Inspect only the target root so the observer does not warm its tree."""

    target = cargo_timing.parent.parent
    try:
        metadata = target.lstat()
    except FileNotFoundError:
        return "absent"
    except OSError:
        return "unreadable"
    if not stat.S_ISDIR(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode):
        return "not-a-real-directory"
    for marker in (".rustc_info.json", "CACHEDIR.TAG", "cargo-timings"):
        try:
            (target / marker).lstat()
        except FileNotFoundError:
            continue
        except OSError:
            return "unreadable"
        return "pre-existing-cargo-artifacts"
    # A build may stage non-Cargo executables directly into target/release
    # before the first Cargo invocation, so a bare profile directory proves
    # nothing. Cargo's own per-profile fingerprint directory is the shallow,
    # exact evidence that compilation has used that profile before.
    for profile in ("debug", "release"):
        for marker in (".fingerprint", "build"):
            try:
                (target / profile / marker).lstat()
            except FileNotFoundError:
                continue
            except OSError:
                return "unreadable"
            return "pre-existing-cargo-artifacts"
    return "present-without-cargo-markers"


def _pinned_vm_base_present(cache: Path) -> bool:
    from .guest_recipes import UnsupportedGuestRecipe, read_os_release, recipe_for_host

    try:
        recipe = recipe_for_host(read_os_release())
    except UnsupportedGuestRecipe:
        return False
    return (cache / recipe.base_image_name).is_file()


def _environment_provenance(root: Path) -> dict[str, object]:
    """Collect bounded machine/tool/cache facts, never environment values or paths."""

    try:
        uptime_seconds = float(Path("/proc/uptime").read_text(encoding="ascii").split()[0])
    except (OSError, ValueError, IndexError):
        uptime_seconds = None
    try:
        boot_id = Path("/proc/sys/kernel/random/boot_id").read_text(
            encoding="ascii"
        ).strip()
        boot_id_sha256 = hashlib.sha256(boot_id.encode()).hexdigest()
    except OSError:
        boot_id_sha256 = None
    try:
        load_average = list(os.getloadavg())
    except OSError:
        load_average = []
    governors: set[str] = set()
    for governor in Path("/sys/devices/system/cpu").glob(
        "cpu[0-9]*/cpufreq/scaling_governor"
    ):
        try:
            value = governor.read_text(encoding="ascii").strip()
        except OSError:
            continue
        if re.fullmatch(r"[a-z0-9_-]{1,40}", value):
            governors.add(value)
    try:
        release = rust_toolchain.checkout_toolchain(root)
    except rust_toolchain.PinError:
        release = rust_toolchain.LEGACY_TOOLCHAIN
    shared_cargo = Path.home() / ".cargo"
    vm_cache = root / "tests/vm/cache"
    return {
        "captured_unix_ns": time.time_ns(),
        "boot_id_sha256": boot_id_sha256,
        "host_uptime_seconds": uptime_seconds,
        "load_average": load_average,
        "pressure": {
            name: reading
            for name in ("cpu", "memory", "io")
            if (reading := _pressure(name)) is not None
        },
        "memory_total_kib": _memory_total_kib(),
        "logical_cpus": os.cpu_count(),
        "available_cpu_count": (
            len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None
        ),
        "cpu_governors": sorted(governors),
        "cgroup": {
            "cpu_quota": _bounded_control_file(Path("/sys/fs/cgroup/cpu.max")),
            "memory_limit_bytes": _bounded_control_file(
                Path("/sys/fs/cgroup/memory.max")
            ),
            "memory_current_bytes": _bounded_control_file(
                Path("/sys/fs/cgroup/memory.current")
            ),
        },
        "toolchains": {
            "python": {
                "implementation": platform.python_implementation(),
                "version": platform.python_version(),
            },
            "rustc": _rustup_output("run", release, "rustc", "-vV"),
            "cargo": _rustup_output("run", release, "cargo", "--version"),
            "git": _bounded_tool_output(["/usr/bin/git", "--version"]),
            "make": _bounded_tool_output(["/usr/bin/make", "--version"]),
            "qemu": _bounded_tool_output(
                ["/usr/bin/qemu-system-x86_64", "--version"]
            ),
        },
        "cache_markers": {
            "root_target": _cargo_target_initial_state(
                root / "target/cargo-timings/cargo-timing.html"
            ),
            "fault_target": _cargo_target_initial_state(
                root / ".artifacts/fault-target/cargo-timings/cargo-timing.html"
            ),
            # The production release compiles in the root target above; the
            # fault release keeps the one isolated cache.
            "release_fault_cache": _cargo_target_initial_state(
                root
                / ".artifacts/fault-target/.seeddesk-release-cargo-targets/"
                "fault-cache/cargo-timings/cargo-timing.html"
            ),
            "shared_cargo_registry_present": (shared_cargo / "registry").is_dir(),
            "shared_cargo_git_present": (shared_cargo / "git").is_dir(),
            "provisioned_vm_manifest_count": sum(
                1
                for candidate in vm_cache.glob("provisioned-*.json")
                if candidate.is_file() and not candidate.is_symlink()
            ),
            "pinned_vm_base_present": _pinned_vm_base_present(vm_cache),
        },
        "cache_protocol": {
            "shared_caches_were_not_cleared": True,
            "drop_caches_was_not_requested": True,
            "marker_probes_are_shallow": True,
            "kernel_page_cache_is_uncontrolled": True,
        },
        "content_free": True,
    }
