"""Navigates File Explorer to accepted UI content (never editable draft or host/guest pathname
existence). Completion does not prove the input caused a concurrent navigation or that a later file
mutation finished.
"""
from dataclasses import replace

from .operation import Deadline
from .operation_executor import KeyChord, ScenarioContext
from .ui_outcomes import (
    AllOf, ControlFlags, ControlPresent, FieldValue, LocationState,
    UnsupportedOutcome, WindowRef,
)


def open_explorer_location(context: ScenarioContext, window: WindowRef,
                           address: str, *, deadline: Deadline):
    """Submits an exact path in the canonical Explorer window (absolute filesystem paths or "trash:"
    only). Deliberately rejects URIs with credentials, the "cmd" shortcut, or relative paths under
    unknown state.
    """
    if (type(window) is not WindowRef or window.instance.application != "file-explorer"
            or type(address) is not str or not address.isprintable()
            or len(address.encode("utf-8")) > 4096
            or not (address.startswith("/") or address == "trash:")):
        raise UnsupportedOutcome("Explorer navigation requires its owned window and a full filesystem destination")
    path = context.observations.resolve_control(
        replace(window.instance.selector("text-field", "Path"), control_id="browser-path"),
        deadline=deadline)
    listing = context.observations.resolve_control(
        replace(window.instance.selector("list", "File list"), control_id="browser-location"),
        deadline=deadline)
    visible = AllOf((ControlPresent(path), ControlPresent(listing)))
    # Ctrl+L belongs to the list keymap. Escape leaves an already focused
    # path/filter editor; it is skipped when the list already owns the keys.
    # Modal replacement makes these saved browser controls unavailable.
    context.ui.ensure(KeyChord(window, ("esc",)), ControlFlags(listing, focused=True),
                      deadline=deadline, requires=visible)
    context.ui.perform(KeyChord(window, ("ctrl", "l")), ControlFlags(path, focused=True),
                       deadline=deadline, requires=ControlFlags(listing, focused=True))
    context.ui.replace_text(path, address, deadline=deadline)
    return context.ui.perform(
        KeyChord(path, ("ret",)),
        AllOf((LocationState(listing, address), ControlFlags(path, focused=False))),
        deadline=deadline, requires=FieldValue(path, address))
