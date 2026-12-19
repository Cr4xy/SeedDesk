"""VM smoke for real GlobalShortcuts integration (launcher, session-bus portal activation,
scanned-out approval, kernel/libinput/uinput keyboards, VT switch, Settings); session policy runs in
src/compositor/headless/global_shortcuts.rs.
"""
from __future__ import annotations

from dataclasses import replace

from .operation_executor import KeyChord, Press
from .semantic_operations import Selector
from .shortcut_experiment_types import ChordDelivery, ClientExperiment, ExperimentId, TestChord
from .shortcut_fixtures import EntryName, PortalRequest, ShortcutArtifact, ShortcutClient, SettingsView
from .ui_outcomes import (AllOf, ControlFlags, ReceiverState, TextContent, VisibleText, WindowGone,
                          WindowState)


def _require(condition, missing, repair, verify):
    if not condition:
        raise RuntimeError(f"{missing}. Repair: {repair}. Verify: {verify}")


def _receiver(client: ShortcutClient, **fields) -> ReceiverState:
    return ReceiverState(client.receiver, (("nonce", client.receiver.nonce), *fields.items()))


def _wait(context, client, *, seconds=150, **fields):
    context.observations.wait(_receiver(client, **fields), deadline=context.deadline(seconds))
    return context.fixtures.state(client)


def _shell_prompt(context, *, deadline):
    return context.observations.resolve_control(
        Selector("seeddesk-desktop", "button", "Press shortcut",
                 ancestor=("dialog", "Application shortcuts")), deadline=deadline)


def approve_shortcut(context, client: ShortcutClient, *, application_label: str,
                     trigger: str, result_fields: tuple[tuple[str, object], ...]):
    """Verify the program's suggested draft and its receiver; Save re-checks the same draft after
    pointer preparation, which is an observed boundary rather than an atomic focus reservation or
    unique prompt receipt.
    """
    deadline = context.deadline(150)
    before = context.fixtures.state(client)
    if before.phase != "approving" or before.binding is None:
        raise RuntimeError("shortcut approval requires its exact pending public request")
    binding = (("nonce", client.receiver.nonce), *before.binding)
    pending = ReceiverState(client.receiver, (*binding, ("phase", "approving")))
    result = ReceiverState(client.receiver, (*binding, *result_fields, ("response", 0)))

    def phase():
        return deadline.cap(context.deadline(30).remaining, dilate=False)

    capture = _shell_prompt(context, deadline=phase())

    def sibling(role, label):
        return context.observations.resolve_control(
            replace(capture.selector, role=role, label=label, sources=None, control_id=None),
            deadline=phase())

    assigned = context.observations.resolve_control(replace(
        capture.selector, role="text", label="Assigned", sources=None,
        control_id="shortcut-prompt-assigned"), deadline=phase())
    message = context.observations.resolve_control(replace(
        capture.selector, role="text", label="Message", sources=None,
        control_id="shortcut-prompt-message"), deadline=phase())

    prompt = AllOf((pending, ControlFlags(capture, enabled=True, focused=False),
                    VisibleText(capture, f"Application: {application_label}"),
                    VisibleText(capture, "Action 1 of 1: Push to talk")))
    chosen = AllOf((prompt, TextContent(assigned, f"Assigned: {trigger}"),
                    TextContent(message, "Combination selected. Save to apply these choices.")))
    context.observations.wait(prompt, deadline=phase())
    context.ui.perform(Press(sibling("button", "Use suggestion")), chosen,
                       requires=prompt, deadline=phase())
    context.ui.perform(Press(sibling("button", "Save")),
                       result,
                       requires=chosen, deadline=phase())
    return context.fixtures.state(client)


def _close_window(context, window):
    # The scenario expects ordinary topmost-window focus restoration. Observe
    # that exact owned window before closing; never acquire focus silently.
    context.observations.wait(WindowState(window, mapped=True, focused=True),
                              deadline=context.deadline(30))
    context.ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window),
                       deadline=context.deadline(30))


def _delivery(context, client, chord, count):
    return context.experiments.run(ExperimentId.CHORD_DELIVERY,
                                  ChordDelivery(client, chord, count),
                                  deadline=context.deadline(30))


def application_shortcuts_phase(context) -> None:
    fixtures = context.fixtures
    first = fixtures.launch_terminal(PortalRequest(trigger="CTRL+y"), deadline=context.deadline(30))
    _wait(context, first, phase="approving")
    bound = approve_shortcut(context, first, application_label="SeedTerm (seedterm)",
                             trigger="Ctrl+y", result_fields=(("phase", "bound"),))
    _require(bound.isolated and bound.shortcuts == (("talk", "Ctrl+y"),),
            f"the public shortcut response was incorrect: {bound!r}",
            "return only approved bindings with public trigger descriptions", "inspect the owned shortcut receiver")
    # On the guest's German keyboard the key marked Z types the y, and the
    # real terminal's own shell still runs what is typed after it.
    _delivery(context, first, TestChord.CTRL_Z, 2)
    fixtures.assert_terminal_owner(first.terminal, bound.parent_pid, deadline=context.deadline(20))
    settings = fixtures.configure(first, SettingsView("Ctrl+y"), deadline=context.deadline(150))
    fixtures.close(first, deadline=context.deadline(150))
    _close_window(context, settings)
    _close_window(context, first.terminal)
    desktop_entry_shortcuts(context)
    fixtures.capture(ShortcutArtifact.FINISHED)


def desktop_entry_shortcuts(context) -> None:
    fixtures = context.fixtures
    entries = fixtures.prepare_entries()
    by_name = {entry.name: entry for entry in entries}
    amber = fixtures.launch_entry(by_name[EntryName.AMBER], deadline=context.deadline(30))
    _wait(context, amber, phase="approving")
    approve_shortcut(context, amber, application_label="Shortcut Amber (org.seeddesk.ShortcutAmber)",
                     trigger="Ctrl+F10", result_fields=(("phase", "bound"),))
    _delivery(context, amber, TestChord.CTRL_F10, 2)
    # Overlapping uinput keyboards, one removed, and a real VT switch.
    context.experiments.run(ExperimentId.KEYBOARD_LIFETIME, ClientExperiment(amber),
                            deadline=context.deadline(210))
    fixtures.close(amber, deadline=context.deadline(150))
    fixtures.remove_entries(entries)
