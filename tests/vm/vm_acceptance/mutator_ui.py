from __future__ import annotations

from . import account_locations as locations

from collections.abc import Callable
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import re
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest


from .application_operations import ApplicationObserver, new_journal_lines
from .margins import MarginKind, bounded_wait
from .operation import current_deadline, event_seconds, suspend_operation
from .configuration import (
    CODEX_CHAT_MODEL,
    MODEL_RATES,
    CODEX_STREAM_FENCE_HELD,
    CODEX_STREAM_FENCE_MESSAGES,
    CODEX_STREAM_FENCE_RELEASE,
    PROVIDER_ACTIVITY_TRIGGER,
    EXPANDED_TRANSCRIPT_SAMPLE_DEADLINE_SECONDS,
    EXPANDED_TRANSCRIPT_SAMPLE_SECONDS,
    PROVIDER_ACTIVITY_TURN_TIMEOUT_SECONDS,
    Clock,
    HOST_DESKTOP_SWITCH_KEY,
    HOST_DESKTOP_TTY,
    SYSTEM_CLOCK,
)
from .core import parse_cpu_list, require
from .vm_config import measuring_performance
from .journal import (
    journal_snapshot,
    wait_for_guest_path,
    wait_for_journal,
)
from .keyboard import press_key, switch_display_vt
from .launch import launch_command
from .mutator_chat import (
    await_mutator_diagnostic,
    chat_identity,
    press_first_chat_message,
    require_chat_cost,
    send_first_chat_message,
)
from .mutator_process import (
    chat_agent_pid,
    chat_agent_process,
    mutator_frontend_pid,
    mutator_guardian_pids,
    provider_marker,
    wait_for_provider_marker,
)
from .pointer import (
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_absolutely,
    steer_pointer,
)
from .mutator_pointer import scroll_mutator_down_one_wheel_step
from .terminal import type_terminal_command
from .visual import (
    changed_pixels_above_the_bar,
    frames_differ_beyond_the_caret_and_clock,
    mutator_agent_stop_is_visible,
    ppm_color_components,
    ppm_color_count,
    ppm_image,
    provider_activity_toggle_boxes,
    settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    FAULT_VT_RETURN_TIMEOUT,
    SEEDTERM_APPLICATION_ID,
    MENU_BAR_HEIGHT,
    MUTATOR_AGENT_BUBBLE_COLOR,
    MUTATOR_USER_BUBBLE_COLOR,
    MUTATOR_MAPPED_PATTERN,
    PROVIDER_ACTIVITY_COMMAND_COLOR,
    TRUSTED_CONTROLLER_PATH,
)
import atomic_file

#: Undilated wall-time timeout (seconds) for Super+A to map Mutator on an idle host; set to 20s
#: because multi-gate guest contention pushed mapping to 20.4s.
MUTATOR_WINDOW_MAP_SECONDS = 20


def open_the_mutator_window(guest: Guest) -> tuple[str, str, str]:
    """Single shared Super+A opener returning (journal, guardian, mutator-ui) so layers never drift
    into proving different invariants about the same keystroke.
    """
    press_key(guest, "meta_l-a")
    mutator_log, _ = wait_for_journal(
        guest,
        journal_snapshot(guest, synchronized=False),
        lambda log: bool(re.search(MUTATOR_MAPPED_PATTERN, log))
        and "mutator_window_configure activated=true" in log
        and "mutator_keyboard_focus focused=true" in log,
        MUTATOR_WINDOW_MAP_SECONDS,
    )
    require(
        bool(re.search(MUTATOR_MAPPED_PATTERN, mutator_log)),
        "Super+A did not map the Mutator",
        "inspect the approved application launch and Wayland client logs",
        "journalctl -t seeddesk -o cat",
    )
    require(
        "mutator_window_configure activated=true" in mutator_log
        and "mutator_keyboard_focus focused=true" in mutator_log,
        "the newly focused Mutator did not receive matching xdg activation and keyboard focus",
        "synchronize client-visible activation with the broker's canonical keyboard focus",
        "journalctl -t seeddesk -o cat",
    )
    mutator_guardians = mutator_guardian_pids(guest)
    require(
        len(mutator_guardians) == 1,
        "the Mutator launch does not have exactly one stable guardian process"
        f" (observed: {sorted(mutator_guardians)})",
        "keep one broker-owned guardian around each replaceable UI frontend",
        "pgrep -af mutator",
    )
    mutator_guardian_pid = next(iter(mutator_guardians))
    mutator_frontend = mutator_frontend_pid(guest, mutator_guardian_pid)
    require(
        mutator_frontend.isdigit(),
        "the Mutator guardian has no replaceable frontend process",
        "spawn one mutator-ui child beneath the guardian",
        "pgrep -af mutator",
    )
    mutator_pid = int(mutator_frontend)
    mutator_executable = guest.ssh(f"sudo readlink /proc/{mutator_pid}/exe").stdout.strip()
    require(
        mutator_executable.startswith(locations.expand("@ACTIVE_APPLICATIONS_DIRECTORY@/generation-"))
        and mutator_executable.endswith("/mutator"),
        "the Mutator was not launched from the hot-reload-activated companion artifact",
        "commit the desktop and Mutator pair together",
        f"sudo readlink /proc/{mutator_pid}/exe",
    )
    return mutator_log, mutator_guardian_pid, mutator_frontend


def first_codex_turn_records_since(baseline: str, log: str, chat_id: int) -> tuple[int, int]:
    """Diffs against baseline because the layer journal is cumulative and chat IDs reset per Mutator
    process; bare matching caused mutator/conversation to falsely match mutator/window-control's
    prior turn in 0 ms when rerun ordering changed.
    """
    delta = re.compile(rf"mutator_stream_delta bytes=\d+ chat={chat_id} backend=codex(?: |\n|$)")
    completed = re.compile(rf"mutator_turn_completed turn=1 chat={chat_id} backend=codex(?: |\n|$)")
    return (
        len(delta.findall(log)) - len(delta.findall(baseline)),
        len(completed.findall(log)) - len(completed.findall(baseline)),
    )


def first_codex_provider_answered_since(baseline: str, log: str, chat_id: int) -> bool:
    """Checks mutator_chat_ready (emitted by the app-server itself) after baseline rather than
    mutator_agent_process_started, which fires on outer sandbox spawn before exec and caused
    premature cmdline lookups to miss slow-starting providers.
    """
    ready = f"mutator_chat_ready chat={chat_id} backend=codex"
    return log.count(ready) > baseline.count(ready)


def verify_the_first_codex_turn_streams_and_completes(
    guest: Guest,
    journal: str,
    chat_id: int,
    text: str,
    opened: Path,
    *,
    prove_records: bool = True,
    prove_frames: bool = True,
    prove_stream: bool = True,
) -> tuple[str, Path | None]:
    """Streams Codex's first turn (hosted tests own store/cost, later bubbles, and partial ordering:
    a_first_codex_turn_materializes_the_chat_streams_its_answer_and_prices_it,
    later_turns_reach_the_same_provider_process_exactly_as_typed,
    a_held_provider_turn_is_consumed_and_painted_before_explicit_completion). When prove_stream and
    prove_frames are false, still await the reply/held fence, release once, and await completion
    plus fence retirement before reusing the tree.
    """
    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("the streamed-turn experiment requires its scenario deadline")
    if prove_frames and not prove_stream:
        raise ValueError("streamed frames require the held-stream assertion")
    require(
        text in CODEX_STREAM_FENCE_MESSAGES,
        f"the Codex streaming proof has no fixture fence for {text!r}",
        "name this mode's first-message fixture in both the harness and fake provider",
        "inspect tests/vm/fake_codex.py and tests/vm/vm_test.py",
    )
    # What the journal held before this send belongs to whichever case wrote
    # it. Everything below judges only what came after.
    before_the_send = journal
    observer = ApplicationObserver(guest)
    observer.read(deadline)
    send = send_first_chat_message if prove_records else press_first_chat_message
    journal = send(guest, journal, chat_id, text)
    journal, answered = wait_for_journal(
        guest,
        journal,
        lambda log: first_codex_provider_answered_since(before_the_send, log, chat_id),
        deadline.remaining,
    )
    require(
        answered,
        "the first Codex message started no app-server that answered its thread start",
        "start the chat's app-server and record its thread before streaming the first turn",
        "ps -ef --forest; journalctl -t seeddesk -o cat",
    )
    provider = chat_agent_process(
        guest, "codex", chat_identity(journal, chat_id),
        new_journal_lines(before_the_send, journal), observer=observer, deadline=deadline,
    )
    held = f"/proc/{provider.pid}/root{CODEX_STREAM_FENCE_HELD}"
    release = f"/proc/{provider.pid}/root{CODEX_STREAM_FENCE_RELEASE}"
    require(
        wait_for_provider_marker(guest, provider, CODEX_STREAM_FENCE_HELD,
                                 present=True, deadline=deadline),
        "the fake Codex provider did not hold its first streamed chunk",
        "fence the deterministic first response before emitting its remaining frames",
        f"sudo ls -l {held}; ps -p {provider.pid} -o pid,args",
    )
    # Starts wait_for_journal from the already-captured post-send snapshot because it may already
    # hold the first delta and a fresh journalctl round trip under load can outlast the streaming
    # interval.
    stream_log = journal
    if prove_stream:
        stream_log, _ = wait_for_journal(
            guest,
            journal,
            lambda log: first_codex_turn_records_since(before_the_send, log, chat_id)[0] > 0,
            deadline.remaining,
        )
        streamed, completed = first_codex_turn_records_since(before_the_send, stream_log, chat_id)
        require(
            streamed > 0,
            "the first Codex response produced no streaming delta",
            "inspect the persistent app-server stream",
            "journalctl -t seeddesk -o cat",
        )
        require(
            completed == 0,
            "the deterministic Codex double did not leave an observable streaming interval",
            "preserve incremental app-server delivery before turn completion",
            "journalctl -t seeddesk -o cat",
        )
    # The double holds its second half behind the fixture fence until explicitly released below,
    # giving loaded full-layer screendumps time to finish without racing turn completion.
    mutator_streaming = None
    if prove_frames:
        mutator_streaming = settle_frame(
            guest,
            "mutator-streaming",
            lambda frame: ppm_color_count(frame, (45, 49, 61), tolerance=2) > 1000,
            deadline_seconds=ACTION_OUTCOME_TIMEOUT,
        )
        require(
            frames_differ_beyond_the_caret_and_clock(mutator_streaming, opened),
            "the Mutator did not render the user bubble and streamed Codex text",
            "inspect the retained Mutator screenshots",
            f"open {mutator_streaming}",
        )
        require(
            ppm_color_count(mutator_streaming, MUTATOR_USER_BUBBLE_COLOR, tolerance=2) > 1000,
            "the Mutator screenshot contains no substantial user speech bubble",
            "inspect the native chat renderer",
            f"open {mutator_streaming}",
        )
        require(
            ppm_color_count(mutator_streaming, (45, 49, 61), tolerance=2) > 1000,
            "the streamed frame contains no substantial Codex speech bubble",
            "inspect the native chat renderer",
            f"open {mutator_streaming}",
        )
    observer.read(deadline)
    released = provider_marker(guest, provider, CODEX_STREAM_FENCE_RELEASE,
                               deadline=deadline, release=True)
    require(
        released,
        "the VM harness could not release the first Codex stream interval",
        "keep the provider's bounded release marker reachable through its mount namespace",
        f"sudo ls -l {held}; ps -p {provider.pid} -o pid,args",
    )
    stream_log, _ = wait_for_journal(
        guest,
        stream_log,
        lambda log: first_codex_turn_records_since(before_the_send, log, chat_id)[1] > 0,
        deadline.remaining,
    )
    require(
        first_codex_turn_records_since(before_the_send, stream_log, chat_id)[1] > 0,
        "the first Mutator conversation turn did not complete",
        "inspect Codex item and turn notifications",
        "journalctl -t seeddesk -o cat",
    )
    require(
        wait_for_provider_marker(guest, provider, CODEX_STREAM_FENCE_HELD,
                                 present=False, deadline=deadline)
        and wait_for_provider_marker(guest, provider, CODEX_STREAM_FENCE_RELEASE,
                                     present=False, deadline=deadline),
        "the completed Codex setup turn left its fixture fence armed",
        "consume the explicit release before borrowing this provider for another experiment",
        f"sudo ls -l {held} {release}",
    )
    observer.read(deadline)
    # Codex app-server reports token counts without USD, so cost is derived from catalog rates: one
    # double turn uses 10,000 input tokens (6,000 cached, 4,000 uncached) and 1,000 output tokens.
    if prove_records:
        rates = MODEL_RATES[CODEX_CHAT_MODEL]
        codex_usd = (4000 * rates["input"] + 6000 * rates["cached_input"] + 1000 * rates["output"]) / 1e6
        require_chat_cost(
            guest,
            chat_identity(stream_log, chat_id),
            claude_usd=0.0,
            codex_usd={CODEX_CHAT_MODEL: codex_usd},
            what="the Codex chat's first turn",
        )
    if mutator_streaming is None:
        return stream_log, None
    first_answer = settle_frame(
        guest,
        "mutator-first-answer",
        lambda frame: frames_differ_beyond_the_caret_and_clock(frame, mutator_streaming),
    )
    return stream_log, first_answer


def current_performance_snapshot(guest: Guest) -> dict[str, object]:
    """Read one atomically published, content-free broker snapshot."""
    return json.loads(
        guest.ssh(locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json")).stdout
    )


def application_work_tally(
    snapshot: dict[str, object], name: str
) -> dict[str, object]:
    session = snapshot.get("session", {})
    if not isinstance(session, dict):
        return {"count": 0, "total_ms": 0.0, "mean_ms": 0.0, "max_ms": 0.0}
    work = session.get("application_work", {})
    if not isinstance(work, dict):
        return {"count": 0, "total_ms": 0.0, "mean_ms": 0.0, "max_ms": 0.0}
    tally = work.get(name, {})
    if not isinstance(tally, dict):
        return {"count": 0, "total_ms": 0.0, "mean_ms": 0.0, "max_ms": 0.0}
    return tally


def await_application_performance(
    guest: Guest,
    predicate: Callable[[dict[str, object]], bool],
    missing: str,
    *,
    deadline_seconds: float = 8.0,
) -> dict[str, object]:
    """Wait across the focused layer's one-second recording cadence."""
    snapshot: dict[str, object] = {}
    with bounded_wait(MarginKind.GUEST_FILE, deadline_seconds) as wait:
        while True:
            try:
                snapshot = current_performance_snapshot(guest)
            except (json.JSONDecodeError, KeyError, TypeError):
                snapshot = {}
            if predicate(snapshot):
                wait.matched = True
                break
            if wait.expired:
                break
            time.sleep(0.1)
    require(
        predicate(snapshot),
        f"{missing}: snapshot={snapshot!r}",
        "keep authenticated application event, layout, paint, and present aggregates "
        "in the broker's central performance record",
        locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json"),
    )
    return snapshot


def verify_mutator_process_role_attribution(guest: Guest) -> None:
    """Verifies live installed-runtime process roles (frontend, guardian/chat hosts, sandboxed
    provider) partition the application's aggregate tally; src/performance.rs unit tests own the
    fixed taxonomy and identity-free schema.
    """

    def process_groups(snapshot: dict[str, object]) -> tuple[dict, dict]:
        processes = snapshot.get("processes", {})
        if not isinstance(processes, dict):
            return {}, {}
        applications = processes.get("applications", {})
        role_applications = processes.get("application_roles", {})
        if not isinstance(applications, dict) or not isinstance(
            role_applications, dict
        ):
            return {}, {}
        application = applications.get("mutator", {})
        roles = role_applications.get("mutator", {})
        if not isinstance(application, dict) or not isinstance(roles, dict):
            return {}, {}
        return application, roles

    def has_live_mutator_roots(snapshot: dict[str, object]) -> bool:
        _, roles = process_groups(snapshot)

        def count(name: str) -> int:
            group = roles.get(name, {})
            return int(group.get("processes", 0)) if isinstance(group, dict) else 0

        return (
            count("frontend") >= 1
            and count("guardian_chat_host") >= 2
            and count("provider") + count("provider_descendant") >= 1
        )

    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("process-role attribution requires its scenario deadline")
    observer = ApplicationObserver(guest)
    current = observer.read(deadline)
    roots = tuple(observer.process(launch) for launch in current["launches"]
                  if launch["application_id"] == "mutator")
    if not roots or any(root is None for root in roots):
        raise RuntimeError("process-role attribution has no live canonical Mutator root")
    for root in roots:
        root.require_current(guest)
    baseline = current_performance_snapshot(guest)
    sequence = baseline.get("sequence") if baseline.get("run_id") == current["session_id"] else -1
    if type(sequence) is not int or sequence < -1:
        raise RuntimeError("the baseline performance record has no valid sequence")

    def fresh_roots(snapshot):
        return (snapshot.get("run_id") == current["session_id"]
                and type(snapshot.get("sequence")) is int
                and snapshot["sequence"] > sequence
                and has_live_mutator_roots(snapshot))

    snapshot = await_application_performance(
        guest,
        fresh_roots,
        "the performance record never split the live Mutator process tree by trusted role",
    )
    application, roles = process_groups(snapshot)
    groups = list(roles.values())
    for field in ("processes", "threads", "resident_kib", "major_faults"):
        subtotal = sum(int(group[field]) for group in groups)
        total = int(application[field])
        require(
            subtotal == total,
            f"Mutator role {field} sum {subtotal} differs from application total {total}",
            "assign every application process to exactly one role subtotal",
            locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json"),
        )
    for field in ("cpu_seconds", "cpu_percent"):
        subtotal = sum(float(group[field]) for group in groups)
        total = float(application[field])
        tolerance = max(abs(total), 1.0) * 1e-9
        require(
            abs(subtotal - total) <= tolerance,
            f"Mutator role {field} sum {subtotal} differs from application total {total}",
            "derive role CPU from the same process sample as the application total",
            locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json"),
        )

    after = observer.read(deadline)
    retained = tuple(observer.process(launch) for launch in after["launches"]
                     if launch["application_id"] == "mutator")
    if set(retained) != set(roots):
        raise RuntimeError("the Mutator roots changed across their role sample")
    for root in roots:
        root.require_current(guest)


@dataclass(frozen=True)
class ExpandedTranscriptPerformanceSample:
    """One complete hover burst, after both telemetry stages published it."""

    movements: int
    seconds: float
    event: int
    layout: int
    paint: int
    present: int
    paint_mean_ms: float
    refresh_period_ms: float
    page_flips: int
    stolen_cpu_fraction: float = 0.0
    cpu_busy_percent: float = 0.0
    cpu_cores: int = 0

    @property
    def cpu_starved(self) -> bool:
        # KVM reports time the runnable vCPUs could not execute as steal.
        # Such a window cannot establish a wall-time rendering budget.
        return self.stolen_cpu_fraction >= 0.20

    @property
    def guest_underran(self) -> bool:
        """Halted vCPUs report as idle rather than KVM steal when the host fails to schedule the
        guest; <70% busy across cpu_cores means contention processes never got host CPU and cannot
        establish a wall-time budget or product defect.
        """
        if self.cpu_cores <= 0 or self.cpu_busy_percent <= 0.0:
            return False
        return self.cpu_busy_percent < 70.0 * self.cpu_cores

    @property
    def presented_fps(self) -> float:
        return self.present / max(self.seconds, 0.001)

    def structural_budgets_hold(self) -> bool:
        # Neither relation depends on how much CPU time the VM receives.
        return self.layout <= 1 and self.paint + 1 >= self.present

    def functional_budgets_hold(self) -> bool:
        """Non-throughput runs only require movements >= 40, event >= 20, and
        structural_budgets_hold() regardless of host CPU share given to the guest.
        """
        return (
            self.movements >= 40
            and self.event >= 20
            and self.structural_budgets_hold()
        )

    def non_cadence_budgets_hold(self) -> bool:
        return (
            self.movements >= 40
            and self.event >= 20
            and self.layout <= 1
            # A frame submitted before the baseline snapshot may be presented
            # afterwards, so exactly one more presentation than paint is valid.
            and self.paint + 1 >= self.present
            and self.paint_mean_ms < self.refresh_period_ms
        )

    def meets_budget(self) -> bool:
        return (
            not self.cpu_starved
            and not self.guest_underran
            and self.non_cadence_budgets_hold()
            and self.present >= 20
            and self.presented_fps >= 20.0
        )

    def detail(self) -> str:
        deltas = {
            "event": self.event,
            "layout": self.layout,
            "paint": self.paint,
            "present": self.present,
        }
        page_flip_fps = self.page_flips / max(self.seconds, 0.001)
        return (
            f"movements={self.movements} seconds={self.seconds:.3f} "
            f"deltas={deltas!r} presented_fps={self.presented_fps:.1f} "
            f"page_flip_fps={page_flip_fps:.1f} "
            f"paint_mean_ms={self.paint_mean_ms:.3f} "
            f"refresh_period_ms={self.refresh_period_ms:.3f} "
            f"stolen_cpu_percent={self.stolen_cpu_fraction * 100:.1f} "
            f"cpu_busy_percent={self.cpu_busy_percent:.1f} "
            f"cpu_cores={self.cpu_cores}"
        )


def expanded_transcript_shortfall(
    measured: ExpandedTranscriptPerformanceSample,
) -> tuple[str, str]:
    """CPU steal or guest underrun (<70% * cores) proves host starvation, never a missed product
    rendering budget (seen when a host disk stall left 24 samples at ~half of 2 cores with 0 steal
    and misblamed the transcript).
    """
    host_repair = "restore host scheduling capacity and repeat the focused VM diagnostic"
    if measured.cpu_starved:
        return (
            "the emulated guest lacked CPU time throughout the bounded interaction check: ",
            host_repair,
        )
    if measured.guest_underran:
        return (
            "the emulated guest ran below the contention this check imposes on itself "
            "throughout the bounded interaction check, so no window could establish a "
            "budget: ",
            host_repair,
        )
    return (
        "the 256-call expanded transcript missed its interaction budget: ",
        "reuse one retained transcript snapshot, visit only visible activity rows, and "
        "pace redraws through the compositor frame callback",
    )


def sample_expanded_transcript_until_responsive(
    measure: Callable[[], ExpandedTranscriptPerformanceSample],
    *,
    deadline_seconds: float = EXPANDED_TRANSCRIPT_SAMPLE_DEADLINE_SECONDS,
    clock: Clock = SYSTEM_CLOCK,
) -> list[ExpandedTranscriptPerformanceSample]:
    """Retries cadence misses or starved/underrun windows within one bounded deadline, but returns
    layout/input/paint failures immediately whenever the guest actually ran so real product defects
    are never masked.
    """
    samples: list[ExpandedTranscriptPerformanceSample] = []
    with bounded_wait(
        MarginKind.MUTATOR_STATE, deadline_seconds, clock=clock.monotonic
    ) as wait:
        while True:
            sample = measure()
            samples.append(sample)
            if (
                sample.meets_budget()
                or not sample.structural_budgets_hold()
                or (
                    not sample.cpu_starved
                    and not sample.guest_underran
                    and not sample.non_cadence_budgets_hold()
                )
            ):
                wait.matched = True
                return samples
            if wait.expired:
                return samples


def performance_session_counter(snapshot: dict[str, object], name: str) -> int:
    session = snapshot.get("session", {})
    if not isinstance(session, dict):
        return 0
    counters = session.get("counters", {})
    if not isinstance(counters, dict):
        return 0
    value = counters.get(name, 0)
    return int(value) if isinstance(value, (int, float)) else 0


def cpu_steal_fraction(before: str, after: str) -> float:
    """Read only aggregate CPU ticks; guest/guest_nice already occur in user/nice."""
    def ticks(record: str) -> list[int]:
        fields = record.splitlines()[0].split()
        if len(fields) < 9 or fields[0] != "cpu":
            raise ValueError("guest CPU accounting is unavailable")
        return [int(value) for value in fields[1:9]]

    first, last = ticks(before), ticks(after)
    deltas = [end - start for start, end in zip(first, last)]
    if any(delta < 0 for delta in deltas) or sum(deltas) <= 0:
        raise ValueError("guest CPU accounting reset or did not advance")
    return deltas[7] / sum(deltas)


def start_background_cpu_contention(guest: Guest) -> list[int]:

    group = "/seeddesk-background-work.service"
    cpus = sorted(
        parse_cpu_list(
            guest.ssh(
                f"cat /sys/fs/cgroup{group}/cpuset.cpus.effective"
            ).stdout
        )
    )
    processes: list[int] = []
    try:
        for index, cpu in enumerate(cpus):
            command = (
                (f"nohup env SEEDDESK_BACKGROUND_WORK_SOCKET={locations.resolve('BACKGROUND_WORK_SOCKET_PATH')} "
                f"{locations.resolve('CONTROLLER_PATH')} run-background -- /usr/bin/taskset -c {cpu} "
                f"/usr/bin/sha256sum /dev/zero </dev/null "
                f">/tmp/seeddesk-background-contention-{index}.log 2>&1 & echo $!")  # atomic-write: exempt captured child output; nothing reads it
            )
            processes.append(int(guest.ssh(command).stdout.strip()))

        memberships: list[str] = []
        with bounded_wait(MarginKind.PROCESS_STATE,
                          event_seconds(ACTION_OUTCOME_TIMEOUT, "the contention processes joining their partition")) as wait:
            while not wait.expired:
                memberships = [
                    guest.ssh(f"cat /proc/{pid}/cgroup", check=False).stdout.strip()
                    for pid in processes
                ]
                if all(f"0::{group}" in membership for membership in memberships):
                    wait.matched = True
                    break
                time.sleep(0.05)
        require(
            bool(processes)
            and all(f"0::{group}" in membership for membership in memberships),
            "the background contention processes did not enter their CPU partition",
            "enroll each workload before it starts and preserve the aggregate cgroup for descendants",
            "; ".join(f"cat /proc/{pid}/cgroup" for pid in processes),
        )
        return processes
    except Exception:
        # The wait may have spent what was left of the operation; stopping the
        # contention is cleanup, so it runs outside it.
        with suspend_operation():
            stop_background_cpu_contention(guest, processes)
        raise


def stop_background_cpu_contention(guest: Guest, processes: list[int]) -> None:

    if not processes:
        return
    guest.ssh("kill " + " ".join(str(pid) for pid in processes), check=False)
    with bounded_wait(MarginKind.PROCESS_STATE, 5.0) as wait:
        while not wait.expired:
            if all(
                guest.ssh(f"test ! -e /proc/{pid}", check=False).returncode == 0
                for pid in processes
            ):
                wait.matched = True
                return
            time.sleep(0.05)
    guest.ssh("kill -KILL " + " ".join(str(pid) for pid in processes), check=False)


def verify_expanded_provider_activity_remains_responsive(
    guest: Guest,
    expanded_sequence: int,
    toggle_on_output: tuple[int, int],
) -> None:

    def has_complete_baseline(snapshot: dict[str, object]) -> bool:
        sequence = snapshot.get("sequence", 0)
        return (
            isinstance(sequence, int)
            and sequence >= expanded_sequence + 2
            and all(
                int(application_work_tally(snapshot, name).get("count", 0)) > 0
                for name in ("mutator.layout", "mutator.paint", "mutator.present")
            )
        )

    baseline = await_application_performance(
        guest,
        has_complete_baseline,
        "the expanded Mutator published no application-work baseline",
    )
    # Converts output-0 frame coordinates through the broker-published output rectangle because
    # QEMU's absolute pointer spans the full multi-monitor desktop and would otherwise drift onto
    # the second monitor.
    outputs, pointer_bounds = guest_pointer_space(guest)
    toggle_center = desktop_point(outputs, 0, toggle_on_output)
    off_control = desktop_point(
        outputs,
        0,
        (toggle_on_output[0] - 100, toggle_on_output[1]),
    )
    attempt = 0

    def measure() -> ExpandedTranscriptPerformanceSample:
        nonlocal attempt, baseline
        attempt += 1
        baseline_counts = {
            phase: int(
                application_work_tally(baseline, f"mutator.{phase}").get("count", 0)
            )
            for phase in ("event", "layout", "paint", "present")
        }
        baseline_paint_ms = float(
            application_work_tally(baseline, "mutator.paint").get("total_ms", 0.0)
        )
        baseline_page_flips = performance_session_counter(baseline, "page_flips")

        cpu_before = guest.ssh("head -n 1 /proc/stat").stdout
        measurement_started = time.monotonic()
        movements = 0
        while (
            time.monotonic() - measurement_started
            < EXPANDED_TRANSCRIPT_SAMPLE_SECONDS
        ):
            place_pointer_absolutely(
                guest, toggle_center, pointer_bounds, settle=0.015
            )
            place_pointer_absolutely(
                guest, off_control, pointer_bounds, settle=0.015
            )
            movements += 2
        measured_seconds = time.monotonic() - measurement_started
        cpu_after = guest.ssh("head -n 1 /proc/stat").stdout
        # Fences from the post-burst snapshot (not baseline) and waits for 3 sequence advances to
        # cover the partial broker interval plus both 1s asynchronous stages (Mutator 1s batch ->
        # broker 1s publication) without dropping trailing frames.
        completed_sequence = int(current_performance_snapshot(guest)["sequence"])

        def contains_measured_frames(snapshot: dict[str, object]) -> bool:
            sequence = snapshot.get("sequence", 0)
            presents = int(
                application_work_tally(snapshot, "mutator.present").get("count", 0)
            )
            return (
                isinstance(sequence, int)
                and sequence >= completed_sequence + 3
                and presents > baseline_counts["present"]
            )

        measured = await_application_performance(
            guest,
            contains_measured_frames,
            "hovering the expanded activity produced no measured Mutator frames",
        )
        system = measured.get("system", {})
        if not isinstance(system, dict):
            system = {}
        counts = {
            phase: int(
                application_work_tally(measured, f"mutator.{phase}").get("count", 0)
            )
            for phase in ("event", "layout", "paint", "present")
        }
        deltas = {
            phase: counts[phase] - baseline_counts[phase] for phase in counts
        }
        paint_ms = float(
            application_work_tally(measured, "mutator.paint").get("total_ms", 0.0)
        ) - baseline_paint_ms
        refresh_period_ms = min(
            (
                float(display.get("refresh_period_ms", 0.0))
                for display in measured.get("graphics", {}).get("displays", [])
                if isinstance(display, dict)
                and float(display.get("refresh_period_ms", 0.0)) > 0.0
            ),
            default=16.7,
        )
        sample = ExpandedTranscriptPerformanceSample(
            movements=movements,
            seconds=measured_seconds,
            stolen_cpu_fraction=cpu_steal_fraction(cpu_before, cpu_after),
            cpu_busy_percent=float(system.get("cpu_busy_percent", 0.0) or 0.0),
            cpu_cores=int(system.get("cpu_cores", 0) or 0),
            event=deltas["event"],
            layout=deltas["layout"],
            paint=deltas["paint"],
            present=deltas["present"],
            paint_mean_ms=paint_ms / max(deltas["paint"], 1),
            refresh_period_ms=refresh_period_ms,
            page_flips=(
                performance_session_counter(measured, "page_flips")
                - baseline_page_flips
            ),
        )
        # These records are explicitly content-free. Keeping the exact two
        # documents with a failed VM attempt makes a cadence miss diagnosable
        # without reconstructing a stopped guest's copy-on-write filesystem.
        atomic_file.write_text(guest.work / f"mutator-expanded-performance-{attempt}.json",
            json.dumps(
                {
                    "baseline": baseline,
                    "measured": measured,
                    "sample": sample.detail(),
                    "metrics": asdict(sample),
                    "meets_budget": sample.meets_budget(),
                    "guest_cpu_ticks": {"before": cpu_before, "after": cpu_after},
                },
                sort_keys=True,
                separators=(",", ":"),
            )
            + "\n",
            encoding="utf-8",
        )
        baseline = measured
        return sample

    evidence = (
        locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json; "
        "journalctl -t seeddesk -o cat | grep mutator")
    )
    detail = lambda: "; ".join(
        f"sample {index}: {sample.detail()}"
        for index, sample in enumerate(samples, start=1)
    )
    if measuring_performance():
        contention = start_background_cpu_contention(guest)
        try:
            samples = sample_expanded_transcript_until_responsive(measure)
        finally:
            stop_background_cpu_contention(guest, contention)
        measured = samples[-1]
        headline, repair = expanded_transcript_shortfall(measured)
        require(measured.meets_budget(), headline + detail(), repair, evidence)
    else:
        # Shared hosts in authoritative gates and make check cannot fairly time throughput, so they
        # skip contention and check only functional structure; make measure-vm-performance is the
        # sole real throughput measurement.
        samples = sample_expanded_transcript_until_responsive(measure)
        measured = samples[-1]
        require(
            measured.functional_budgets_hold(),
            "the expanded transcript did not render a coherent interaction: "
            + detail(),
            "reuse one retained transcript snapshot, visit only visible activity "
            "rows, and pace redraws through the compositor frame callback",
            evidence,
        )


def verify_provider_activity_is_interleaved_and_scrollable(
    guest: Guest, journal: str, *, stress_transcript: bool = False
) -> str:
    """VM checks only what a screen proves (Show control between agent messages, expanded pixels,
    physical wheel scroll); headless test
    every_command_an_agent_runs_is_journaled_between_the_messages_around_it owns the 256-call
    journaling and ordering.
    """
    # Whichever turn of the chat this is, it is the next one to complete.
    completed = r"mutator_turn_completed turn=\d+ chat=1 backend=codex"
    completed_before = len(re.findall(completed, journal))
    type_terminal_command(guest, PROVIDER_ACTIVITY_TRIGGER)
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: len(re.findall(completed, log)) > completed_before,
        "the provider-activity fixture turn did not complete",
        "preserve both message items and the command item in their provider order",
        # wait_for_journal dilates PROVIDER_ACTIVITY_TURN_TIMEOUT_SECONDS (120s) rather than
        # widening the constant: 256 guest commands and 512 fsynced items saw 8s zero-CPU stalls at
        # 186% iowait exceed bare 120s while the enclosing experiment still had dilated budget.
        timeout_seconds=PROVIDER_ACTIVITY_TURN_TIMEOUT_SECONDS,
    )

    stable_toggle: tuple[int, int, int, int] | None = None
    stable_since = 0.0

    def activity_control_has_settled(frame: Path) -> bool:
        """Wait out the completed turn's retiring thinking spacer."""
        nonlocal stable_toggle, stable_since
        toggles = provider_activity_toggle_boxes(frame)
        if len(toggles) != 1 or mutator_agent_stop_is_visible(frame):
            stable_toggle = None
            stable_since = 0.0
            return False
        if toggles[0] != stable_toggle:
            stable_toggle = toggles[0]
            stable_since = time.monotonic()
            return False
        return time.monotonic() - stable_since >= 3.0

    collapsed = settle_frame(
        guest,
        "mutator-provider-activity-collapsed",
        activity_control_has_settled,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    toggles = provider_activity_toggle_boxes(collapsed)
    require(
        len(toggles) == 1,
        f"the completed provider run drew {len(toggles)} visible Show controls",
        "draw one chronological provider-activity run for the retained calls",
        f"open {collapsed}",
    )
    toggle = toggles[0]
    bubbles = [
        (left, top, right, bottom)
        for left, top, right, bottom, pixels in ppm_color_components(
            collapsed, MUTATOR_AGENT_BUBBLE_COLOR
        )
        if right - left + 1 >= 100 and bottom - top + 1 >= 25 and pixels >= 800
    ]
    above = [bubble for bubble in bubbles if bubble[3] < toggle[1]]
    below = [bubble for bubble in bubbles if bubble[1] > toggle[3]]
    preceding = max(above, key=lambda bubble: bubble[3], default=None)
    following = min(below, key=lambda bubble: bubble[1], default=None)
    require(
        preceding is not None
        and following is not None
        and toggle[1] - preceding[3] <= 100
        and following[1] - toggle[3] <= 100,
        "the provider Show control is not visibly interleaved between the assistant "
        f"messages around its command: toggle={toggle} bubbles={bubbles!r}",
        "place each activity run after the transcript message its start anchor follows",
        f"open {collapsed}",
    )

    screen_width, screen_height, _ = ppm_image(collapsed)
    toggle_center = ((toggle[0] + toggle[2]) // 2, (toggle[1] + toggle[3]) // 2)
    steer_pointer(
        guest,
        "mutator-provider-activity-show",
        (0, 0, screen_width - 1, screen_height - MENU_BAR_HEIGHT - 1),
        toggle_center,
        tolerance=3,
    )
    # Which control a press there hits is the Mutator's headless test
    # `provider_activity_pointer_toggle_keeps_the_reading_position_and_scrolls_with_messages`;
    # the press here is what a screen shows expanding it.
    click_left_after_guest_acknowledges(guest)
    # Move the pointer off the compact control before measuring its exact fill;
    # the wheel still stands over the same ordinary transcript band.
    steer_pointer(
        guest,
        "mutator-provider-activity-reading",
        (0, 0, screen_width - 1, screen_height - MENU_BAR_HEIGHT - 1),
        (toggle_center[0] - 100, toggle_center[1]),
        tolerance=3,
    )
    expanded = settle_frame(
        guest,
        "mutator-provider-activity-expanded",
        lambda frame: (
            ppm_color_count(frame, PROVIDER_ACTIVITY_COMMAND_COLOR, tolerance=2) >= 30
            and len(provider_activity_toggle_boxes(frame)) == 1
        ),
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    expanded_toggles = provider_activity_toggle_boxes(expanded)
    command_pixels = ppm_color_count(
        expanded, PROVIDER_ACTIVITY_COMMAND_COLOR, tolerance=2
    )
    require(
        len(expanded_toggles) == 1
        and command_pixels >= 30,
        "expanding the provider run drew no shell "
        f"command: before={toggle} after={expanded_toggles!r} pixels={command_pixels}",
        "draw the retained command below its row",
        f"open {collapsed}; open {expanded}",
    )

    if stress_transcript:
        expanded_snapshot = current_performance_snapshot(guest)
        expanded_sequence = int(expanded_snapshot.get("sequence", 0))
        expanded_toggle = expanded_toggles[0]
        verify_expanded_provider_activity_remains_responsive(
            guest,
            expanded_sequence,
            (
                (expanded_toggle[0] + expanded_toggle[2]) // 2,
                (expanded_toggle[1] + expanded_toggle[3]) // 2,
            ),
        )

    expanded_top = expanded_toggles[0][1]
    journal, _wheel_delta = scroll_mutator_down_one_wheel_step(guest, journal)
    scrolled = settle_frame(
        guest,
        "mutator-provider-activity-scrolled",
        lambda frame: (
            ppm_color_count(frame, PROVIDER_ACTIVITY_COMMAND_COLOR, tolerance=2) >= 30
            and (
                not provider_activity_toggle_boxes(frame)
                or min(box[1] for box in provider_activity_toggle_boxes(frame))
                <= expanded_top - 30
            )
        ),
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    scrolled_toggles = provider_activity_toggle_boxes(scrolled)
    scrolled_command_pixels = ppm_color_count(
        scrolled, PROVIDER_ACTIVITY_COMMAND_COLOR, tolerance=2
    )
    require(
        changed_pixels_above_the_bar(expanded, scrolled) > 1_000
        and scrolled_command_pixels >= 30
        and (
            not scrolled_toggles
            or min(box[1] for box in scrolled_toggles) <= expanded_top - 30
        ),
        "a physical wheel step did not move the expanded command with the ordinary "
        f"transcript: before={expanded_toggles!r} after={scrolled_toggles!r}",
        "include every expanded provider row and command line in transcript height and scrolling",
        f"open {expanded}; open {scrolled}; journalctl -t seeddesk -o cat | "
        "grep mutator_pointer_axis",
    )
    return journal


def verify_the_fault_bundle_opens_its_mutator(guest: Guest) -> None:
    """Requires and leaves the guest on the launch VT; VM proves only fault-bundle launch, Super+A
    under one guardian, and VT return (SIGKILL replacement and compositor retirement live in
    frontend::tests::guardian::a_window_killed_under_its_guardian_is_replaced_and_reopens_its_chat
    and headless
    a_dead_programs_window_is_retired_and_its_replacement_under_the_same_launch_takes_its_place).
    """
    reconnect_project = "/home/seedtest/SeedDesk-reconnect"
    guest.ssh(
        f"mkdir -p {reconnect_project}; "
        f"git -C {reconnect_project} init -q -b main; "
        f"git -C {reconnect_project} -c user.name=SeedDesk "
        f"-c user.email=seeddesk@invalid commit -q --allow-empty -m base"
    )
    from .provisioning import fake_provider_settings_command
    guest.ssh(fake_provider_settings_command(reconnect_project))
    guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl-fault",
            "/opt/seeddesk/seeddesk-fault",
            "/opt/seeddesk/seeddesk-desktop-fault",
            guest.application_ids,
            project_root=reconnect_project,
        )
    )
    reconnect_log = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout
    mutators_before = mutator_guardian_pids(guest)
    mapped_before = len(re.findall(MUTATOR_MAPPED_PATTERN, reconnect_log))
    press_key(guest, "meta_l-a")
    reconnect_log, mapped = wait_for_journal(
        guest,
        reconnect_log,
        lambda log: len(re.findall(MUTATOR_MAPPED_PATTERN, log)) > mapped_before,
        20,
    )
    # A miss may have spent what was left of the operation, and fails below
    # whichever guardians run: they are read only for a window that mapped.
    opened = mutator_guardian_pids(guest) - mutators_before if mapped else set()
    require(
        len(opened) == 1
        and len(re.findall(MUTATOR_MAPPED_PATTERN, reconnect_log)) > mapped_before,
        "the fault-enabled session could not open its Mutator",
        "launch the fault bundle and map its Mutator on Super+A",
        "journalctl -t seeddesk -o cat; pgrep -af mutator",
    )
    guardian = next(iter(opened))
    require(
        mutator_frontend_pid(guest, guardian).isdigit(),
        "the fault-enabled Mutator guardian has no frontend child",
        "spawn one mutator-ui child beneath each stable Mutator guardian",
        "ps -ef --forest; journalctl -t seeddesk -o cat",
    )
    switch_display_vt(guest, HOST_DESKTOP_SWITCH_KEY)
    with bounded_wait(MarginKind.SESSION_STATE,
                      event_seconds(FAULT_VT_RETURN_TIMEOUT, "the return to the launch VT")) as wait:
        while not wait.expired:
            if guest.ssh(
                "cat /sys/class/tty/tty0/active"
            ).stdout.strip() == HOST_DESKTOP_TTY:
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip()
        == HOST_DESKTOP_TTY,
        "the fault-enabled session did not return to the launch VT",
        "preserve normal VT switching while a Mutator is open",
        "journalctl -t seeddesk -o cat",
    )


def verify_canonical_desktop_observation(guest: Guest) -> dict:
    """VM verifies live broker-started process identity joins against the kernel; headless test
    the_desktop_observation_is_versioned_bounded_and_content_free owns schema, completeness,
    geometry, and content-free guarantees.
    """

    observation = json.loads(
        guest.ssh("/opt/seeddesk/seeddeskctl observe-desktop").stdout
    )
    terminals = [
        window
        for window in observation.get("windows", [])
        if window.get("application_id") == SEEDTERM_APPLICATION_ID
        and window.get("mapped") is True
    ]
    require(
        terminals
        and any(window.get("focused") is True for window in terminals)
        and all(isinstance(window.get("launch_serial"), int) for window in terminals),
        f"the mapped focused terminal is absent from canonical observation: {terminals!r}",
        "derive mapping, focus and launch identity from canonical windows",
        "/opt/seeddesk/seeddeskctl observe-desktop",
    )
    launch_serials = {window["launch_serial"] for window in terminals}
    launches = [
        launch
        for launch in observation.get("launches", [])
        if launch.get("serial") in launch_serials
        and launch.get("application_id") == SEEDTERM_APPLICATION_ID
    ]
    require(
        launches,
        f"the terminal windows name no enumerated immutable launch: {observation!r}",
        "join canonical windows to broker-tracked launches by exact launch identity",
        "/opt/seeddesk/seeddeskctl observe-desktop",
    )
    for launch in launches:
        process = launch.get("process")
        require(
            isinstance(process, dict)
            and isinstance(process.get("pid"), int)
            and isinstance(process.get("start_ticks"), int),
            f"a live terminal launch has no kernel process identity: {launch!r}",
            "publish PID and start ticks only while the kernel still supplies both",
            "/opt/seeddesk/seeddeskctl observe-desktop",
        )
        stat = guest.ssh(f"cat /proc/{process['pid']}/stat").stdout
        actual_start_ticks = int(stat.rsplit(")", 1)[1].split()[19])
        require(
            actual_start_ticks == process["start_ticks"],
            f"launch {process['pid']} reports start ticks {process['start_ticks']}, "
            f"not the kernel's {actual_start_ticks}",
            "read process identity from the same live process the broker tracks",
            f"cat /proc/{process['pid']}/stat",
        )
    return observation
