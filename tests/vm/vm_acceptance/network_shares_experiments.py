"""Editor/secret/VT/pointer seams: plain fields expose identity without value so edits complete on
the saved bookmark/attempt, and masked answers bind to the observed challenge; all inputs are single
dispatches—never retry Connect or credentials on transport uncertainty.
"""
from dataclasses import dataclass

from .application_focus import focus_owned_window
from .interactive import type_into_control, press_control
from .network_shares_fixtures import (
    CONNECT_CONTROL, NAME_FIELD, SERVER_FIELD, AnswerShare, ConnectShare,
    DisplayShares, FocusShare, LeaveSharePanel, NetworkSharesExperiment,
)
from .operation import operation_scope
from .semantic_operations import Selector


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_network_shares_experiments(guest, backend):
    def display(parameters, *, deadline):
        backend.display(parameters.session, deadline=deadline)

    def focus(parameters, *, deadline):
        instance = backend.focus_target(parameters.session, parameters.target, deadline=deadline)
        focus_owned_window(guest, instance, deadline=deadline)

    def connect(parameters, *, deadline):
        backend.require_session(parameters.session)
        instance = backend.owned_window(parameters.window, deadline)
        if instance.application != "file-explorer" or not parameters.name:
            raise ValueError("the network form needs its owned Explorer and a saved name")
        uri = parameters.session.uri(parameters.kind)

        def control(role, label, identity):
            return Selector(instance.application, role, label, window=instance.window, control_id=identity)

        with operation_scope(deadline, guest=guest) as bound:
            backend.require_unsaved(parameters.session, parameters.name, uri, bound)
            type_into_control(guest, control("text-field", "Server or address", SERVER_FIELD), uri)
            # A fresh Add form has an empty optional folder. The selected URI
            # already names this exact fixture root; no SSH alias/home semantics.
            type_into_control(guest, control("text-field", "Saved name", NAME_FIELD), parameters.name)
            press_control(guest, control("button", "Connect", CONNECT_CONTROL),
                          complete=lambda before, after: True)
            return backend.await_saved(parameters.session, parameters.name, uri, bound)

    def answer(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            backend.answer_authentication(parameters, deadline)

    def leave(parameters, *, deadline):
        backend.leave_panel(parameters.session, parameters.window, deadline=deadline)

    return {
        NetworkSharesExperiment.DISPLAY: ExperimentBinding(DisplayShares, display),
        NetworkSharesExperiment.FOCUS: ExperimentBinding(FocusShare, focus),
        NetworkSharesExperiment.CONNECT_FORM: ExperimentBinding(ConnectShare, connect),
        NetworkSharesExperiment.ANSWER_AUTHENTICATION: ExperimentBinding(AnswerShare, answer),
        NetworkSharesExperiment.LEAVE_PANEL: ExperimentBinding(LeaveSharePanel, leave),
    }
