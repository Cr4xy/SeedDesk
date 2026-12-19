"""Runner-owned backend exposing a non-input fixture Protocol plus gated-transport experiments;
observation waits use the caller's operation deadline so slow/oversubscribed hosts pass while hard
stalls fail.
"""
from __future__ import annotations

from . import account_locations as locations

import json
import re
import shlex
import uuid

from .configuration import CODEX_CHAT_MODEL
from .core import require
from .keyboard import press_key
from .mutator_chat import (
    await_mutator_diagnostic, chat_identity, send_first_chat_message,
    start_chat_with_model, transcript_path,
)
from .mutator_selection_fixtures import (
    MutatorSelectionSession, SelectionChat, SelectionSweepResult, SelectionTarget,
)
from .mutator_ui import (
    application_work_tally, await_application_performance, current_performance_snapshot,
    open_the_mutator_window,
)
from .operation import StaleObservation, operation_scope
from .optional_providers import (
    remove_provider_installations_for_startup, verify_optional_provider_setup,
)
from .pointer import (
    POINTER_DEVICE_DISPLAY, POINTER_DEVICE_HEAD, absolute_axis, desktop_point,
    guest_pointer_space, hold_pointer_button_after_guest_acknowledges,
    place_pointer_absolutely, release_pointer_button_after_guest_acknowledges,
)
from .visual import bar_clock_is_drawn, ppm_color_components, ppm_color_count, settle_frame
from .visual_constants import MUTATOR_AGENT_BUBBLE_COLOR, MUTATOR_SELECTION_COLOR
import atomic_file


BUTTON_EVDEV_CODE = 272
BUTTON_EVDEV_NAME = "BTN_LEFT"
BUTTON_QEMU_MASK = 1
#: The inter-packet gap that keeps each swept absolute motion its own report to
#: the emulated tablet rather than being folded into the one before it. This
#: paces the injected hand movement; it is not a wait for anything.
SWEEP_PACKET_GAP_SECONDS = 0.004
#: How many selection-colour pixels the swept frame must add over the pre-drag
#: baseline before the highlight is taken to be drawn.
HIGHLIGHT_PIXELS = 400
REQUIRED_TIMINGS = (
    "processing", "paint", "first_input_to_submit", "latest_input_to_submit",
    "first_input_to_present", "latest_input_to_present", "submit_to_present",
    "feedback_delivery", "callback_wait", "turn_gap", "background_work",
)

#: Read the permanent interval records, including intervals published during the
#: synchronous input sweep. Session maxima can belong to an earlier fixture and
#: must never be attributed to this one.
INTERVAL_READER = locations.expand("""import json, sys
run_id, first, last = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
records = []
for leaf in ('history.previous.jsonl', 'history.jsonl'):
    try:
        with open('@PERFORMANCE_DIRECTORY@/' + leaf) as source:
            for line in source:
                row = json.loads(line)
                if row.get('run_id') == run_id and first < row.get('sequence', 0) <= last:
                    interaction = row.get('interval', {}).get('application_interactions', {}).get('mutator.text_selection')
                    if interaction:
                        records.append({'sequence': row['sequence'], 'captured_unix_seconds': row['captured_unix_seconds'], 'interaction': interaction})
    except FileNotFoundError:
        pass
print(json.dumps(records))
""")

TRANSCRIPT_READER = """import json, sys
records = [json.loads(line) for line in open(sys.argv[1])]
messages = {r['item']: r['text'] for r in records if r.get('kind') == 'final'}
print(json.dumps({'messages': len(messages),
                  'lines': sum(len(text.splitlines()) for text in messages.values()),
                  'maximum_message_bytes': max((len(text.encode()) for text in messages.values()), default=0)}))
"""


def selection_motion_commands(start, end, bounds, *, samples=1000):
    """Five triangular sweeps, ending away from the selection anchor."""
    left, top, width, height = bounds
    commands = []
    for sample in range(1, samples + 1):
        progress = (sample / samples * 5) % 2
        fraction = progress if progress <= 1 else 2 - progress
        x = round(start[0] + (end[0] - start[0]) * fraction)
        y = round(start[1] + (end[1] - start[1]) * fraction)
        commands.append(("input-send-event", {
            "device": POINTER_DEVICE_DISPLAY, "head": POINTER_DEVICE_HEAD,
            "events": [
                {"type": "abs", "data": {"axis": "x", "value": absolute_axis(x - left, width)}},
                {"type": "abs", "data": {"axis": "y", "value": absolute_axis(y - top, height)}},
            ],
        }))
    return commands


def selection_work_delta(before, after):
    """Subtract counters; a previous pause is never this drag's maximum."""
    if before["run_id"] != after["run_id"] or after["sequence"] <= before["sequence"]:
        raise ValueError("selection measurement crossed a session or reversed its snapshot sequence")
    phases = {}
    for phase in ("event", "layout", "paint", "present"):
        old = application_work_tally(before, f"mutator.{phase}")
        new = application_work_tally(after, f"mutator.{phase}")
        count = int(new["count"]) - int(old["count"])
        elapsed = float(new["total_ms"]) - float(old["total_ms"])
        if count < 0 or elapsed < 0:
            raise ValueError("selection measurement counters went backwards")
        phases[phase] = {"count": count, "total_ms": elapsed,
                         "mean_ms": elapsed / count if count else None}
    return phases


class GuestMutatorSelectionFixtures:

    def __init__(self, guest, bridge, observations, executor, receivers, adapter):
        self._guest, self._bridge, self._observations = guest, bridge, observations
        self._executor, self._receivers, self._adapter = executor, receivers, adapter
        self._token = guest.observation_authority.capture()
        self._allocation = uuid.uuid4().hex
        self._session = None
        self._journal = None
        self._recorded = {}
        self._prepared_chats = frozenset()
        self._button_held = False
        self._retired = False

    def _live(self):
        self._token.check()
        if self._retired:
            raise StaleObservation("the conversation-selection fixture has retired")

    def _require_session(self, session):
        self._live()
        if (type(session) is not MutatorSelectionSession or session != self._session
                or self._journal is None):
            raise StaleObservation("this is not the live conversation-selection session")

    def _require_chat(self, chat):
        self._live()
        if (type(chat) is not SelectionChat or chat.session != self._session
                or chat.chat_id not in self._prepared_chats):
            raise StaleObservation("this chat was not opened by the live selection session")

    def _await_diagnostic(self, condition, failure, repair, *, deadline):
        self._journal = await_mutator_diagnostic(
            self._guest, self._journal, condition, failure, repair,
            timeout_seconds=deadline.remaining,
        )


    def open_session(self, *, deadline):
        # Deferred: the ordinary conversation case imports UI helpers too, and a
        # top-level edge here would import the launcher before the package is built.
        from .mutator_session import launch_mutator_session

        self._live()
        if self._session is not None:
            raise RuntimeError("the conversation-selection session was already launched")
        with operation_scope(deadline, guest=self._guest) as deadline:
            remove_provider_installations_for_startup(self._guest)
            launch_mutator_session(self._guest)
            settle_frame(self._guest, "selection-bar", bar_clock_is_drawn,
                         deadline_seconds=deadline.remaining)
            open_the_mutator_window(self._guest)
            self._journal = verify_optional_provider_setup(self._guest)
            self._session = MutatorSelectionSession(self._allocation)
            return self._session

    def prepare_chat(self, session, chat_id, messages, lines, *, deadline):
        self._require_session(session)
        if type(chat_id) is not int or type(messages) is not int or type(lines) is not int:
            raise TypeError("a prepared chat needs its integer identity, message and line counts")
        if chat_id in self._prepared_chats:
            raise RuntimeError("this selection chat identity was already prepared")
        with operation_scope(deadline, guest=self._guest) as deadline:
            self._journal = start_chat_with_model(
                self._guest, self._journal, CODEX_CHAT_MODEL, chat_id)
            self._journal = send_first_chat_message(
                self._guest, self._journal, chat_id, f"Selection fixture {messages} {lines}")
            self._await_diagnostic(
                lambda log: f"mutator_turn_completed turn=1 chat={chat_id} backend=codex" in log,
                "the selection fixture did not finish its synthetic provider turn",
                "inspect the isolated provider double and transcript projection",
                deadline=deadline)
            self._prepared_chats = self._prepared_chats | {chat_id}
            return SelectionChat(session, chat_id, messages, lines)


    def verify_transcript(self, chat, *, deadline):
        self._require_chat(chat)
        with operation_scope(deadline, guest=self._guest):
            path = transcript_path(chat_identity(self._journal, chat.chat_id))
            recorded = json.loads(self._guest.ssh(
                f"python3 -c {shlex.quote(TRANSCRIPT_READER)} {shlex.quote(path)}"
            ).stdout)
            require(recorded["messages"] == chat.messages
                    and recorded["lines"] == chat.messages * chat.lines
                    and recorded["maximum_message_bytes"] <= 256 * 1024,
                    "the selection fixture was missing or exceeded the retained-message bound",
                    "preserve the requested synthetic message and line counts before measuring",
                    f"inspect {path}")
            self._recorded[chat.chat_id] = recorded

    def locate_selection(self, chat, *, deadline):
        self._require_chat(chat)

        def bubbles(frame):
            return [box for box in ppm_color_components(frame, MUTATOR_AGENT_BUBBLE_COLOR)
                    if box[2] - box[0] > 160 and box[3] - box[1] > 120]

        with operation_scope(deadline, guest=self._guest) as deadline:
            frame = settle_frame(self._guest, f"selection-{chat.chat_id}-before",
                                 lambda image: bool(bubbles(image)),
                                 deadline_seconds=deadline.remaining)
            unselected_pixels = ppm_color_count(frame, MUTATOR_SELECTION_COLOR, tolerance=2)
            left, top, right, bottom, _ = max(bubbles(frame), key=lambda box: box[4])
            outputs, bounds = guest_pointer_space(self._guest)
            start = desktop_point(outputs, 0, (left + 40, top + 45))
            end = desktop_point(outputs, 0, (min(right - 25, left + 240), bottom - 45))
            return SelectionTarget(chat, (left, top, right, bottom), start, end, bounds,
                                   unselected_pixels)


    def run_sweep(self, target, *, deadline):
        if type(target) is not SelectionTarget:
            raise TypeError("the measured drag needs its owned selection target")
        chat = target.chat
        self._require_chat(chat)
        left, top, right, bottom = target.bubble_bounds
        start, end, bounds = target.start, target.end, target.bounds
        unselected_pixels = target.unselected_pixels
        with operation_scope(deadline, guest=self._guest) as deadline:
            place_pointer_absolutely(self._guest, start, bounds)
            hold_pointer_button_after_guest_acknowledges(
                self._guest, BUTTON_QEMU_MASK, BUTTON_EVDEV_CODE, BUTTON_EVDEV_NAME,
                deadline_seconds=deadline.remaining)
            self._button_held = True
            before_transcript = self._journal.count("target=Some(Transcript)")
            try:
                self._await_diagnostic(
                    lambda log: log.count("target=Some(Transcript)") > before_transcript,
                    "the selection press did not reach conversation text",
                    "keep the measured sweep inside the visible plain-text bubble",
                    deadline=deadline)
                releases = self._journal.count("mutator_pointer_release ")
                standing = current_performance_snapshot(self._guest)
                baseline = await_application_performance(
                    self._guest,
                    lambda sample: sample["sequence"] >= standing["sequence"] + 3,
                    "selection setup did not publish a complete baseline",
                    deadline_seconds=deadline.remaining)
                commands = selection_motion_commands(start, end, bounds)
                started = deadline.clock.monotonic()
                replies = self._guest.qmp_many(commands, _packet_gap=SWEEP_PACKET_GAP_SECONDS)
                injected_seconds = deadline.clock.monotonic() - started
                require(len(replies) == len(commands)
                        and all("error" not in reply for reply in replies),
                        "QEMU refused part of the selection sweep",
                        "inspect the addressed input transport",
                        "inspect the retained QEMU log")
            finally:
                release_pointer_button_after_guest_acknowledges(
                    self._guest, BUTTON_EVDEV_CODE, BUTTON_EVDEV_NAME,
                    deadline_seconds=deadline.remaining)
                self._button_held = False
            self._await_diagnostic(
                lambda log: log.count("mutator_pointer_release ") > releases,
                "the Mutator did not finish the measured selection gesture",
                "inspect the input queue after the final sweep packet",
                deadline=deadline)
            completed_after_seconds = deadline.clock.monotonic() - started
            swept = settle_frame(
                self._guest, f"selection-{chat.chat_id}-swept",
                lambda image: ppm_color_count(image, MUTATOR_SELECTION_COLOR, tolerance=2)
                              - unselected_pixels > HIGHLIGHT_PIXELS,
                deadline_seconds=deadline.remaining)
            visible_after_seconds = deadline.clock.monotonic() - started
            finished = current_performance_snapshot(self._guest)
            measured = await_application_performance(
                self._guest,
                lambda sample: sample["sequence"] >= finished["sequence"] + 3,
                "the selection sweep did not publish its final application measurements",
                deadline_seconds=deadline.remaining)
            phases = selection_work_delta(baseline, measured)
            interactions = json.loads(self._guest.ssh(
                f"python3 -c {shlex.quote(INTERVAL_READER)} {shlex.quote(baseline['run_id'])} "
                f"{baseline['sequence']} {measured['sequence']}"
            ).stdout)
            self._check_interval_records(interactions, chat.messages)
            broker_counters = self._broker_counter_delta(baseline, measured)
            highlight_pixels_added = (ppm_color_count(swept, MUTATOR_SELECTION_COLOR, tolerance=2)
                                      - unselected_pixels)
            report = {
                "schema": 1,
                "fixture": {"messages": chat.messages, "lines_per_message": chat.lines,
                            "recorded": self._recorded.get(chat.chat_id)},
                "window": {
                    "logical_size": list(map(int, re.findall(
                        r"mutator_window_configure activated=[a-z]+ width=([0-9]+) height=([0-9]+)",
                        self._journal,
                    )[-1])),
                    "render_scale": float(re.findall(
                        r"mutator_window_scale scale=([0-9.]+)", self._journal)[-1]),
                    "bubble_bounds": [left, top, right, bottom],
                },
                "input": {"packets": len(commands), "requested_gap_seconds": SWEEP_PACKET_GAP_SECONDS,
                          "elapsed_seconds": injected_seconds, "start": start, "end": end},
                "selection_visible_after_seconds": visible_after_seconds,
                "release_observed_after_seconds": completed_after_seconds,
                "highlight_pixels_added": highlight_pixels_added,
                "phases": phases, "baseline": baseline, "measured": measured,
                "interaction_intervals": interactions,
                "broker_counters": broker_counters,
                "coverage": "Real pointer drag, selection highlight, frame callbacks and permanent "
                            "interaction records with compositor presentation timestamps. "
                            "Release/visibility times include observer polling and transport. "
                            "Counter window includes setup publication and final drain; frame counts are "
                            "not input-to-photon latency or exact drag FPS. The standard guest's window "
                            "and render scale do not reproduce a high-refresh HiDPI host. "
                            "No timing pass/fail threshold.",
            }
            atomic_file.write_text(self._guest.work / f"mutator-selection-performance-{chat.chat_id}.json",
                json.dumps(report, indent=2) + "\n", encoding="utf-8")
            return SelectionSweepResult(
                present_frames=phases["present"]["count"],
                highlight_pixels_added=highlight_pixels_added,
                selection_visible_after_seconds=visible_after_seconds,
                release_observed_after_seconds=completed_after_seconds)

    def _check_interval_records(self, interactions, messages):
        timings = [row["interaction"]["timings"] for row in interactions]
        for name in REQUIRED_TIMINGS:
            samples = [row[name] for row in timings if name in row]
            require(samples and sum(sample["count"] for sample in samples) > 0,
                    f"the permanent selection record has no fresh {name} measurement",
                    "inspect the selection tracker, recorder version and presentation clock",
                    locations.expand("read @PERFORMANCE_DIRECTORY@/history.jsonl"))
            require(all(sum(sample["histogram"]) == sample["count"]
                        and sample["worst"]["view"] == "conversation"
                        and sample["worst"]["items"] >= messages
                        for sample in samples),
                    "the permanent selection histogram or fixture context is inconsistent",
                    "preserve numeric context and every observation across reporting intervals",
                    "inspect the retained selection performance report")

    @staticmethod
    def _broker_counter_delta(baseline, measured):
        old_counters = baseline.get("session", {}).get("counters", {})
        new_counters = measured.get("session", {}).get("counters", {})
        return {
            name: (new_counters[name] - old_counters[name]
                   if name in old_counters and name in new_counters else None)
            for name in ("pointer_motions", "pointer_motions_coalesced", "frames_queued", "page_flips")
        }

    def copy_selection(self, chat, *, deadline):
        self._require_chat(chat)
        with operation_scope(deadline, guest=self._guest) as deadline:
            copies = self._journal.count("mutator_clipboard_copy bytes=")
            press_key(self._guest, "ctrl-c")
            self._await_diagnostic(
                lambda log: log.count("mutator_clipboard_copy bytes=") > copies,
                "the visible transcript selection could not be copied",
                "inspect selection endpoints and clipboard delivery",
                deadline=deadline)


    def capture_failure(self, error, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            try:
                self._guest.hmp(
                    f"screendump {self._guest.work / 'mutator-selection-failure.ppm'}")
            except Exception as diagnostic:
                error.add_note(f"selection failure frame was unavailable: {diagnostic}")
            try:
                from .interactive import semantic_ui_inventory

                inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
                atomic_file.write_text(self._guest.work / "mutator-selection-failure-inventory.json",
                    json.dumps(inventory, indent=2) + "\n", encoding="utf-8")
            except Exception as diagnostic:
                error.add_note(f"selection failure inventory was unavailable: {diagnostic}")


    def retire_dependents(self, *, deadline):
        """No child process outlives the drag; the button is released in-experiment."""
        self._token.check()
        self._retired = True
        deadline.check("retiring conversation-selection dependents")

    def restore_resources(self, *, deadline):
        """Assert no owned native launch leaked; the runner tears down the guest."""
        self._token.check()
        self._retired = True
        with operation_scope(deadline, guest=self._guest):
            self._bridge.require_native_retired()
