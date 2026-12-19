"""Declared physical experiments for wizard steps (which publish no per-step control values),
confirmation re-arming press refusal, fault injection, and rotated touch, sharing privileged reads
and proving outcomes.
"""
from __future__ import annotations

import copy
import json
from dataclasses import dataclass

from .display_configuration_fixture_backend import window_identities_of
from .display_configuration_observations import (
    Confirmation, SettingsPanel, first_modeset_precedes_injected_failure, fresh_touch_down,
    matching_touch_release, touch_baseline, require_color_custody,
)
from .display_configuration_fixtures import (
    ConfirmPending, DisplayConfigurationExperiment, MirrorInteraction, ModesetRollback,
    OpenApply, PortraitTouch, SourceCapture, ColorApply, ColorEdit, ColorFrame, ColorVt,
)
from .interactive import desktop_label_matches, semantic_ui_inventory
from .journal import journal_snapshot, screen_captures, wait_for_journal, journal_events
from .application_operations import new_journal_lines
from .clipboard_payload import wayland_clipboard_png
from .configuration import HOST_DESKTOP_VT
from .keyboard import press_key
from .media import copy_one_screen
from .operation import (
    Deadline, StaleObservation, cleanup_on_failure, operation_scope, own_resource, release_resource,
)
from .pointer import click_left, click_right, place_pointer_with_relative_mouse
from .touch_input import qmp_multitouch_event, send_multitouch_frame
from .scheduling import DelayLane, sleep_for
from .visual_constants import ACTION_OUTCOME_TIMEOUT

INCONCLUSIVE_SOURCE_STATUSES = frozenset({"truncated", "unavailable"})


@dataclass(frozen=True)
class DisplayConfigurationExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def _bounded(deadline, seconds):
    return deadline.cap(seconds)


def _pause(deadline, seconds=0.15):
    sleep_for(min(seconds, deadline.remaining), lane=DelayLane.OBSERVATION, deadline=deadline)



def lookup_desktop_label(inventory, label):
    """Search `seeddesk-desktop` inventory for `label` and return `(node, conclusive_miss)`; a miss
    in a truncated prefix is not conclusive because the control may lie past the bound.
    """
    for source in inventory.get("sources", []):
        if source.get("application_id") != "seeddesk-desktop":
            continue
        nodes = source.get("nodes")
        if not isinstance(nodes, list):
            nodes = []
        for node in nodes:
            if desktop_label_matches(node.get("label"), label):
                return node, False
        if source.get("status") in INCONCLUSIVE_SOURCE_STATUSES:
            return None, False
        return None, True
    return None, False


def display_confirmation_close(inventory):
    """Return the modal notice's own Close node; `seeddesk-desktop` enumerates every window's
    title-bar Close too, so matching by label alone would close the test's retained application
    window.
    """
    for source in inventory.get("sources", []):
        if source.get("application_id") != "seeddesk-desktop":
            continue
        nodes = source.get("nodes", [])
        for node in nodes:
            if node.get("label") != "Close":
                continue
            parent = node.get("parent")
            if not isinstance(parent, int) or not 0 <= parent < len(nodes):
                continue
            if nodes[parent].get("label") == "Display confirmation":
                return node
    return None


def _display_notice_close(guest):
    return display_confirmation_close(semantic_ui_inventory(guest))


def _find_node(guest, label, enabled=None):
    node, _miss = lookup_desktop_label(semantic_ui_inventory(guest), label)
    if node is None:
        return None
    if enabled is None or node["interaction"]["enabled"] == enabled:
        return node
    return None


def _node(guest, label, deadline, enabled=None):
    limit = _bounded(deadline, ACTION_OUTCOME_TIMEOUT)
    saw_conclusive_miss = saw_label = False
    while not limit.expired:
        node, conclusive_miss = lookup_desktop_label(semantic_ui_inventory(guest), label)
        if node is not None:
            saw_label = True
            if enabled is None or node["interaction"]["enabled"] == enabled:
                return node
        elif conclusive_miss:
            saw_conclusive_miss = True
        _pause(limit)
    if not saw_label and not saw_conclusive_miss:
        raise StaleObservation(
            f"the visible shell inventory stayed incomplete while looking for {label!r}")
    raise StaleObservation(f"the visible shell did not report {label!r}")



def _point(guest, backend, x, y, deadline):
    outputs = backend.read_observation(deadline)["outputs"]
    rectangles = [output["geometry"] for output in outputs]
    left = min(rectangle["x"] for rectangle in rectangles)
    top = min(rectangle["y"] for rectangle in rectangles)
    right = max(rectangle["x"] + rectangle["width"] for rectangle in rectangles)
    bottom = max(rectangle["y"] + rectangle["height"] for rectangle in rectangles)
    place_pointer_with_relative_mouse(guest, (x, y), (left, top, right - left, bottom - top))


def _click_node(guest, backend, node, deadline):
    rectangle = node["region"]["spans"][0]["rectangle"]
    x = rectangle["x"] + rectangle["width"] // 2
    y = rectangle["y"] + rectangle["height"] // 2
    _point(guest, backend, x // 1024, y // 1024, deadline)
    click_left(guest)


def _click(guest, backend, label, deadline):
    # The confirmation ignores presses for the first half second it stands, and
    # re-arms that refusal whenever the outputs move under it, so wait for the
    # shell's own enabled bit rather than for a press timed from this side.
    _click_node(guest, backend, _node(guest, label, deadline, enabled=True), deadline)


def _step(guest, backend, label, forward, deadline):
    _click(guest, backend, f"{'Next' if forward else 'Previous'}: {label}", deadline)


def _dismiss_display_notice(guest, backend, deadline):
    limit = _bounded(deadline, ACTION_OUTCOME_TIMEOUT)
    while not limit.expired:
        node = _display_notice_close(guest)
        if node is None:
            return
        if not node.get("interaction", {}).get("enabled", True):
            _pause(limit)
            continue
        _click_node(guest, backend, node, limit)
        settled = _bounded(limit, 2)
        gone = False
        while not settled.expired:
            if _display_notice_close(guest) is None:
                gone = True
                break
            _pause(settled)
        if gone:
            return
        # After a timed-out revert a click can still miss: the confirmation is
        # drawn on every output and the pointer has just come back from a
        # rotated layout. Escape dismisses only a finished notice.
        press_key(guest, "esc")
        _pause(limit, 0.2)
    raise StaleObservation("the standing display notice did not close")


def _open_settings(guest, backend, deadline):
    """Dismiss any modal notice and open Display settings; looping dismiss+lookup avoids host-speed
    races because the tray control is hidden while a finished transaction's modal notice covers the
    shell.
    """
    limit = _bounded(deadline, 40)
    while True:
        _dismiss_display_notice(guest, backend, limit)
        settings = _find_node(guest, "Display settings", enabled=True)
        if settings is not None:
            _click_node(guest, backend, settings, limit)
            break
        if limit.expired:
            raise StaleObservation("the visible shell did not report 'Display settings'")
        _pause(limit, 0.3)
    _node(guest, "Resolution", limit)


def _close_settings(guest, backend, deadline):
    panel = backend._await(deadline, "the exact Settings panel",
        lambda: SettingsPanel.observe(semantic_ui_inventory(guest)))
    close = backend._await(deadline, "the Settings panel's own enabled Close",
        lambda: panel.close_button(semantic_ui_inventory(guest)))
    _click_node(guest, backend, close, deadline)
    backend._await(deadline, "the exact Settings panel retiring",
        lambda: True if panel.retired(semantic_ui_inventory(guest)) else None)



def bind_display_configuration_experiments(guest, backend):
    def open_apply(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            _open_settings(guest, backend, deadline)
            for step, forward in parameters.steps:
                _step(guest, backend, step.value, forward, deadline)
            _click(guest, backend, "Apply", deadline)
            # The confirmation standing means Apply landed; the body verifies
            # the geometry and store before resolving it.
            backend._confirmation = backend._await(
                deadline, "the exact pending display work",
                lambda: Confirmation.pending(semantic_ui_inventory(guest)))
            backend._confirmation_store = backend._read_stored(deadline)

    def confirm(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            pending = backend._confirmation
            if pending is None:
                raise StaleObservation("no exact pending display work was retained")
            button = backend._await(deadline, "the exact confirmation's enabled control",
                lambda: pending.button(semantic_ui_inventory(guest), parameters.action.value))
            applied = backend.read_observation(deadline)
            _click_node(guest, backend, button, deadline)
            kept = parameters.action.value == "Keep"
            backend._await(deadline, "the exact display work's completed result",
                lambda: True if pending.completed(semantic_ui_inventory(guest), kept=kept) else None)
            if kept:
                stored = backend._read_stored(deadline)
                color_pending = backend._color_pending_store
                if isinstance(color_pending, dict):
                    backend._color_expected_store = backend._await(deadline,
                        "the exact complete accepted color store", lambda:
                        backend.accepted_color_store(color_pending, deadline))
                elif stored == backend._confirmation_store or not stored.displays:
                    raise StaleObservation("the completed Keep did not persist its changed configuration")
                adopted = backend.read_observation(deadline)
                # Keep's semantic work and modal retirement are established
                # above. Await a composition no older than that resulting
                # scene on both physical outputs, including the hidden mirror.
                current = backend.physical_configuration(deadline, after_scene=adopted["scene_revision"])
                actual = {row["name"]: row for row in current["outputs"]}
                if (applied["session_id"] != current["session"]
                        or set(actual) != {row["name"] for row in applied["outputs"]}
                        or any(row["geometry"] != actual[row["name"]]["geometry"]
                               or row["scale_percent"] != actual[row["name"]]["scale_percent"]
                               or row["rendering"]["incarnation"] != actual[row["name"]]["incarnation"]
                               for row in applied["outputs"])):
                    raise StaleObservation("the configuration changed while its exact Keep was saving")
                backend.verify_stored_physical(stored, current)
            elif isinstance(backend._color_pending_store, dict):
                if backend._store_document(deadline) != backend._color_expected_store:
                    raise StaleObservation("Revert saved proposed color preferences")
            backend._color_pending_store = None
            backend._confirmation = None

    def portrait_touch(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            observation = backend.read_observation(deadline)
            window = next(window for window in observation["windows"]
                          if window.get("application_id") == "desktop-entry"
                          and window["mapped"] and window["shown"])
            rectangle = window["geometry"]
            output = observation["outputs"][0]["geometry"]
            output_lifetime = observation["outputs"][0].get("rendering", {}).get("incarnation")
            if output_lifetime is None or window.get("client_process") is None:
                raise StaleObservation("the touch fixture lacks its output lifetime or client birth")
            report_command = backend.probe_report_command(observation)
            owner = window_identities_of(observation)

            def require_consumer(current):
                target = next((item for item in current["windows"] if item["id"] == window["id"]), None)
                if (window_identities_of(current) != owner or target is None
                        or target.get("client_process") != window["client_process"]
                        or target["geometry"] != rectangle
                        or current["outputs"][0].get("rendering", {}).get("incarnation") != output_lifetime):
                    raise StaleObservation("the portrait touch consumer was replaced")

            def report():
                require_consumer(backend.read_observation(deadline))
                read = guest.ssh(report_command, check=False)
                # A receipt belongs to the same canonical client/output on
                # both sides of the private-file read, including failed reads.
                require_consumer(backend.read_observation(deadline))
                if read.returncode != 0:
                    return None
                try:
                    return json.loads(read.stdout)
                except ValueError:
                    return None

            positions = []
            receipts = []
            for index, (dx, dy) in enumerate(((0, 0), (40, 30))):
                baseline = backend._await(deadline, "the touch consumer's idle report", report)
                sequence = touch_baseline(baseline)
                x = rectangle["x"] + rectangle["width"] // 3 + dx
                y = rectangle["y"] + rectangle["height"] // 3 + dy

                def touched():
                    current = report() or {}
                    down = current.get("last_touch_down")
                    if not down or down.get("sequence", 0) <= sequence:
                        return None
                    size = current.get("surface_size")
                    if (not isinstance(size, list) or len(size) != 2 or size[0] != rectangle["width"]
                            or not 0 < size[1] <= rectangle["height"]):
                        raise StaleObservation("the touch consumer has no exact configured client size")
                    expected = (x - rectangle["x"], y - rectangle["y"] - (rectangle["height"] - size[1]))
                    return fresh_touch_down(current, sequence, expected)
                # The fixture touchscreen is associated with physical connector
                # zero. Send raw native axes for the clockwise-rotated upright
                # client point.
                native_x = int((1 - (y - output["y"]) / output["height"]) * 0x7FFF)
                native_y = int((x - output["x"]) / output["width"] * 0x7FFF)
                tracking = 701 + index
                release = [qmp_multitouch_event("end", 0, -1, "x", native_x)]

                def cleanup_touch():
                    with operation_scope(Deadline.after(15, clock=deadline.clock), guest=guest):
                        send_multitouch_frame(guest, release)

                resource = (id(guest), "display-portrait-touch", tracking)
                own_resource(resource, cleanup_touch)
                with cleanup_on_failure(cleanup_touch):
                    send_multitouch_frame(guest, [
                        qmp_multitouch_event("begin", 0, tracking, "x", native_x),
                        qmp_multitouch_event("data", 0, tracking, "x", native_x),
                        qmp_multitouch_event("data", 0, tracking, "y", native_y)])
                    down = backend._await(deadline, "the new portrait touch reaching its exact consumer", touched)
                    send_multitouch_frame(guest, release)

                    def released():
                        current = report() or {}
                        return current if matching_touch_release(current, down) else None

                    after_release = backend._await(deadline, "that exact contact's matching release", released)
                    release_resource(resource)
                positions.append(down["position"])
                receipts.append({"baseline": sequence, "down": down, "up": after_release["last_touch_up"]})
            if not (abs(positions[1][0] - positions[0][0] - 40) < 1
                    and abs(positions[1][1] - positions[0][1] - 30) < 1):
                raise StaleObservation(
                    f"portrait touch axes or scale disagree with the upright client: {positions}")
            print("display_portrait_touch " + json.dumps({
                "session": owner.session_id, "window": window["id"],
                "client_process": window["client_process"], "output_incarnation": output_lifetime,
                "contacts": receipts,
            }, separators=(",", ":")), flush=True)

    def source_capture(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            # This fixture retains the source at 100%; upright logical and
            # capture dimensions therefore agree even though portrait scanout
            # axes do not.
            _point(guest, backend, 70, 70, deadline)
            before = len(screen_captures(journal_snapshot(guest)))
            copy_one_screen(guest)
            captures = screen_captures(journal_snapshot(guest))[before:]
            if len(captures) != 1:
                raise StaleObservation("the display source copy did not produce one fresh capture")
            capture = captures[0]
            if (int(capture["width"]), int(capture["height"])) != (parameters.width, parameters.height):
                raise StaleObservation(
                    "screen capture did not use the upright shared source dimensions")

    def mirror_interaction(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            observation = backend.read_observation(deadline)
            window = next(window for window in observation["windows"]
                          if window.get("application_id") == "desktop-entry"
                          and window.get("mapped") and window.get("shown"))
            rectangle = window["geometry"]
            _point(guest, backend, rectangle["x"] + rectangle["width"] // 2,
                   rectangle["y"] + rectangle["height"] // 2, deadline)
            log = journal_snapshot(guest)
            before = log.count('"event":"popup_created"')
            click_right(guest)
            _, created = wait_for_journal(
                guest, log, lambda current: current.count('"event":"popup_created"') > before,
                min(ACTION_OUTCOME_TIMEOUT, deadline.remaining))
            if not created:
                raise StaleObservation("the mirrored client did not create its popup")
            backend.verify_mirrored_scanout("popup", deadline=deadline)
            press_key(guest, "esc")
            _point(guest, backend, 70, 70, deadline)
            backend.verify_mirrored_scanout("cursor", deadline=deadline)

    def modeset_rollback(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            # Verify DRM rollback (without timeout or Keep) after a pre-experiment restart under the
            # faulted controller; restarts cannot occur mid-experiment because the bridge treats the
            # running experiment as a pending operation.
            log = journal_snapshot(guest)
            before_mapped = log.count('"event":"application_mapped"')
            press_key(guest, "meta_l-q")
            _, mapped = wait_for_journal(
                guest, log,
                lambda current: current.count('"event":"application_mapped"') > before_mapped,
                min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            if not mapped:
                raise StaleObservation("no application mapped for partial-modeset recovery")
            fault_identities = window_identities_of(backend.read_observation(bound))
            before_failure = backend._read_layout(bound)
            before_physical = backend.physical_configuration(bound)
            _open_settings(guest, backend, bound)
            _step(guest, backend, "Resolution", False, bound)
            _step(guest, backend, "Selected display", True, bound)
            _step(guest, backend, "Resolution", False, bound)
            log = journal_snapshot(guest)
            failure_text = "injected second-output modeset failure"
            prior_failures = log.count(failure_text)
            _click(guest, backend, "Apply", bound)
            current_log, failed = wait_for_journal(
                guest, log,
                lambda current: current.count(failure_text) > prior_failures,
                min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            if not failed:
                raise StaleObservation(
                    "the partial-modeset fixture never reached its second changed output")
            if not first_modeset_precedes_injected_failure(log, current_log, before_physical["modes"][0]):
                raise StaleObservation("the injected second failure has no fresh successful first modeset")
            backend.await_layout(before_failure, deadline=bound)
            backend.await_physical_rollback(before_physical, bound)
            if window_identities_of(backend.read_observation(bound)) != fault_identities:
                raise StaleObservation(
                    "a partial modeset failure replaced an application or canonical window")
            if backend._read_stored(bound) != parameters.accepted:
                raise StaleObservation("a partial modeset failure saved rejected preferences")
            _open_settings(guest, backend, bound)
            _close_settings(guest, backend, bound)
            if window_identities_of(backend.read_observation(bound)) != fault_identities:
                raise StaleObservation("closing Settings changed a retained application window")
            backend.verify_mirrored_scanout("rollback", deadline=bound)

    def color_apply(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            if type(parameters.edit) is not ColorEdit:
                raise TypeError("the SDR trial names one finite color edit")
            _dismiss_display_notice(guest, backend, deadline)
            _open_settings(guest, backend, deadline)
            # The settings subpage can survive closing; select Color only
            # when the complete current panel reports its Color tab.
            if _find_node(guest, "Color", enabled=True) is not None:
                _click(guest, backend, "Color", deadline)
            _node(guest, "Apply color settings", deadline, enabled=True)
            proposed = copy.deepcopy(backend._color_expected_store)
            prefs = proposed["generation"]["display_color"]
            if parameters.edit is ColorEdit.REMOVE_MIRROR_PROFILE:
                # Explicit canonical output.index binds wizard selection to a
                # name already proven by PCI/EDID, not enumeration position.
                observation = backend.read_observation(deadline)
                selected = next(row["index"] for row in observation["outputs"]
                                if row["name"] == backend._color_mirror)
                for _ in range(len(observation["outputs"])):
                    _step(guest, backend, "Display", False, deadline)
                for _ in range(selected):
                    _step(guest, backend, "Display", True, deadline)
                _click(guest, backend, "Remove profile", deadline)
                prefs["profiles"] = [row for row in prefs["profiles"]
                                     if row["connector"] != backend._color_mirror]
            else:
                _step(guest, backend, "Night Light", False, deadline)
                prefs["mode"] = "off"
            backend._confirmation_store = backend._read_stored(deadline)
            _click(guest, backend, "Apply color settings", deadline)
            backend._confirmation = backend._await(deadline, "the exact pending SDR color trial", lambda:
                Confirmation.pending(semantic_ui_inventory(guest)))
            # Pending pixels are dimmed by the genuine confirmation. Prove a
            # current scanout, but compare opaque client colors only after its
            # exact terminal result and the prompt's retirement.
            backend.color_frames(deadline)
            if backend._store_document(deadline) != backend._color_expected_store:
                raise StaleObservation("the pending color trial was prematurely persisted")
            backend._color_pending_store = proposed

    def color_frame(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            _dismiss_display_notice(guest, backend, deadline)
            # Explicit movement from a different point plus a synchronized
            # pre-producer primary completion prevents a matching old cursor
            # frame from serving as this input's evidence.
            _point(guest, backend, 60, 70, deadline)
            before, frames = backend.color_frames(deadline)
            baseline = {name: (frame.device, frame.connector, frame.crtc, frame.submission)
                        for name, frame in frames.items()
                        if name == backend._color_source or parameters.mirror_profile or parameters.night_light}
            _point(guest, backend, 70, 70, deadline)
            try:
                observation, point = backend._await(deadline, "the independent SDR client/cursor pixel references",
                    lambda: backend.color_scanouts(parameters, deadline, baseline=baseline, pointer=(70, 70)))
            except Exception as error:
                error.add_note(getattr(backend, "_color_last_pixels", "no SDR pixel sample completed"))
                raise
            require_color_custody(before, observation)
            copied = int(copy_one_screen(guest))
            payload = wayland_clipboard_png(guest, copied)
            backend.color_capture(payload, observation, point, deadline)

    def color_vt(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            before, _frames = backend.color_frames(deadline)
            journal = journal_snapshot(guest)
            # Register the return before leaving VT9, including lost replies.
            resource = (id(guest), "display-color-vt")
            def return_vt():
                guest.ssh("sudo chvt 9")
            own_resource(resource, return_vt)
            guest.ssh(f"sudo chvt {HOST_DESKTOP_VT}")
            backend._await(deadline, "actual SDR VT departure and libseat pause", lambda:
                True if guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == f"tty{HOST_DESKTOP_VT}"
                and journal_events(new_journal_lines(journal, journal_snapshot(guest)), "session_paused") else None)
            return_vt()
            backend._await(deadline, "actual SDR VT resume and activation", lambda:
                True if guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty9"
                and journal_events(new_journal_lines(journal, journal_snapshot(guest)), "session_activated") else None)
            after, current = backend.color_frames(deadline)
            if before["session_id"] != after["session_id"]:
                raise StaleObservation("the SDR VT return replaced its broker")
            for output in before["outputs"]:
                restored = next(row for row in after["outputs"] if row["name"] == output["name"])
                if restored["rendering"]["incarnation"] == output["rendering"]["incarnation"]:
                    raise StaleObservation("the SDR VT return retained its pre-departure frame lifetime")
            if backend._store_document(deadline) != backend._color_expected_store:
                raise StaleObservation("the SDR VT return changed accepted preferences")
            release_resource(resource)
            print("display_sdr_vt_resumed " + json.dumps({name: frame.submission
                for name, frame in current.items()}, sort_keys=True), flush=True)

    return {
        DisplayConfigurationExperiment.OPEN_APPLY:
            DisplayConfigurationExperimentBinding(OpenApply, open_apply),
        DisplayConfigurationExperiment.CONFIRM:
            DisplayConfigurationExperimentBinding(ConfirmPending, confirm),
        DisplayConfigurationExperiment.PORTRAIT_TOUCH:
            DisplayConfigurationExperimentBinding(PortraitTouch, portrait_touch),
        DisplayConfigurationExperiment.SOURCE_CAPTURE:
            DisplayConfigurationExperimentBinding(SourceCapture, source_capture),
        DisplayConfigurationExperiment.MIRROR_INTERACTION:
            DisplayConfigurationExperimentBinding(MirrorInteraction, mirror_interaction),
        DisplayConfigurationExperiment.MODESET_ROLLBACK:
            DisplayConfigurationExperimentBinding(ModesetRollback, modeset_rollback),
        DisplayConfigurationExperiment.COLOR_APPLY:
            DisplayConfigurationExperimentBinding(ColorApply, color_apply),
        DisplayConfigurationExperiment.COLOR_FRAME:
            DisplayConfigurationExperimentBinding(ColorFrame, color_frame),
        DisplayConfigurationExperiment.COLOR_VT:
            DisplayConfigurationExperimentBinding(ColorVt, color_vt),
    }
