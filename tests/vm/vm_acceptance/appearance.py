"""VM acceptance for Appearance: headless tests cover portable preferences, native layout, and
restart, while this case keeps GTK readers, header bars, and background scanout including across a
generation reload.
"""
from __future__ import annotations

from dataclasses import replace

from .appearance_fixtures import (
    AppearanceApp, AppearanceExperiment, AppearanceFrame, AppearancePhase,
    LockAppearance, ReloadAppearance, Toolkit,
)
from .operation_executor import KeyChord, Press
from .ui_outcomes import (
    AllOf, ControlFlags, ControlIntent, ControlLabel, ControlPresent, ExclusiveSelection,
    FieldValue, NewWorkCompleted, ReceiverState, WindowGone, WindowState,
)


def _appearance_require(condition, missing, repair, verify):
    if not condition:
        raise RuntimeError(f"{missing}. Repair: {repair}. Verify: {verify}")


def _appearance_control(context, window, role, label, *, identity=None, deadline):
    selector = window.instance.selector(role, label)
    if identity is not None:
        selector = replace(selector, control_id=identity)
    return context.observations.resolve_control(selector, deadline=deadline)


def _choose(context, window, label, identity, *, requires=None):
    deadline = context.deadline(30)
    target = _appearance_control(context, window, "radio_button", label, identity=identity,
                                 deadline=deadline)
    context.ui.ensure(Press(target), ControlFlags(target, checked=True),
                      requires=requires, deadline=deadline)
    return target


def _present(window, role, label, *, present=True):
    return ControlPresent(ControlIntent(window, role, label), present=present)


def _transition(context, window, label, outcome, *, requires=None):
    deadline = context.deadline(30)
    target = _appearance_control(context, window, "button", label, deadline=deadline)
    context.ui.perform(Press(target), outcome, requires=requires, deadline=deadline)


def _cycle(context, window, old, new):
    deadline = context.deadline(30)
    target = _appearance_control(context, window, "button", old, deadline=deadline)
    context.ui.perform(Press(target), ControlLabel(target, new),
                       requires=ControlLabel(target, old), deadline=deadline)


def _tick(context, window, label, identity, checked):
    deadline = context.deadline(30)
    target = _appearance_control(context, window, "checkbox", label, identity=identity,
                                 deadline=deadline)
    context.ui.perform(Press(target), ControlFlags(target, checked=checked),
                       requires=ControlFlags(target, checked=not checked), deadline=deadline)


def _page(context, window, wanted, members=("Themes", "Background", "Colors & text")):
    deadline = context.deadline(30)
    controls = tuple(_appearance_control(context, window, "tab", name, deadline=deadline) for name in members)
    target = controls[members.index(wanted)]
    context.ui.ensure(Press(target), ExclusiveSelection(target, controls), deadline=deadline)


def _field(context, window, identity, value):
    deadline = context.deadline(30)
    target = _appearance_control(context, window, "text-field", "Editor", identity=identity, deadline=deadline)
    context.ui.replace_text(target, value, deadline=deadline)
    return target


def _apply(context, window, previous, *, requires=None):
    deadline = context.deadline(30)
    receiver = context.fixtures.apply_outcome(window, previous, deadline=deadline)
    # Settings states the window state of the page it shows on its own root.
    scope = _appearance_control(context, window, "window", "Settings window",
                                identity="settings-window", deadline=deadline)
    target = _appearance_control(context, window, "button", "Apply", deadline=deadline)
    context.ui.perform(Press(target), AllOf((NewWorkCompleted(scope),
        ReceiverState(receiver, (("saved", True),), fresh=False))), requires=requires, deadline=deadline)
    return context.fixtures.snapshot(deadline=context.deadline(30))


def _close(context, window):
    deadline = context.deadline(30)
    context.observations.wait(WindowState(window, mapped=True, focused=True), deadline=deadline)
    context.ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window), deadline=deadline)
    context.fixtures.closed_window(window, deadline=deadline)


def _headers(context, readers, phase):
    # Preserve each original show/hide observation's own 30-second budget.
    for reader in readers:
        context.fixtures.show_controls(reader, phase, deadline=context.deadline(30))
        context.fixtures.hide_controls(reader, deadline=context.deadline(30))


def _close_clients(context):
    while context.fixtures.close_focused_client(deadline=context.deadline(30)):
        pass
    context.fixtures.await_clients_gone(deadline=context.deadline(30))


def appearance_phase(context):
    fixtures = context.fixtures
    files = fixtures.prepare(deadline=context.deadline(30))
    terminal = fixtures.launch(AppearanceApp.TERMINAL, deadline=context.deadline(30))
    readers = fixtures.start_readers(terminal, (
        Toolkit.GTK3_WAYLAND, Toolkit.GTK4_WAYLAND, Toolkit.GTK3_X11,
    ), deadline=context.deadline(30))
    baseline = tuple(fixtures.reader_snapshot(reader, deadline=context.deadline(30)) for reader in readers)
    _appearance_require(all(value.data["dpi"] > 0 and value.data["dark"] == 1 for value in baseline),
        "a toolkit started without SeedDesk's dark typography settings",
        "publish positive typography DPI and fixed prefer-dark before launch", "inspect owned GTK records")
    _headers(context, readers, AppearancePhase.BEFORE_APPLY)
    control = fixtures.launch(AppearanceApp.CONTROL, deadline=context.deadline(30))
    _page(context, control, "Background")

    _tick(context, control, "Use one background on every screen", "appearance-all-screens",
          checked=True)
    _choose(context, control, "Picture", "appearance-background-picture")
    path = _field(context, control, "appearance-image-path", files.background)
    # How a picture sits on a screen is only asked once there is one, so the
    # placement choices arriving is what says the import went through.
    _transition(context, control, "Use this file",
                _present(control, "radio_button", "Fill"),
                requires=FieldValue(path, files.background))
    background = _apply(context, control, fixtures.snapshot(deadline=context.deadline(30)),
        requires=_present(control, "radio_button", "Fill"))
    fixtures.remove_original(files, deadline=context.deadline(30))
    _close(context, control)
    fixtures.frame(AppearanceFrame.OWNED_BACKGROUND, deadline=context.deadline(30))
    fixtures.frame(AppearanceFrame.APPLY_ALL_SECOND, deadline=context.deadline(30))

    control = fixtures.launch(AppearanceApp.CONTROL, deadline=context.deadline(30))
    _page(context, control, "Background")
    deadline = context.deadline(30)
    screens = fixtures.screen_choice(control, deadline=deadline)
    context.ui.ensure(Press(screens.controls[1]),
                      ExclusiveSelection(screens.controls[1], screens.controls), deadline=deadline)
    _choose(context, control, "Solid color", "appearance-background-solid")
    _field(context, control, "appearance-solid-hex", "#123c48")
    background = _apply(context, control, background)
    # Settings opens as large as this case's screens, so a screen's background
    # is read with it closed, and it is opened again afterwards.
    _close(context, control)
    fixtures.frame(AppearanceFrame.INDEPENDENT_FIRST, deadline=context.deadline(30))
    fixtures.frame(AppearanceFrame.INDEPENDENT_SECOND, deadline=context.deadline(30))

    control = fixtures.launch(AppearanceApp.CONTROL, deadline=context.deadline(30))
    _page(context, control, "Background")
    _choose(context, control, "Lock screen", "appearance-scope-lock")
    deadline = context.deadline(30)
    builtin = _appearance_control(context, control, "radio_button", "Reset to default",
                                  identity="appearance-background-original", deadline=deadline)
    follow = _appearance_control(context, control, "checkbox", "Show the desktop background here too",
                                 identity="appearance-lock-follow", deadline=deadline)
    context.ui.ensure(Press(builtin), AllOf((ControlFlags(builtin, checked=True),
        ControlFlags(follow, checked=False))), deadline=deadline)
    locked_choice = _apply(context, control, background)
    context.experiments.run(AppearanceExperiment.PRIVACY_LOCK, LockAppearance(locked_choice),
                            deadline=context.deadline(30))
    # The PAM schedule retains its 45-second prompt and 30-second scanout waits.
    context.experiments.run(AppearanceExperiment.PAM_UNLOCK, LockAppearance(locked_choice),
                            deadline=context.deadline(75))

    _page(context, control, "Colors & text")
    primary = _field(context, control, "appearance-primary-hex", "#b89df6")
    size = _field(context, control, "appearance-text-size", "130")
    for old, new in (
        ("Interface font: Original SeedDesk fonts", "Interface font: DejaVu Sans"),
        ("Interface font: DejaVu Sans", "Interface font: DejaVu Serif"),
        ("Monospace font: DejaVu Sans Mono", "Monospace font: DejaVu Sans Mono Bold"),
    ):
        _cycle(context, control, old, new)
    signals_before = tuple(fixtures.reader_snapshot(reader, deadline=context.deadline(30))
                           for reader in readers)
    _apply(context, control, fixtures.snapshot(deadline=context.deadline(30)),
        requires=AllOf((FieldValue(primary, "#b89df6"), FieldValue(size, "130")) + tuple(
            _present(control, "button", label) for label in (
                "Interface font: DejaVu Serif", "Monospace font: DejaVu Sans Mono Bold"))))
    for reader, initial in zip(readers, signals_before):
        context.observations.wait(ReceiverState(fixtures.reader_update(reader, initial),
            (("updated", True),), fresh=False), deadline=context.deadline(30))
    _headers(context, readers, AppearancePhase.AFTER_APPLY)
    deadline = context.deadline(30)
    apply = _appearance_control(context, control, "button", "Apply", deadline=deadline)
    context.observations.wait(ControlFlags(apply, enabled=True), deadline=deadline)
    fixtures.frame(AppearanceFrame.CONTROL_LARGER_SERIF, deadline=context.deadline(30))
    # Closed while it still has the keyboard, so the background stays in view.
    _close(context, control)

    second_terminal = fixtures.launch(AppearanceApp.TERMINAL, deadline=context.deadline(30))
    later_reader = fixtures.start_readers(second_terminal, (Toolkit.GTK4_LATER,),
                                          deadline=context.deadline(30))[0]
    later = fixtures.reader_snapshot(later_reader, deadline=context.deadline(30)).data
    initial = baseline[1].data
    _appearance_require(later["bus"] != initial["bus"] and later["dark"] == 1
        and "DejaVu Serif" in later["font"] and later["dpi"] > initial["dpi"] * 1.2,
        f"a new private toolkit bus started stale: {later}",
        "serve current preferences on every private launch bus", "inspect the owned GTK4 reader")
    _headers(context, (later_reader,), AppearancePhase.NEW_CLIENT)
    all_readers = (*readers, later_reader)

    candidate = fixtures.prepare_reload(deadline=context.deadline(30))
    context.experiments.run(AppearanceExperiment.RELOAD, ReloadAppearance(candidate),
                            deadline=context.deadline(30))
    fixtures.assert_clients_current(deadline=context.deadline(30))
    _headers(context, all_readers, AppearancePhase.AFTER_RELOAD)
    fixtures.frame(AppearanceFrame.LARGER_SERIF, deadline=context.deadline(30))
    for reader in all_readers:
        fixtures.stop_reader(reader, deadline=context.deadline(30))
    _close_clients(context)
