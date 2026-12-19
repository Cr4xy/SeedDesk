from __future__ import annotations
from .operation_executor import KeyChord, Press, ScenarioContext
from .sshfs_fixtures import (
    ANSWER_CONTROL, CANCEL_ANSWER_CONTROL, OPEN_CONNECT_CONTROL, PANEL_LIST_TITLE,
    SECRET_FIELD_LABEL, AnswerCredential, DisplaySshfs, SshfsConnection, SshfsConnectionState,
    SshfsCredential, SshfsEffect, SshfsExperiment, SshfsNamespaceCheck, SshfsRefusal,
    question_control,
)
from .ui_outcomes import AllOf, ControlFlags, ControlPresent, ModalState
from .sshfs_setup import SshfsRun

CHANGED_KEY_LOCATION = "1" * 32
AUTOMATIC_LOCATION = "2" * 32
PASSIVE_LOCATION = "3" * 32
CONNECTED = SshfsConnectionState.CONNECTED
DISCONNECTED = SshfsConnectionState.DISCONNECTED

def sshfs_authentication_phase(context: ScenarioContext) -> None:
    run = SshfsRun(context)
    fixtures, ui, observe, deadline = context.fixtures, context.ui, context.observations, context.deadline
    typed = run.add_location("Typed host home", server="seedtest@127.0.0.1")
    typed = fixtures.await_state(typed.location_id, CONNECTED, deadline=deadline(60))
    observe.wait(ModalState(run.b.root), deadline=deadline(30))
    fixtures.early_terminal(SshfsNamespaceCheck.READS_HOME_NOTE, typed, deadline=deadline(30))
    run.go(run.session.home)
    run.release(typed)
    secret_field = run.intent(run.b.window, "password-field", SECRET_FIELD_LABEL)
    for target, credential in (("seeddesk-password", SshfsCredential.ACCOUNT_PASSWORD),
                               ("seeddesk-encrypted", SshfsCredential.KEY_PASSPHRASE),
                               ("seeddesk-new-host", None)):
        connection = run.add_location(target, server=target, folder=run.session.projects)
        question = fixtures.await_question(connection.location_id, deadline=deadline(30))
        opening = run.panel()
        listed = run.showing(PANEL_LIST_TITLE, opening)
        if target == "seeddesk-encrypted":
            # Cancelling ends the question through an ordinary disconnect; a
            # deliberate new Open / Connect asks a new question, never the old one.
            cancel = run.control(run.b.window, "button", "Cancel", identity=question_control(question, CANCEL_ANSWER_CONTROL))
            ui.perform(Press(cancel), ControlFlags(cancel, enabled=False), deadline=deadline(30),
                       requires=listed)
            run.leave_network_panel()
            observe.wait(ControlPresent(secret_field, present=False), deadline=deadline(30))
            fixtures.await_state(connection.location_id, DISCONNECTED, deadline=deadline(30))
            fixtures.assert_no_question(connection.location_id, deadline=deadline(30))
            reopen = run.control(run.b.window, "button", "Open / Connect", identity=OPEN_CONNECT_CONTROL)
            # Enter invokes Open / Connect while the pointer stays off the
            # panel, allowing its renewed question to appear.
            ui.perform(KeyChord(run.b.window, ("ret",)), ControlPresent(secret_field), deadline=deadline(30),
                       requires=AllOf((listed, ControlFlags(reopen, enabled=True))))
            renewed = fixtures.await_question(connection.location_id, deadline=deadline(30))
            assert renewed.serial != question.serial, "an ended authentication question was reused"
            question = renewed
        if credential is None:
            assert question.confirmation and question.fingerprint_shown, \
                "the new host question was not OpenSSH's complete host-key question"
            accept = run.control(run.b.window, "button", "Accept", identity=question_control(question, ANSWER_CONTROL))
            ui.perform(Press(accept), ModalState(run.b.root), deadline=deadline(45), requires=listed)
        else:
            assert not question.confirmation, f"{target} asked a confirmation instead of a secret"
            # The service has the question; the panel shows it on its next poll.
            observe.wait(ControlPresent(secret_field), deadline=deadline(30))
            context.experiments.run(SshfsExperiment.ANSWER_CREDENTIAL,
                                    AnswerCredential(run.session, run.b.window, question, credential),
                                    deadline=deadline(45))
        connection = fixtures.await_state(connection.location_id, CONNECTED, deadline=deadline(45))
        observe.wait(ModalState(run.b.root), deadline=deadline(30))
        fixtures.early_terminal(SshfsNamespaceCheck.READS_NOTE, connection, deadline=deadline(30))
        # Explorer browses this mount; navigate home before disconnecting.
        run.go(run.session.home)
        run.release(connection)
    observe.wait(run.effect(SshfsEffect.HOST_KEY_RECORDED), deadline=deadline(30))
    agent = run.add_location("Fixture login agent", server="seeddesk-agent", folder=run.session.projects)
    agent = fixtures.await_state(agent.location_id, CONNECTED, deadline=deadline(45))
    fixtures.assert_no_question(agent.location_id, deadline=deadline(30))
    observe.wait(ModalState(run.b.root), deadline=deadline(30))
    run.go(run.session.home)
    run.release(agent)
    changed = SshfsConnection(CHANGED_KEY_LOCATION, "Changed host key")
    fixtures.save(changed, "seeddesk-changed-host", run.session.projects, connect=True, deadline=deadline(30))
    fixtures.await_state(changed.location_id, SshfsConnectionState.UNAVAILABLE, deadline=deadline(45))
    observe.wait(run.refusal(changed.location_id, SshfsRefusal.CHANGED_HOST_KEY), deadline=deadline(30))
    observe.wait(run.effect(SshfsEffect.CHANGED_KEY_EVIDENCE_KEPT), deadline=deadline(30))
    fixtures.service_disconnect(changed.location_id, deadline=deadline(30))
    fixtures.await_state(changed.location_id, DISCONNECTED, deadline=deadline(45))
    fixtures.forget(changed.location_id, deadline=deadline(30))
    run.gone(run.b.window, "button", "Changed host key — Disconnected")
    automatic = SshfsConnection(AUTOMATIC_LOCATION, "Automatic key")
    fixtures.save(automatic, "seeddesk-fixture", run.session.projects, connect=False, on_session_start=True,
                  deadline=deadline(30))
    passive = SshfsConnection(PASSIVE_LOCATION, "Automatic password")
    fixtures.save(passive, "seeddesk-password", run.session.projects, connect=False, on_session_start=True,
                  deadline=deadline(30))
    fixtures.restart_session(run.session, deadline=deadline(60))
    context.experiments.run(SshfsExperiment.DISPLAY_VT_RELEASE, DisplaySshfs(run.session), deadline=deadline(30))
    fixtures.await_service(run.session, deadline=deadline(45))
    fixtures.await_state(automatic.location_id, CONNECTED, deadline=deadline(45))
    fixtures.await_state(passive.location_id, SshfsConnectionState.NEEDS_AUTHENTICATION, deadline=deadline(45))
    fixtures.assert_no_question(passive.location_id, deadline=deadline(30))
    for location in (automatic, passive):
        fixtures.service_disconnect(location.location_id, deadline=deadline(30))
        fixtures.await_state(location.location_id, DISCONNECTED, deadline=deadline(45))
        fixtures.forget(location.location_id, deadline=deadline(30))
