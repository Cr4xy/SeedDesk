"""Physical input steps complete on visible generation/broker results and use `scheduling.sleep_for`
for host dilation and seeded jitter. Note: `settle_frame`/`settle_frame_or_evidence` still use their
own undilated `ACTION_OUTCOME_TIMEOUT` caps rather than the operation deadline.
"""
from dataclasses import dataclass

from .core import require
from .full_shell_input_fixtures import (
    DisplaySessionStart, DragSelection, ParkPointer, SessionStart, ShellInputExperiment,
    SnippingCapture,
)
from .journal import await_screen_captures
from .keyboard import switch_display_vt
from .margins import MarginKind, bounded_wait
from .operation import event_seconds, operation_scope
from .pointer import (
    clamp_pointer_into_the_primary_corner,
    desktop_point, guest_pointer_space, move_mouse_relative, move_pointer_and_wait_for_frame,
    place_pointer_absolutely, send_pointer_motion, set_pointer_button,
)
from .scheduling import DelayLane, sleep_for
from .screenshots import open_snipping_tool, press_snipping_key, snip
from .visual import (
    bar_strip, changed_pixels_above_the_bar, frames_differ_beyond_the_caret_and_clock,
    ppm_color_count, ppm_image, ppm_summary, scanout_area_above_the_bar,
    complete_selection_outline_box, selection_outline_box, selection_outline_is_unbroken,
    selection_outline_size, settle_frame,
    settle_frame_or_evidence,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT, BROKER_CURSOR_COLOR, MENU_BAR_COLOR, MENU_BAR_HEIGHT,
    SECOND_DISPLAY_DEVICE,
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_shell_input_experiments(guest):
    def session_start(parameters, *, deadline):
        # The VT chord returns on key release before the desktop draws, so the first frame is
        # sampled to a deadline without moving the pointer.
        def session_start_drawn(frame):
            total, dark, foreground = ppm_summary(frame)
            # The broker can draw the background and cursor before the
            # generation's shell scene arrives. The baseline must include
            # the bar that this same session-start check requires below.
            return (dark / total > 0.98 and foreground > 0
                    and ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000)

        with operation_scope(deadline, guest=guest):
            switch_display_vt(guest, "ctrl-alt-f9")
            before = settle_frame_or_evidence(guest, "before", session_start_drawn, interval=0.25)
            total, dark, foreground = ppm_summary(before)
            require(dark / total > 0.98, "screenshot is not uniformly dark grey",
                    "inspect retained screenshot", f"open {before}")
            require(foreground > 0, "screenshot contains no visible cursor distinct from the background",
                    "inspect cursor rendering", f"open {before}")
            # Where a session's pointer begins is the headless session's
            # `a_session_begins_with_its_pointer_in_the_middle_of_its_primary_display`.
            after = move_pointer_and_wait_for_frame(guest, "after", before, 80, 50)
            require(frames_differ_beyond_the_caret_and_clock(before, after),
                    "cursor motion did not change scanout", "inspect input and page-flip logs",
                    "journalctl -t seeddesk")
            require(ppm_color_count(before, MENU_BAR_COLOR, tolerance=2) > 5000,
                    "the bottom menu bar is not visible on the scanned-out frame",
                    "inspect the generation scene declaration and broker scene rendering",
                    f"open {before}")
            # The arrow growing when shaken, and its own wake-ups carrying it
            # home, are the headless session's
            # `shaking_the_pointer_grows_the_arrow_and_its_own_wakes_carry_it_home`.
            outputs, pointer_bounds = guest_pointer_space(guest)
            return SessionStart(dark, before, outputs, pointer_bounds)

    def snipping_capture(parameters, *, deadline):
        outputs, pointer_bounds = parameters.outputs, parameters.pointer_bounds
        baseline = parameters.baseline
        with operation_scope(deadline, guest=guest):
            # The bare desktop of both outputs, as Print is about to hold it.
            # Print holds every display, so the second one's scene is the
            # reference its held picture is read against as well.
            desktop = guest.work / "snipping-desktop.ppm"
            desktop_second = guest.work / "snipping-desktop-second.ppm"
            guest.hmp(f"screendump {desktop}")
            guest.hmp(f"screendump {desktop_second} {SECOND_DISPLAY_DEVICE}")
            above_the_bar = scanout_area_above_the_bar(desktop)
            second_above_the_bar = scanout_area_above_the_bar(desktop_second)
            snipping_frame = open_snipping_tool(
                guest, baseline=desktop, name="snipping-tool",
                interval=0.2, deadline_seconds=ACTION_OUTCOME_TIMEOUT)
            snipping_second = settle_frame(
                guest, "snipping-tool-second",
                lambda frame: changed_pixels_above_the_bar(desktop_second, frame) > second_above_the_bar // 4,
                device=SECOND_DISPLAY_DEVICE, interval=0.2, deadline_seconds=ACTION_OUTCOME_TIMEOUT)
            veiled = changed_pixels_above_the_bar(desktop, snipping_frame)
            second_veiled = changed_pixels_above_the_bar(desktop_second, snipping_second)
            require(
                veiled > above_the_bar // 4 and second_veiled > second_above_the_bar // 4,
                f"the Print key changed {veiled} of {above_the_bar} first-display pixels and "
                f"{second_veiled} of {second_above_the_bar} second-display pixels, so it drew "
                "no snipping tool over one or both screens",
                "inspect the generation's Print shortcut and the veil its scene declares",
                f"open {desktop}, {snipping_frame}, {desktop_second}, and {snipping_second}")
            sleep_for(1.4, lane=DelayLane.OBSERVATION)
            still_frame = guest.work / "snipping-tool-still.ppm"
            still_second = guest.work / "snipping-tool-second-still.ppm"
            guest.hmp(f"screendump {still_frame}")
            guest.hmp(f"screendump {still_second} {SECOND_DISPLAY_DEVICE}")
            require(
                snipping_frame.read_bytes() == still_frame.read_bytes()
                and snipping_second.read_bytes() == still_second.read_bytes(),
                "the desktop changed under the picture snipping tool after Print held it",
                "inspect the broker-held all-output frame and the picture presentation plane",
                f"open {snipping_frame}, {still_frame}, {snipping_second}, and {still_second}")

            # Cursor damage must restore the already-blended held pixels and veil; tour three quiet
            # corners, bounding every scanout diff to cursor-sized damage, then return to the exact
            # start point.
            primary_width, primary_height, _ = ppm_image(snipping_frame)
            pointer_anchor = desktop_point(outputs, 0, (96, 96))
            pointer_tour = [
                desktop_point(outputs, 0, (primary_width - 96, 96)),
                desktop_point(outputs, 0, (primary_width - 96, primary_height - MENU_BAR_HEIGHT - 96)),
                desktop_point(outputs, 0, (96, primary_height - MENU_BAR_HEIGHT - 96)),
            ]
            place_pointer_absolutely(guest, pointer_anchor, pointer_bounds, settle=1.5)
            pointer_frame = guest.work / "snipping-tool-pointer-anchor.ppm"
            pointer_second = guest.work / "snipping-tool-pointer-anchor-second.ppm"
            guest.hmp(f"screendump {pointer_frame}")
            guest.hmp(f"screendump {pointer_second} {SECOND_DISPLAY_DEVICE}")
            cursor_damage_bound = max(50_000, above_the_bar // 32)
            previous_pointer_frame = pointer_frame
            for index, point in enumerate(pointer_tour):
                place_pointer_absolutely(guest, point, pointer_bounds, settle=0.0)
                moved_pointer_frame = settle_frame(
                    guest, f"snipping-tool-pointer-tour-{index}",
                    lambda frame, previous=previous_pointer_frame: frame.read_bytes() != previous.read_bytes(),
                    interval=0.1, deadline_seconds=ACTION_OUTCOME_TIMEOUT)
                changed = changed_pixels_above_the_bar(previous_pointer_frame, moved_pointer_frame)
                require(
                    changed <= cursor_damage_bound,
                    f"moving the snipping-tool pointer changed {changed} non-bar pixels, above "
                    f"the {cursor_damage_bound}-pixel cursor bound",
                    "compose the held desktop and translucent snipping overlay into one damage history",
                    f"open {previous_pointer_frame} and {moved_pointer_frame}")
                previous_pointer_frame = moved_pointer_frame
            place_pointer_absolutely(guest, pointer_anchor, pointer_bounds, settle=0.0)
            pointer_restored = settle_frame(
                guest, "snipping-tool-pointer-restored",
                lambda frame: frame.read_bytes() == pointer_frame.read_bytes(),
                interval=0.1, deadline_seconds=ACTION_OUTCOME_TIMEOUT)
            pointer_second_restored = settle_frame_or_evidence(
                guest, "snipping-tool-pointer-restored-second",
                lambda frame: frame.read_bytes() == pointer_second.read_bytes(),
                interval=0.1, device=SECOND_DISPLAY_DEVICE)
            require(
                pointer_restored.read_bytes() == pointer_frame.read_bytes()
                and pointer_second_restored.read_bytes() == pointer_second.read_bytes(),
                "pointer motion changed pixels that the picture snipping tool should still be holding",
                "restore cursor damage from the single retained held-frame and veil composition",
                f"open {pointer_frame}, {pointer_restored}, {pointer_second}, and {pointer_second_restored}")
            # The mode round trip below returns to the currently visible pointer
            # placement, so these are now its exact held-picture references.
            snipping_frame = pointer_frame
            snipping_second = pointer_second

            # Video returns the tool to live clients and shell art. The
            # per-second bar clock gives both outputs an autonomous change
            # requiring no input, so advancing here proves this is a live view.
            press_snipping_key(guest, "6")
            video_frame = settle_frame(
                guest, "snipping-tool-video",
                lambda frame: frame.read_bytes() != snipping_frame.read_bytes())
            video_second = settle_frame(
                guest, "snipping-tool-video-second",
                lambda frame: frame.read_bytes() != snipping_second.read_bytes(),
                device=SECOND_DISPLAY_DEVICE)
            video_index = 0
            video_later = video_second_later = None
            with bounded_wait(MarginKind.FRAME_UPDATE,
                              event_seconds(ACTION_OUTCOME_TIMEOUT, "both displays redrawing for Video")) as wait:
                while True:
                    video_later = guest.work / f"snipping-tool-video-later-{video_index}.ppm"
                    video_second_later = guest.work / f"snipping-tool-video-second-later-{video_index}.ppm"
                    guest.hmp(f"screendump {video_later}")
                    guest.hmp(f"screendump {video_second_later} {SECOND_DISPLAY_DEVICE}")
                    video_index += 1
                    if (bar_strip(video_frame) != bar_strip(video_later)
                            and bar_strip(video_second) != bar_strip(video_second_later)):
                        wait.matched = True
                        break
                    if wait.expired:
                        break
                    sleep_for(0.4, lane=DelayLane.OBSERVATION)
            require(
                bar_strip(video_frame) != bar_strip(video_later)
                and bar_strip(video_second) != bar_strip(video_second_later),
                "one or both displays stayed frozen after the snipping tool switched to Video",
                "inspect held-frame presentation changes and live shell damage on every output",
                f"open {video_frame}, {video_later}, {video_second}, and {video_second_later}")

            # Picture returns to the original Print-time pixels; it does not take
            # a newer still when the mode changes.
            press_snipping_key(guest, "5")
            picture_again = settle_frame(
                guest, "snipping-tool-picture-again",
                lambda frame: frame.read_bytes() == snipping_frame.read_bytes())
            picture_second_again = settle_frame(
                guest, "snipping-tool-picture-second-again",
                lambda frame: frame.read_bytes() == snipping_second.read_bytes(),
                device=SECOND_DISPLAY_DEVICE)
            require(
                snipping_frame.read_bytes() == picture_again.read_bytes()
                and snipping_second.read_bytes() == picture_second_again.read_bytes(),
                "returning from Video recaptured the desktop instead of restoring the Print-time frame",
                "inspect the retained frame identity across Picture and Video presentation",
                f"open {snipping_frame}, {picture_again}, {snipping_second}, and {picture_second_again}")
            press_snipping_key(guest, "3")
            press_snipping_key(guest, "ret")
            left_screen = await_screen_captures(guest, 1, since=baseline)[0]
            scanout_width, scanout_height, _ = ppm_image(desktop)
            require(
                int(left_screen["width"]) == scanout_width and int(left_screen["height"]) == scanout_height,
                f"the copied screen is {left_screen['width']}x{left_screen['height']}, "
                f"not the {scanout_width}x{scanout_height} the display scans out",
                "inspect the capture crop and this display's render scale",
                "journalctl -t seeddesk -o cat")
            require(int(left_screen["bytes"]) > 0, "copying the screen produced an empty image",
                    "inspect the broker's capture readback and its PNG encoder",
                    "journalctl -t seeddesk -o cat")
            # The Print-time frame identity and one-screen ownership are
            # asserted through the real broker by headless snipping tests.
            # Taking the snip releases the held frame and takes the tool away.
            tool_gone = settle_frame(
                guest, "snipping-tool-gone",
                lambda frame: changed_pixels_above_the_bar(desktop, frame) < above_the_bar // 64)
            remaining = changed_pixels_above_the_bar(desktop, tool_gone)
            require(
                remaining < above_the_bar // 64,
                f"{remaining} of {above_the_bar} pixels still differ from the undimmed desktop, so"
                " the snipping tool is still standing after its snip was taken",
                "inspect where the generation closes the tool against where it offers the capture",
                f"open {desktop} and {tool_gone}")
            snip(guest, "everything")
            desktop_wide = await_screen_captures(guest, 2, since=baseline)[1]
            # Exact source selection is headless. This remaining round trip
            # proves the real renderer can read back a spanning composition.
            require(
                int(desktop_wide["width"]) > scanout_width
                and int(desktop_wide["height"]) >= scanout_height
                and int(desktop_wide["bytes"]) > 0,
                f"the whole desktop came back as {desktop_wide['width']}x{desktop_wide['height']}, "
                f"which is no wider than the {scanout_width}x{scanout_height} of one display",
                "inspect the composition grid a capture across displays is rendered on",
                "journalctl -t seeddesk -o cat")
            # 40x70-unit packets cross onto the second output, verifying cursor erasure on the
            # departed output while its bar stays intact (broker damages only left/entered outputs).
            # Open-menu persistence across outputs is covered by headless session tests.
            for _ in range(40):
                send_pointer_motion(guest, 70, -70)
                sleep_for(0.03, lane=DelayLane.OBSERVATION)
            pointer_across_outputs = settle_frame_or_evidence(
                guest, "pointer-across-outputs",
                lambda frame: ppm_color_count(frame, BROKER_CURSOR_COLOR, tolerance=2) < 20
                and ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
                deadline_seconds=ACTION_OUTCOME_TIMEOUT)
            require(
                ppm_color_count(pointer_across_outputs, BROKER_CURSOR_COLOR, tolerance=2) < 20,
                "the fling never carried the pointer off the first output",
                "inspect pointer acceleration and the combined output layout width",
                f"open {pointer_across_outputs}")
            require(
                ppm_color_count(pointer_across_outputs, MENU_BAR_COLOR, tolerance=2) > 5000,
                "the first output lost its own bar when the pointer left it for another",
                "inspect the targeted output damage in Runtime::redraw_outputs",
                f"open {pointer_across_outputs}")
            # Selecting this second display is portable broker/generation
            # policy, covered by the headless snipping tests.

    def drag_select(parameters, *, deadline):
        baseline = parameters.baseline
        with operation_scope(deadline, guest=guest):
            # libinput determines the pixel distance per raw mouse packet, so drag distance is not
            # hardcoded; the test verifies the broker captures the exact selection rectangle the
            # tool drew.
            clamp_pointer_into_the_primary_corner(guest, None, settle=0.5)
            open_snipping_tool(guest)
            set_pointer_button(guest, 1, True)
            sleep_for(0.1, lane=DelayLane.OBSERVATION)
            selection_frames = []
            selection_boxes = []
            previous_box = None
            selection_frame = None
            for index in range(5):
                move_mouse_relative(guest, 60, 40)
                # The broker moves the green corner cursor before the generation redraws the
                # selection outline, creating a transient frame where the dot sits outside the old
                # outline. Wait for `complete_selection_outline_box` to reach the new corner rather
                # than judging transient bounds.
                selection_frame = settle_frame_or_evidence(
                    guest, f"snip-selection-{index}",
                    lambda frame, before=previous_box: (
                        complete_selection_outline_box(frame) not in (None, before)))
                selection_frames.append(selection_frame)
                previous_box = selection_outline_box(selection_frame)
                selection_boxes.append(previous_box)
            selection = selection_outline_size(selection_frame)
            set_pointer_button(guest, 1, False)
            sleep_for(0.5, lane=DelayLane.OBSERVATION)
            require(
                selection is not None,
                "the snipping tool drew no selection outline while a rectangle was being dragged",
                "inspect the generation's dragged selection and the outline its scene declares",
                f"open {selection_frame}")
            require(
                None not in selection_boxes and len(set(selection_boxes)) == len(selection_boxes),
                "the snipping tool did not expose five successive dragged rectangles to inspection",
                "inspect relative pointer delivery and the generation's region-drag updates",
                "; ".join(f"open {frame}" for frame in selection_frames))
            broken_outline = next(
                (frame for frame in selection_frames if not selection_outline_is_unbroken(frame)), None)
            require(
                broken_outline is None,
                "the snipping tool's green selection outline lost pixels while its rectangle moved",
                "rebuild the single retained held-desktop and live-overlay composition "
                "without partial texture seams",
                f"open {broken_outline or selection_frame}")
            dragged = await_screen_captures(guest, 3, since=baseline)[2]
            require(
                (int(dragged["width"]), int(dragged["height"])) == selection,
                f"dragging out a {selection[0]}x{selection[1]} selection copied "
                f"{dragged['width']}x{dragged['height']}",
                "inspect the region the generation asked for against the one it drew",
                f"open {selection_frame}; journalctl -t seeddesk -o cat")

    def park_pointer(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            # Park the pointer near the top-left origin again so the following
            # launches place their windows deterministically.
            clamp_pointer_into_the_primary_corner(guest)

    return {
        ShellInputExperiment.SESSION_START: ExperimentBinding(DisplaySessionStart, session_start),
        ShellInputExperiment.SNIP_CAPTURE: ExperimentBinding(SnippingCapture, snipping_capture),
        ShellInputExperiment.DRAG_SELECT: ExperimentBinding(DragSelection, drag_select),
        ShellInputExperiment.PARK_POINTER: ExperimentBinding(ParkPointer, park_pointer),
    }
