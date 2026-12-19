"""Physical keyboard/pointer steps under the experiment grant for UI lacking aimed identities (Take
Over panel by geometry, window picker by desktop coordinates, switcher by held Alt); the MCP wire
stays fixture control on the backend.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
import shlex

from .configuration import CODEX_CHAT_MODEL
from .causal_wait import await_condition
from .core import require
from .desktop_apps import recorded_x_device_scales
from .interactive import ensure_application_available, wait_control
from .journal import journal_snapshot, wait_for_journal
from .keyboard import press_key, type_text, walk_switcher_to
from .media import copy_one_screen
from .mutator_chat import chat_identity, start_chat_with_model
from .mutator_ui import open_the_mutator_window
from .clipboard_payload import wayland_clipboard_png
from .operation import operation_scope
from .pointer import (
    aim_pointer_at,
    click_left_after_guest_acknowledges,
    desktop_point,
    guest_pointer_space,
    place_pointer_with_relative_mouse,
    steer_pointer,
)
from .mutator_pointer import click_mutator_position
from .terminal import launch_seedterm_from_desktop_menu
from .visual import (
    color_bounds, cursor_tip, pixel_matches, pointing_hand_tip, ppm_color_count, ppm_image,
    settle_frame, wears_color,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MUTATOR_TAKEOVER_CENTER_FROM_RIGHT,
    MUTATOR_TAKEOVER_CENTER_FROM_RIGHT_BESIDE_STOP,
)
from .window_control_fixtures import (
    EXIT_CONSUMED_MARKER,
    EXIT_MARKER,
    EXIT_READY_MARKER,
    INPUT_CLIENT_LOG,
    INPUT_CLIENT_SCRIPT,
    CancelObservation,
    CopyOneScreen,
    GrantClient,
    LaunchMenuTerminal,
    OpenHostedChat,
    OpenTakeover,
    PanelControl,
    PickWindow,
    PrepareCalculator,
    PressKeys,
    RaiseWindow,
    RestoreMutator,
    StartInputClient,
    WindowControlExperiment,
    X11CursorScanout,
    X11PopupScanout,
    X11_DIR,
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def x11_cursor_surface_is_drawn(frame, landed, pixels_per_x):
    """Read the green bitmap's actual size/hotspot, with no shell cursor over it."""
    width, height, pixels = ppm_image(frame)
    near = (max(0, landed[0] - 40), max(0, landed[1] - 40),
            min(width, landed[0] + 40), min(height, landed[1] + 40))
    green = [(x, y) for y in range(near[1], near[3]) for x in range(near[0], near[2])
             if wears_color(pixels[(y * width + x) * 3:(y * width + x + 1) * 3], (0, 255, 0))]
    if not green:
        return False
    box = (min(x for x, _ in green), min(y for _, y in green),
           max(x for x, _ in green) + 1, max(y for _, y in green) + 1)
    left, top = landed[0] - 7 * pixels_per_x, landed[1] - 7 * pixels_per_x
    wanted = (left, top, left + 16 * pixels_per_x, top + 16 * pixels_per_x)
    return (all(abs(actual - expected) <= 2 for actual, expected in zip(box, wanted))
            and len(green) >= (16 * pixels_per_x - 2) ** 2
            and pixel_matches(frame, landed[0], landed[1], (0, 255, 0))
            and cursor_tip(frame, near) is None and pointing_hand_tip(frame, near) is None)


def bind_window_control_experiments(guest, backend):

    def project_name(session):
        return Path(session.project_root).name


    def pick_window_action(x, y, name, deadline):
        """QEMU drops unchanged absolute-tablet reports when polled independently, leaving the
        pointer at the last click; instead clamps the relative mouse to a corner, walks to the
        target, and corrects any shortfall from the drawn cursor frame.
        """
        outputs, bounds = guest_pointer_space(guest)
        left, top, width, height = outputs[0]["guest_rectangle"]
        _, _, grid_width, grid_height = outputs[0]["snapshot"]
        pixel = ((x - left) * grid_width // max(width, 1),
            (y - top) * grid_height // max(height, 1))
        place_pointer_with_relative_mouse(guest, desktop_point(outputs, 0, pixel), bounds)
        frame = guest.work / f"window-control-{name}-pointer.ppm"
        guest.hmp(f"screendump {frame}")
        area = (0, 0, grid_width - 1, grid_height - 1)
        found = cursor_tip(frame, area)
        if found is not None and max(abs(found[0] - pixel[0]), abs(found[1] - pixel[1])) > 3:
            steer_pointer(guest, f"window-control-{name}", area, pixel, tolerance=3,
                observed_position=found)
        click_left_after_guest_acknowledges(guest)

    def panel_control_action(action, slot, count, deadline):
        """Takeover-panel controls act on release rather than press (ignored presses when busy are
        handled by the product); clicks once at measured geometry and verifies the release lands on
        the control.
        """
        expected = f"Some(TakeoverControl({action}))"
        deadline.check("pressing the takeover control")
        geometry = backend.window("mutator", deadline=deadline)["geometry"]
        width, height = geometry["width"], geometry["height"]
        panel_width, panel_height = min(680, width - 32), min(370, height - 32)
        button_width = min(145, (panel_width - 48 - (count - 1) * 10) // count)
        x = (width - panel_width) // 2 + 24 + slot * (button_width + 10) + button_width // 2
        y = (height - panel_height) // 2 + panel_height - 41
        click_mutator_position(guest, (x, y), expected)
        releases = re.findall(
            r"mutator_pointer_release x=\S+ y=\S+ target=([^\n]+)", journal_snapshot(guest))
        require(releases and releases[-1] == expected,
            f"the {action} control's one press was released on {releases[-1] if releases else 'nothing'}",
            "keep the takeover panel where it stands between a press and its release",
            "journalctl -t seeddesk -o cat | grep mutator_pointer_release")

    def raise_window_action(window_id, deadline, *, attempts=12):
        if walk_switcher_to(
                guest,
                lambda: any(item["id"] == window_id and item["focused"]
                    for item in backend.observe(deadline=deadline)["windows"]),
                attempts=attempts):
            return
        raise AssertionError(f"the window switcher could not raise window {window_id}")

    def open_takeover_action(beside_stop, deadline):
        center = (MUTATOR_TAKEOVER_CENTER_FROM_RIGHT_BESIDE_STOP if beside_stop
                  else MUTATOR_TAKEOVER_CENTER_FROM_RIGHT)
        geometry = backend.window("mutator", deadline=deadline)["geometry"]
        click_mutator_position(guest, (geometry["width"] - center, 95), "Some(TakeOver)")


    def open_hosted_chat(parameters, *, deadline):
        """Opens Mutator, starts a Codex chat, and sends `WindowControlSession` (never-run-chat Take
        Over and preparing Enter are covered by Mutator's headless/hosted tests).
        """
        session = parameters.session
        project = session.project_root
        with operation_scope(deadline, guest=guest) as bound:
            journal, _, _ = open_the_mutator_window(guest)
            journal = start_chat_with_model(guest, journal, CODEX_CHAT_MODEL, 1, project_root=project)
            identity = chat_identity(journal, 1, project_name(session))
            # Reset this chat's private wire, then type the opening: the first Enter
            # prepares it and the empty second one sends it.
            backend.prepare_wire(project, identity)
            guest.ssh(f"rm -f {EXIT_MARKER} {EXIT_READY_MARKER} {EXIT_CONSUMED_MARKER}")
            type_text(guest, "WindowControlSession")
            press_key(guest, "ret")
            journal, prepared = wait_for_journal(guest, journal,
                lambda log: f"mutator_chat_prepared chat={identity} messages=1 " in log,
                min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            require(prepared, "the hosted chat did not prepare its opening",
                "keep opening preparation independent of host startup",
                "inspect the chat preparation records")
            press_key(guest, "ret")
            return journal


    def open_takeover(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            open_takeover_action(parameters.beside_stop, bound)

    def pick_window(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            pick_window_action(parameters.x, parameters.y, parameters.name, bound)

    def panel_control(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            panel_control_action(parameters.action, parameters.slot, parameters.count, bound)

    def press_keys(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            for key in parameters.keys:
                press_key(guest, key)

    def copy_one_screen_to_clipboard(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            size = int(copy_one_screen(guest))
            payload = wayland_clipboard_png(guest, size)
            if len(payload) != size:
                raise RuntimeError("the original seat selection did not contain the whole copied screen")
            return payload

    def x11_cursor_scanout(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            raise_window_action(parameters.window_id, bound)
            # The main window is a static blue surface; its visible pixels
            # identify the same physical display as the pointer placement.
            mapped = settle_frame(guest, "window-control-x11-cursor-window",
                lambda frame: ppm_color_count(frame, (32, 96, 208)) > 0,
                deadline_seconds=bound.remaining)
            window = color_bounds(mapped, (32, 96, 208))
            require(window is not None, "the X11 cursor probe never reached scanout",
                "render its raised blue window", f"open {mapped}")
            landed = ((window[0] + window[2]) // 2, (window[1] + window[3]) // 2)
            outputs, bounds = guest_pointer_space(guest)
            # A relative walk can be kernel-complete while scanout still shows
            # its penultimate packet. Name the final absolute target instead,
            # then independently observe the whole arrow there before switching.
            aim_pointer_at(guest, desktop_point(outputs, 0, landed), bounds)
            near = (landed[0] - 60, landed[1] - 60, landed[0] + 60, landed[1] + 60)

            def arrived(frame):
                tip = cursor_tip(frame, near)
                # Absolute axes name pixel centres; axis/grid quantization can
                # round to the neighbouring pixel, never an unfinished walk.
                return tip is not None and all(
                    abs(actual - wanted) <= 1 for actual, wanted in zip(tip, landed))

            before = settle_frame(guest, "window-control-x11-cursor-before",
                arrived, deadline_seconds=bound.remaining)
            tip = cursor_tip(before, near)
            require(tip is not None, "the physical pointer never entered the X11 probe",
                "deliver pointer motion before changing the cursor", f"open {before}")
            # Use the observed hotspot; the pixel proof does not judge an
            # emulator's rounding of the requested pointer coordinate.
            landed = tip
            scales = recorded_x_device_scales(journal_snapshot(guest))
            require(bool(scales), "the X11 launch published no device scale",
                "record the managed X server's scale", "journalctl -t seeddesk -o cat")
            _, _, logical_width, _ = outputs[0]["guest_rectangle"]
            _, _, physical_width, _ = outputs[0]["snapshot"]
            pixels_per_x = physical_width / logical_width / scales[-1]
            backend.poke(f"{X11_DIR}/surface-the-cursor", deadline=bound)
            backend.await_path(f"{X11_DIR}/cursor-surfaced", present=True, deadline=bound)
            after = settle_frame(guest, "window-control-x11-cursor-surface",
                lambda frame: x11_cursor_surface_is_drawn(frame, landed, pixels_per_x),
                deadline_seconds=bound.remaining)
            require(x11_cursor_surface_is_drawn(after, landed, pixels_per_x),
                "the unnamed X11 cursor has the wrong scanout size or hotspot, or a shell cursor remains",
                "draw the client cursor surface at its buffer scale and declared hotspot",
                f"open {before}; open {after}")
            raise_window_action(backend.window("mutator", deadline=bound)["id"], bound)

    def x11_popup_scanout(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            # A second switcher chord from a shared client would pause its
            # grant. This fixture's parent is the previous window, so allow
            # only one transition from Mutator and leave X focused afterward.
            mutator = backend.window("mutator", deadline=bound)["id"]
            focused = next((item["id"] for item in backend.observe(deadline=bound)["windows"]
                            if item["focused"]), None)
            require(focused in (mutator, parameters.window_id),
                "popup scanout would start a keyboard switch from another window",
                "observe Mutator or the already focused X11 parent before switching",
                "inspect the desktop window observation")
            raise_window_action(parameters.window_id, bound, attempts=1)
            drawn = settle_frame(guest, "window-control-x11-popup-on-screen",
                lambda frame: ppm_color_count(frame, (160, 64, 176)) >= 200,
                deadline_seconds=bound.remaining)
            require(ppm_color_count(drawn, (160, 64, 176)) >= 200,
                "the X11 popup has not presented the pixels the capture must exclude",
                "render the mapped purple popup before comparing isolated captures",
                f"open {drawn}")

    def raise_window(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            raise_window_action(parameters.window_id, bound)

    def restore_mutator(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            mutator = backend.window("mutator", deadline=bound)
            require(mutator["id"] == parameters.window_id,
                "the Mutator window changed before physical restoration",
                "restore the same canonical Mutator that owns the consent panel",
                "inspect the desktop window observation")
            # The live-window helper raises an exposed part with an inert
            # pointer probe, confirms focus and geometry, then clicks once.
            # A key on the focused shared X client would instead pause it.
            click_mutator_position(guest, (mutator["geometry"]["width"] // 2, 20),
                "None", position_tolerance=3)
            require(any(item["id"] == parameters.window_id and item["focused"]
                        for item in backend.observe(deadline=bound)["windows"]),
                "physical restoration did not focus the same Mutator window",
                "keep the consent panel on its original canonical window",
                "inspect the desktop window observation")

    def launch_menu_terminal(parameters, *, deadline):
        with operation_scope(deadline, guest=guest), backend.terminal_launch(deadline=deadline):
            launch_seedterm_from_desktop_menu(guest)

    def prepare_calculator(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            _, available = ensure_application_available(
                guest, "Calculator", "calculator",
                ready=lambda instance: bool(wait_control(
                    guest, instance.selector("button", "7 key"), enabled=True)))
            return available.window

    def grant_client(parameters, *, deadline):
        target_id = parameters.window_id
        with operation_scope(deadline, guest=guest) as bound:
            raise_window_action(target_id, bound)
            press_key(guest, "meta_l-left")
            outputs, _ = guest_pointer_space(guest)
            def snapped(window):
                output = outputs.get(window["output"])
                if output is None or not window["mapped"] or not window["shown"]:
                    return False
                left, _top, width, _height = output["guest_rectangle"]
                geometry = window["geometry"]
                return geometry["x"] == left and geometry["width"] <= (width + 1) // 2
            # Dispatch is not placement: a slow client can still cover the
            # Mutator until it commits the configure sent by the snap shortcut.
            await_condition(lambda: backend.placed(target_id, deadline=bound), snapped,
                boundary="the toolkit window finishing its left snap", seconds=bound.remaining)
            open_takeover_action(True, bound)
            geometry = backend.placed(target_id, deadline=bound)["geometry"]
            pick_window_action(geometry["x"] + 25, geometry["y"] + 70, f"pick-client-{target_id}", bound)
            panel_control_action("Allow", 1, 2, bound)
            status = backend.wait_status(
                lambda value: any(item["window"] == target_id and all(item["input"].values())
                    for item in value["windows"]),
                deadline=bound)
            info = next(item for item in status["windows"] if item["window"] == target_id)
            captured = backend.exchange({"operation": "snapshot", "window": info["window"]}, deadline=bound)
            require(captured["image_bytes"] > 0, "an ordinary application could not be captured",
                "capture its surface tree", "inspect capture evidence")
            return next(item for item in captured["structured"]["state"]["windows"]
                if item["window"] == target_id)

    def start_input_client(parameters, *, deadline):
        toolkit, backend_name, path, latency = (
            parameters.toolkit, parameters.backend, parameters.path, parameters.latency)
        # Clients run without a self-timeout (a browser `timeout` once expired before the first
        # keystroke arrived); `retire_dependents` cleanup terminates all started clients.
        with operation_scope(deadline, guest=guest) as bound:
            guest.ssh(f"rm -f {path}")

            def start(command):
                # Fixture setup writes an ordinary launcher; the terminal starts
                # it through physical keys, preserving the real environment.
                launcher = "#!/bin/sh\nexec " + command + f" > {INPUT_CLIENT_LOG} 2>&1\n"
                guest.ssh(f"printf %s {shlex.quote(launcher)} > /home/seedtest/wc-start "  # atomic-write: exempt run by a line typed only after this ssh returned
                    "&& chmod 700 /home/seedtest/wc-start")
                type_text(guest, "/home/seedtest/wc-start &")
                press_key(guest, "ret")

            url = None
            if toolkit == "browser":
                start(f"python3 {INPUT_CLIENT_SCRIPT} browser {path}")
                port = backend.await_client(path, lambda value: "port" in value,
                    "offline browser server did not start", deadline=bound)["port"]
                url = f"http://127.0.0.1:{port}/"
                command = ("/opt/seeddesk/browser/chrome-linux64/chrome "
                    f"--ozone-platform={backend_name} --user-data-dir=/tmp/window-chrome-{backend_name} "
                    "--no-first-run --no-default-browser-check --disable-background-networking "
                    "--disable-component-update --disable-sync --disable-gpu " + url)
            else:
                command = (f"env GDK_BACKEND=wayland QT_QPA_PLATFORM=wayland "
                    f"python3 {INPUT_CLIENT_SCRIPT} {toolkit} {path}")
            start(command)
            return url

    def cancel_observation(parameters, *, deadline):
        info = parameters.info
        with operation_scope(deadline, guest=guest) as bound:
            return backend.cancel_observation(info, lambda: press_key(guest, "shift"), deadline=bound)

    return {
        WindowControlExperiment.X11_CURSOR_SCANOUT: ExperimentBinding(X11CursorScanout, x11_cursor_scanout),
        WindowControlExperiment.X11_POPUP_SCANOUT: ExperimentBinding(X11PopupScanout, x11_popup_scanout),
        WindowControlExperiment.OPEN_HOSTED_CHAT: ExperimentBinding(OpenHostedChat, open_hosted_chat),
        WindowControlExperiment.OPEN_TAKEOVER: ExperimentBinding(OpenTakeover, open_takeover),
        WindowControlExperiment.PICK_WINDOW: ExperimentBinding(PickWindow, pick_window),
        WindowControlExperiment.PANEL_CONTROL: ExperimentBinding(PanelControl, panel_control),
        WindowControlExperiment.PRESS_KEYS: ExperimentBinding(PressKeys, press_keys),
        WindowControlExperiment.COPY_ONE_SCREEN: ExperimentBinding(CopyOneScreen, copy_one_screen_to_clipboard),
        WindowControlExperiment.RAISE_WINDOW: ExperimentBinding(RaiseWindow, raise_window),
        WindowControlExperiment.RESTORE_MUTATOR: ExperimentBinding(RestoreMutator, restore_mutator),
        WindowControlExperiment.LAUNCH_MENU_TERMINAL: ExperimentBinding(LaunchMenuTerminal, launch_menu_terminal),
        WindowControlExperiment.PREPARE_CALCULATOR: ExperimentBinding(PrepareCalculator, prepare_calculator),
        WindowControlExperiment.GRANT_CLIENT: ExperimentBinding(GrantClient, grant_client),
        WindowControlExperiment.START_INPUT_CLIENT: ExperimentBinding(StartInputClient, start_input_client),
        WindowControlExperiment.CANCEL_OBSERVATION: ExperimentBinding(CancelObservation, cancel_observation),
    }
