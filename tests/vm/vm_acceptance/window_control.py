"""
VM window-control phases over `ScenarioContext` (`window_control_fixture_backend` +
`window_control_experiments`); state-machine and Mutator Take Over policy are tested in
`compositor::headless::window_control` and `frontend::tests::hosted` (see
`docs/agents/reference/TESTING.md`).
`takeover-latency` asserts functional outcomes only and marks timings `inconclusive` unless
`SEEDDESK_MEASURE_PERFORMANCE=1` (`make measure-vm-performance`).
"""
from __future__ import annotations

from .operation_executor import ScenarioContext
from .window_control_fixtures import (
    EXIT_CONSUMED_MARKER,
    EXIT_MARKER,
    EXIT_READY_MARKER,
    RESULT_MARKER,
    X11_DIR,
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
)

E = WindowControlExperiment
SEEDTERM = "seedterm"


def window_control_phase(context: ScenarioContext) -> None:
    session = _open_hosted_chat(context, latency=False)
    _core_window_control(context)
    _finish(context)


def window_control_toolkits_phase(context: ScenarioContext) -> None:
    session = _open_hosted_chat(context, latency=False)
    _input_clients(context, session, latency=False)
    _finish(context)


def window_control_cancellation_phase(context: ScenarioContext) -> None:
    # Ordinary installed MCP/toolkit/capture evidence keeps its production
    # bundle. Only this imposed cancellation schedule selects the existing
    # fault build and its explicitly armed baseline hold.
    _open_hosted_chat(context, latency=False, fault=True)
    _cancellation_clients(context)
    _finish(context)


def takeover_latency_phase(context: ScenarioContext) -> None:
    session = _open_hosted_chat(context, latency=True)
    _input_clients(context, session, latency=True)
    _finish(context)


def _open_hosted_chat(context: ScenarioContext, *, latency: bool, fault: bool = False):
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    session = fx.prepare(latency=latency, fault=fault, deadline=d(90))
    ex.run(E.OPEN_HOSTED_CHAT, OpenHostedChat(session), deadline=d(180))
    fx.await_ready(deadline=d(45))
    return session


def _finish(context: ScenarioContext) -> None:
    context.fixtures.finish_wire(expect_stopped=True, deadline=context.deadline(45))


def _cancellation_clients(context: ScenarioContext) -> None:
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    fx.deploy_input_client(deadline=d(30))
    # Wayland only: Chrome SIGSEGVs in font matching at startup on X11 in this setup (declared gap
    # unfixable in SeedDesk; `window-control-toolkits` still tests the browser on X11).
    for backend in ("wayland",):
        path = f"/home/seedtest/window-input-checkpoint-{backend}.json"
        ex.run(E.LAUNCH_MENU_TERMINAL, LaunchMenuTerminal(), deadline=d(60))
        before = tuple(item["id"] for item in fx.observe(deadline=d(30))["windows"])
        url = ex.run(E.START_INPUT_CLIENT,
            StartInputClient("browser", backend, path, False), deadline=d(120))
        fx.await_client(path, lambda value: value.get("ready"),
            "the cancellation browser did not initialize", deadline=d(60))
        target = fx.await_new_mapped(before, deadline=d(30))
        info = ex.run(E.GRANT_CLIENT, GrantClient(target["id"]), deadline=d(90))
        fx.prepare_cancellation(info, path, url, deadline=d(120))
        ex.run(E.RAISE_WINDOW, RaiseWindow(target["id"]), deadline=d(45))
        cancelled = ex.run(E.CANCEL_OBSERVATION, CancelObservation(info), deadline=d(60))
        fx.browser_after_cancel(info, path, cancelled, deadline=d(60))
        fx.retain_client_logs("browser", backend, path, deadline=d(30))
        fx.stop_input_client("browser", backend, path, deadline=d(30))


def _core_window_control(context: ScenarioContext) -> None:
    fx, ex, d = context.fixtures, context.experiments, context.deadline

    # The person fills their own clipboard with the desktop's own copy; nothing
    # of theirs stands on the desktop, so the windows this case picks between
    # are only its own.
    human_bytes = ex.run(E.COPY_ONE_SCREEN, CopyOneScreen(), deadline=d(30))
    displays_before = set(fx.xwayland_displays(deadline=d(30)))
    ex.run(E.LAUNCH_MENU_TERMINAL, LaunchMenuTerminal(), deadline=d(60))
    agent_displays = set(fx.xwayland_displays(deadline=d(30))) - displays_before
    assert len(agent_displays) == 1, "the controlled terminal did not get one private X server"
    agent_display = next(iter(agent_displays))
    ex.run(E.PRESS_KEYS, PressKeys(("meta_l-left",)), deadline=d(30))
    terminal = fx.window(SEEDTERM, deadline=d(30))

    # The provider remains active, so Stop occupies the outer header slot.
    ex.run(E.OPEN_TAKEOVER, OpenTakeover(beside_stop=True), deadline=d(45))
    # Opening the picker raised Mutator, so read where the terminal stands now.
    target = fx.placed(terminal["id"], deadline=d(30))["geometry"]
    ex.run(E.PICK_WINDOW, PickWindow(target["x"] + 25, target["y"] + 70, "pick"), deadline=d(45))
    fx.wait_status(lambda state: state.get("phase") == "confirmation", deadline=d(30))
    ex.run(E.PANEL_CONTROL, PanelControl("Allow", 1, 2), deadline=d(45))
    active = fx.wait_status(lambda state: bool(state.get("windows"))
                            and state["windows"][0]["input_ready"], deadline=d(30))
    windows = active["windows"]
    remote_geometry = next(item["geometry"] for item in windows if item["window"] == terminal["id"])
    captured = fx.exchange({"operation": "snapshot", "window": terminal["id"]}, deadline=d(60))
    assert captured["image_bytes"] > 0, "window capture returned no image"

    # A minimized window keeps drawing for the agent: what it types there
    # changes what a capture of it shows.
    target = fx.placed(terminal["id"], deadline=d(30))["geometry"]
    ex.run(E.PICK_WINDOW, PickWindow(target["x"] + target["width"] - 85, target["y"] + 14, "minimize"),
           deadline=d(45))
    fx.wait_status(lambda state: any(item["window"] == terminal["id"] and item["hidden"]
                            for item in state["windows"]), deadline=d(30))
    typed = fx.exchange({"operation": "type_text", "window": terminal["id"], "geometry": remote_geometry,
                         "text": "printf takeover-ok > /home/seedtest/.window-control-result\n"}, deadline=d(60))  # atomic-write: exempt only its existence is awaited (await_path RESULT_MARKER)
    assert typed["structured"]["outcome"] == "ok", "the hidden terminal did not execute scoped input"
    fx.await_path(RESULT_MARKER, present=True, deadline=d(30))
    hidden_capture = fx.exchange({"operation": "snapshot", "window": terminal["id"]}, deadline=d(60))
    assert hidden_capture["image_bytes"] > 0 and hidden_capture["image_digest"] != captured["image_digest"], \
        "the hidden window stopped rendering"

    remote_geometry = _x11_family(context, terminal, remote_geometry, agent_display, human_bytes)
    _revocation_and_clipboard(context, terminal, remote_geometry, human_bytes)


def _x11_family(context: ScenarioContext, terminal, remote_geometry, agent_display, human_bytes):
    """Broker-side X11 grant, dialog, and popup rules run headless in `window_control.rs`; this
    tests VM-only behavior: scoped paste, portal file chooser attribution, unnamed cursor scanout,
    and popup capture pixels.
    """
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    # Provider status hides the person's pending choice. Establish that there
    # is no earlier question, then identify this probe by its sole new window.
    fx.wait_status(lambda status: status["phase"] == "active", deadline=d(30))
    before_x = tuple(item["id"] for item in fx.observe(deadline=d(30))["windows"])
    launched_x = fx.exchange({"operation": "type_text", "window": terminal["id"], "geometry": remote_geometry,
        "text": f"/opt/seeddesk/seeddesk-wayland-probe --window-family-x11 --state-directory {X11_DIR} &\n"},
        deadline=d(60))
    assert launched_x["structured"]["outcome"] == "ok", "the X11 family fixture did not map"
    fx.await_path(f"{X11_DIR}/main-ready", present=True, deadline=d(30))
    x_window = fx.await_new_mapped(before_x, deadline=d(30))["id"]
    fx.wait_status(lambda status: status["phase"] == "confirmation", deadline=d(30))
    # A granted client's independent pointer excludes physical pointer focus.
    # Observe its physical cursor while this X client still awaits consent.
    ex.run(E.X11_CURSOR_SCANOUT, X11CursorScanout(x_window), deadline=d(60))
    fx.wait_status(lambda status: status["phase"] == "confirmation", deadline=d(30))
    assert tuple(item["id"] for item in fx.new_windows_since(before_x, deadline=d(30))) == (x_window,), \
        "the sole X11 consent candidate changed during cursor scanout"
    ex.run(E.PANEL_CONTROL, PanelControl("Allow", 1, 2), deadline=d(45))
    x_family = fx.wait_status(lambda status: len(status["windows"]) == 2
                              and all(item["input_ready"] for item in status["windows"]), deadline=d(30))
    granted_x = [item for item in x_family["windows"] if item["window"] == x_window]
    assert len(granted_x) == 1, "Allow did not grant the X11 window whose cursor was observed"
    x_main = granted_x[0]
    remote_geometry = next(item["geometry"] for item in x_family["windows"] if item["window"] == terminal["id"])
    fx.x11_private_paste(terminal["id"], remote_geometry, agent_display, deadline=d(60))

    ex.run(E.RAISE_WINDOW, RaiseWindow(x_main["window"]), deadline=d(45))
    x_rectangle = fx.placed(x_main["window"], deadline=d(30))["geometry"]
    ex.run(E.PICK_WINDOW, PickWindow(x_rectangle["x"] + x_rectangle["width"] - 85,
           x_rectangle["y"] + 14, "x11-minimize"), deadline=d(45))
    x_family = fx.wait_status(lambda status: any(item["window"] == x_main["window"] and item["hidden"]
                              for item in status["windows"]), deadline=d(30))
    remote_geometry = next(item["geometry"] for item in x_family["windows"] if item["window"] == terminal["id"])
    before_family = tuple(item["window"] for item in x_family["windows"])
    fx.file_chooser_flow(terminal["id"], remote_geometry, before_family, deadline=d(90))

    _x11_popup(context, x_main["window"])

    fx.poke(f"{X11_DIR}/stop", deadline=d(30))
    remaining = fx.wait_status(lambda status: len(status["windows"]) == 1, deadline=d(30))
    return remaining["windows"][0]["geometry"]


def _x11_popup(context: ScenarioContext, window_id: int) -> None:
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    # Metadata cannot prove which surfaces the renderer copied. The probe
    # presents the popup before exclusion is checked; one physical Allow changes the
    # same parent's image from excluding it to carrying its purple pixels.
    before_popup = fx.popup_capture(window_id, present=False, deadline=d(60))
    fx.poke(f"{X11_DIR}/show-popup", deadline=d(30))
    fx.await_path(f"{X11_DIR}/popup-painted", present=True, deadline=d(30))
    pending = fx.wait_status(lambda status: status["phase"] == "confirmation", deadline=d(30))
    ex.run(E.X11_POPUP_SCANOUT, X11PopupScanout(window_id), deadline=d(60))
    after_scanout = fx.wait_status(lambda status: status["phase"] == "confirmation", deadline=d(30))
    assert (after_scanout["session"], after_scanout["epoch"]) == (pending["session"], pending["epoch"]) and any(
        item["window"] == window_id and item["input_ready"] for item in after_scanout["windows"]), \
        "popup scanout changed the live X11 grant before exclusion could be captured"
    ungranted_popup = fx.popup_capture(window_id, present=False, deadline=d(60))
    assert before_popup["image_digest"] == ungranted_popup["image_digest"], \
        "an unconfirmed X11 popup changed the parent's captured pixels"
    # A key on X would pause its grant and change the consent identity.
    # Restore Mutator through its inert header, preserving the live grant.
    ex.run(E.RESTORE_MUTATOR, RestoreMutator(fx.window("mutator", deadline=d(30))["id"]), deadline=d(45))
    restored = fx.wait_status(lambda status: status["phase"] == "confirmation", deadline=d(30))
    assert (restored["session"], restored["epoch"]) == (pending["session"], pending["epoch"]) and any(
        item["window"] == window_id and item["input_ready"] for item in restored["windows"]), \
        "restoring Mutator changed the live X11 grant before Allow"
    ex.run(E.PANEL_CONTROL, PanelControl("Allow", 1, 2), deadline=d(45))
    fx.wait_status(lambda status: status["phase"] == "active", deadline=d(30))
    granted_popup = fx.popup_capture(window_id, present=True, deadline=d(60))
    assert granted_popup["image_digest"] != before_popup["image_digest"], \
        "the confirmed X11 popup did not join its parent's captured pixels"


def _revocation_and_clipboard(context: ScenarioContext, terminal, remote_geometry, human_bytes):
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    fx.kill_agent_xclip(deadline=d(30))
    # Startup clears all three markers. Require that clean boundary before
    # dispatch, so a receipt from an earlier shell cannot qualify this one.
    for marker in (EXIT_MARKER, EXIT_READY_MARKER, EXIT_CONSUMED_MARKER):
        fx.await_path(marker, present=False, deadline=d(30))
    # Wait ends on `EXIT_MARKER` alone with no shell `timeout` (a `timeout 90` once expired during a
    # 129 s harness run, losing the receipt); `retire_dependents` cleanup pokes `EXIT_MARKER` so
    # abandoned waits still exit.
    closing = fx.exchange({"operation": "type_text", "window": terminal["id"], "geometry": remote_geometry,
        "text": (f"touch {EXIT_READY_MARKER} && while test ! -e {EXIT_MARKER}; do sleep .1; done "
                 f"&& touch {EXIT_CONSUMED_MARKER} && exit\n")},
        deadline=d(60))
    assert closing["structured"]["outcome"] == "ok", "the fixture terminal could not arrange a normal exit"
    # A delivery reply proves dispatch only. The shell must enter its wait
    # before release.
    fx.await_path(EXIT_READY_MARKER, present=True, deadline=d(30))
    fx.exchange({"operation": "release"}, deadline=d(60))
    # An application started after a copy can still paste it, so an ordinary
    # launch of the person's own terminal is where their clipboard is read back.
    person_before = set(fx.xwayland_displays(deadline=d(30)))
    ex.run(E.LAUNCH_MENU_TERMINAL, LaunchMenuTerminal(), deadline=d(60))
    person_displays = set(fx.xwayland_displays(deadline=d(30))) - person_before
    assert len(person_displays) == 1, "the person's own terminal did not get one private X server"
    person_display = next(iter(person_displays))
    unchanged = fx.clipboard_bytes(person_display, deadline=d(30))
    assert unchanged == human_bytes, "agent copy and paste replaced the person's clipboard"
    fx.poke(EXIT_MARKER, deadline=d(30))
    fx.await_path(EXIT_CONSUMED_MARKER, present=True, deadline=d(30))
    fx.mapped_gone(terminal["id"], deadline=d(30))


def _input_clients(context: ScenarioContext, session, latency: bool):
    fx, ex, d = context.fixtures, context.experiments, context.deadline
    fx.deploy_input_client(deadline=d(30))
    if not latency:
        available_id = ex.run(E.PREPARE_CALCULATOR, PrepareCalculator(), deadline=d(120))
        calculator = fx.window("calculator", deadline=d(30))
        assert calculator["id"] == available_id, \
            "Calculator readiness belongs to another canonical window"
        info = ex.run(E.GRANT_CLIENT, GrantClient(calculator["id"]), deadline=d(90))
        # The desktop inventory omits occluded controls; raise the window first.
        ex.run(E.RAISE_WINDOW, RaiseWindow(calculator["id"]), deadline=d(45))
        fx.verify_calculator(info, deadline=d(120))

    clients = ((("browser", "wayland"), ("browser", "x11")) if latency
               else (("gtk", "wayland"), ("qt", "wayland"), ("browser", "wayland"), ("browser", "x11")))
    for toolkit, backend in clients:
        path = f"/home/seedtest/window-input-{toolkit}-{backend}.json"
        ex.run(E.LAUNCH_MENU_TERMINAL, LaunchMenuTerminal(), deadline=d(60))
        before = tuple(item["id"] for item in fx.observe(deadline=d(30))["windows"])
        # Every step below uses this client until it is stopped; the case's
        # cleanup ends whatever it started (retire_dependents).
        url = ex.run(E.START_INPUT_CLIENT,
                     StartInputClient(toolkit, backend, path, latency),
                     deadline=d(120))
        fx.await_client(path, lambda value: value.get("ready"),
                        f"{toolkit} {backend} did not map its widgets", deadline=d(60))
        target = fx.await_new_mapped(before, deadline=d(30))
        info = ex.run(E.GRANT_CLIENT, GrantClient(target["id"]), deadline=d(90))
        if latency:
            fx.measure_browser_latency(backend, info, path, url, deadline=d(1200))
        elif toolkit == "browser":
            fx.drive_toolkit_client(toolkit, backend, info, path, url, deadline=d(180))
            fx.drive_browser_head(info, path, backend, url, deadline=d(180))
            ex.run(E.RAISE_WINDOW, RaiseWindow(target["id"]), deadline=d(45))
            fx.browser_animated(info, path, url, deadline=d(120))
            fx.exchange({"operation": "release"}, deadline=d(60))
        else:
            fx.drive_toolkit_client(toolkit, backend, info, path, url, deadline=d(120))
            fx.exchange({"operation": "snapshot", "window": info["window"]}, deadline=d(60))
            fx.exchange({"operation": "release"}, deadline=d(60))
        fx.retain_client_logs(toolkit, backend, path, deadline=d(30))
        fx.stop_input_client(toolkit, backend, path, deadline=d(30))
