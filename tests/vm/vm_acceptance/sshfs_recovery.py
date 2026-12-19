"""Native SSHFS transfer, kernel-error and exact helper recovery witnesses."""
from __future__ import annotations
from .operation_executor import KeyChord, Press, ScenarioContext
from .sshfs_fixtures import (
    ATTENTION_TITLE, DISCONNECT_CONTROL, OPEN_TERMINAL_CONTROL, PANEL_LIST_TITLE,
    SshfsConnection, SshfsConnectionState, SshfsEffect, SshfsFault, SshfsNamespaceCheck,
    SshfsNotice, SshfsRefusal, copy_failed_notice,
)
from .ui_outcomes import (
    AllOf, ControlFlags, ModalState, ObservedWorkCompleted, ReceiverState, WorkResult,
)
from .sshfs_setup import SshfsRun

SECOND_LOCATION = "1234567890abcdef1234567890abcdef"
PROBLEM_LOCATION = "4" * 32
CONNECTED = SshfsConnectionState.CONNECTED
DISCONNECTED = SshfsConnectionState.DISCONNECTED

def sshfs_recovery_phase(context: ScenarioContext) -> None:
    run = SshfsRun(context)
    fixtures, ui, observe, deadline = context.fixtures, context.ui, context.observations, context.deadline
    first = SshfsConnection("5" * 32, "Fixture projects")
    fixtures.save(first, "seeddesk-fixture", run.session.projects, connect=True, deadline=deadline(30))
    first = fixtures.await_state(first.location_id, CONNECTED, deadline=deadline(60))
    fixtures.bind_mount(first.location_id, deadline=deadline(30))
    fixtures.prepare_transfer(run.session, deadline=deadline(30))
    for fault in (SshfsFault.STOP, SshfsFault.KILL):
        if fault is SshfsFault.KILL:
            fixtures.hold_remote_handle(first, deadline=deadline(30))
        run.go(run.session.large_source)
        large = run.control(run.b.window, "file", "large.bin")
        ui.ensure(KeyChord(run.b.window, ("ctrl", "a")), ControlFlags(large, selected=True),
                  deadline=deadline(30), requires=ModalState(run.b.root))
        run.chord(("ctrl", "c"), run.notice("Copied large.bin — paste with Ctrl+V."), requires=ModalState(run.b.root))
        run.go(first.local_path)
        run.present(run.b.window, "file", "note")
        transfer_deadline = deadline(60)
        held = ReceiverState(fixtures.arm_transfer_fault(run.session, fault, deadline=transfer_deadline),
                             (("held", True),), fresh=False)
        ui.perform(KeyChord(run.b.window, ("ctrl", "v")), held,
                   requires=ModalState(run.b.root), deadline=transfer_deadline)
        copying = observe.work(run.b.root, run.b.window, deadline=deadline(30))
        fixtures.complete_transfer_fault(run.session, deadline=transfer_deadline)
        if fault is SshfsFault.STOP:
            # Wait for UNAVAILABLE before selecting the row: the service's periodic mount probe
            # relabels it once the paused server leaves it unanswered, and a relabel between press
            # preparation and dispatch leaves the row unready (as seen on loaded hosts).
            # Disconnect is refused as busy in either state.
            fixtures.await_state(first.location_id, SshfsConnectionState.UNAVAILABLE, deadline=deadline(45))
            opening = run.open_list()
            entry, disconnect = run.select_connection(opening, first, "Disconnect", DISCONNECT_CONTROL,
                                                  state="Unavailable")
            ui.perform(Press(disconnect), run.refusal(first.location_id, SshfsRefusal.BUSY), deadline=deadline(30),
                       requires=AllOf((run.showing(PANEL_LIST_TITLE, opening), ControlFlags(entry, selected=True))))
            fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
            run.close_panel(opening)
            stop = run.control(run.b.window, "button", "Stop copy")
            ui.perform(Press(stop), ControlFlags(stop, enabled=False), deadline=deadline(30),
                       requires=ModalState(run.b.root))
            fixtures.resume_transfer_fault(run.session, deadline=deadline(30))
            observe.wait(AllOf((ObservedWorkCompleted(copying, WorkResult.FAILED),
                                ModalState(run.b.root, ATTENTION_TITLE))), deadline=deadline(45))
            # Stop removed the hidden partial file, so the retained report is
            # the batch summary and the reason alone; its status label is bounded.
            run.dismiss_attention(copy_failed_notice(SshfsNotice.COPY_CANCELLED.value))
            observe.wait(run.effect(SshfsEffect.PARTIAL_REMOVED), deadline=deadline(30))
        else:
            observe.wait(AllOf((ObservedWorkCompleted(copying, WorkResult.FAILED),
                                ModalState(run.b.root, ATTENTION_TITLE))), deadline=deadline(45))
            # On a dead mount the hidden partial file cannot be removed, so the dialog starts with
            # COPY_INCOMPLETE (reason varies with fault).
            # Read it before dismissal because a listing refresh on the dead mount overwrites the
            # status line with its own error.
            fixtures.attention_mentions(run.b.window, SshfsNotice.COPY_INCOMPLETE, deadline=deadline(30))
            run.dismiss_attention()
            fixtures.await_state(first.location_id, SshfsConnectionState.UNAVAILABLE, deadline=deadline(45))
            fixtures.restart_primary_server(run.session, deadline=deadline(30))
            fixtures.await_state(first.location_id, CONNECTED, deadline=deadline(45))
            fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
            fixtures.release_remote_handle(run.session, deadline=deadline(30))
            observe.wait(run.effect(SshfsEffect.OLD_HANDLE_INVALIDATED), deadline=deadline(30))
            observe.wait(run.effect(SshfsEffect.PARTIAL_RETAINED), deadline=deadline(30))
        fixtures.early_terminal(SshfsNamespaceCheck.READS_NOTE, first, deadline=deadline(30))
        # Negative evidence: the settled failure and a fresh read must not
        # resume a cancelled or uncertain mutating request.
        fixtures.no_replay(run.session, first, deadline=deadline(30))
        fixtures.remove_partial(run.session, deadline=deadline(30))
    # The too-small disk is refused by the free-space check before anything is
    # written; the refusing folder fails at creating the hidden partial file.
    for name, folder, reason, kept in (
            ("Full disk", run.session.full, SshfsNotice.NOT_ENOUGH_SPACE, SshfsEffect.FULL_DISK_UNTOUCHED),
            ("Permission refused", run.session.denied, SshfsNotice.PERMISSION_DENIED, SshfsEffect.DENIED_UNTOUCHED)):
        problem = SshfsConnection(PROBLEM_LOCATION, name)
        fixtures.save(problem, "seeddesk-fixture", folder, connect=True, deadline=deadline(30))
        problem = fixtures.await_state(problem.location_id, CONNECTED, deadline=deadline(60))
        run.go(problem.local_path)
        run.paste_refused(copy_failed_notice(reason.value))
        observe.wait(run.effect(kept), deadline=deadline(30))
        run.go(run.session.home)
        run.release(problem)
    observe.wait(run.effect(SshfsEffect.SOURCE_UNCHANGED), deadline=deadline(30))
    second = SshfsConnection(SECOND_LOCATION, "Fixture logs")
    fixtures.save(second, "seeddesk-via-jump", run.session.logs, connect=True, read_only=True, deadline=deadline(30))
    second = fixtures.await_state(second.location_id, CONNECTED, deadline=deadline(60))
    fixtures.bind_mount(second.location_id, deadline=deadline(30))
    fixtures.early_terminal(SshfsNamespaceCheck.READ_ONLY_REFUSED, second, deadline=deadline(30))
    observe.wait(run.effect(SshfsEffect.READ_ONLY_KEPT), deadline=deadline(30))
    run.go(second.local_path)
    run.present(run.b.window, "file", "log")
    run.paste_refused(copy_failed_notice(SshfsNotice.READ_ONLY.value))
    observe.wait(run.effect(SshfsEffect.READ_ONLY_COPY_ABSENT), deadline=deadline(30))
    run.go(run.session.home)
    fixtures.kill_helper(second.location_id, deadline=deadline(30))
    observe.wait(run.refusal(second.location_id, SshfsRefusal.HELPER_ENDED), deadline=deadline(30))
    fixtures.mount_reused(second.location_id, second, deadline=deadline(30))
    fixtures.early_terminal(SshfsNamespaceCheck.DEAD_READ_ENOTCONN, second, deadline=deadline(30))
    fixtures.service_connect(second.location_id, deadline=deadline(30))
    renewed = fixtures.await_state(second.location_id, CONNECTED, deadline=deadline(60))
    fixtures.mount_replaced(second.location_id, second, deadline=deadline(30))
    fixtures.assert_new_helper(second.location_id, deadline=deadline(30))
    fixtures.early_terminal(SshfsNamespaceCheck.READS_LOG, renewed, deadline=deadline(30))
    opening = run.open_list()
    entry, open_here = run.select_connection(opening, first, "Open terminal here", OPEN_TERMINAL_CONTROL)
    terminal = fixtures.open_terminal_here(run.b.window, open_here, first, deadline=deadline(45))
    fixtures.terminal_holds_directory(terminal, first, deadline=deadline(30))
    fixtures.service_disconnect(first.location_id, deadline=deadline(30))
    busy = run.refusal(first.location_id, SshfsRefusal.BUSY)
    observe.wait(busy, deadline=deadline(30))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    fixtures.forget(first.location_id, expect_refused=True, deadline=deadline(30))
    run.close_window(terminal)
    run.close_panel(opening)
    fixtures.service_disconnect(first.location_id, deadline=deadline(30))
    fixtures.await_state(first.location_id, DISCONNECTED, deadline=deadline(45))
    fixtures.early_terminal(SshfsNamespaceCheck.LOCAL_WRITE_REFUSED, first, deadline=deadline(30))
    fixtures.forget(first.location_id, deadline=deadline(30))
    observe.wait(run.effect(SshfsEffect.NOTE_KEPT), deadline=deadline(30))
    run.gone(run.b.window, "button", "Fixture projects — Disconnected")
    run.release(second)
