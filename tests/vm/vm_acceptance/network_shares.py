"""Native SMB/HTTPS-DAV integration case using owned servers and exact output bytes; Rust owns
state/failure policy and the common exporter supplies producer/namespace facts (excludes write,
discovery, NFS, timing thresholds, physical NAS, or phone/camera).
"""
from __future__ import annotations

from dataclasses import replace

from .explorer_location import open_explorer_location
from .network_shares_fixtures import (
    CLOSE_CONTROL, DISCONNECT_CONTROL, EDITOR_TITLE, PANEL_TITLE, AnswerShare,
    ConnectShare, DisplayShares, FocusShare, LeaveSharePanel, NetworkSharesExperiment,
    ShareFile, ShareKind, ShareResult,
)
from .operation_executor import KeyChord, Press, ScenarioContext
from .ui_outcomes import (
    AllOf, ControlFlags, ControlPresent, LocationState, ModalState,
    ReceiverState, WindowGone,
)


def network_shares_phase(context: ScenarioContext) -> None:
    fixtures, ui, observe, deadline = context.fixtures, context.ui, context.observations, context.deadline
    session = fixtures.prepare(deadline=deadline(120))

    def experiment(kind, parameters, seconds=60):
        return context.experiments.run(kind, parameters, deadline=deadline(seconds))

    def display():
        experiment(NetworkSharesExperiment.DISPLAY, DisplayShares(session))

    def focus(target):
        experiment(NetworkSharesExperiment.FOCUS, FocusShare(session, target), 30)

    def control(window, role, label, identity=None):
        return observe.resolve_control(replace(window.instance.selector(role, label), control_id=identity),
                                       deadline=deadline(30))

    def root(window):
        return control(window, "window", "File Explorer", "file-explorer-window")

    def listing(window):
        return control(window, "list", "File list", "browser-location")

    def matches(receiver):
        return ReceiverState(receiver, (("matches", True),), fresh=False)

    def wait_matches(receiver):
        observe.wait(matches(receiver), deadline=deadline(60))

    def leave(window):
        experiment(NetworkSharesExperiment.LEAVE_PANEL, LeaveSharePanel(session, window), 30)

    def add(window, kind, name):
        opener = control(window, "button", "Add network location…")
        ui.perform(Press(opener), ModalState(root(window), EDITOR_TITLE),
                   deadline=deadline(30), requires=ModalState(root(window)))
        connection = experiment(NetworkSharesExperiment.CONNECT_FORM, ConnectShare(session, window, kind, name))
        leave(window)
        return connection

    def close_panel(window):
        close = control(window, "button", "Close", CLOSE_CONTROL)
        ui.perform(Press(close), ModalState(root(window)), deadline=deadline(30))

    def close(window):
        ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window), deadline=deadline(30))
        fixtures.closed_window(window, deadline=deadline(30))

    # This run's CA is positively absent from default trust (fixture readiness)
    # before the product connects. A terminal native certificate refusal plus positive
    # mount/challenge absence proves refusal; silence can never satisfy it.
    display()
    browser = fixtures.launch_explorer(session, deadline=deadline(45))
    refused = add(browser, ShareKind.DAV, "Untrusted DAV fixture")
    # Failed leases remain owned until explicit Disconnect. Capture the actual
    # failed handle before release, including when TLS fails before the first
    # List observation, then join absence to that exact handle.
    failed = fixtures.terminal_result(refused, ShareResult.CERTIFICATE_FAILED, deadline=deadline(30))
    # Backends may request initial sign-in details before attempting TLS.
    # Answer only an actual owned callback, or retain a fast native refusal.
    question = fixtures.challenge(refused, browser, certificate_refusal=True, deadline=deadline(60))
    if question is not None:
        experiment(NetworkSharesExperiment.ANSWER_AUTHENTICATION, AnswerShare(session, browser, question, ShareKind.DAV))
        leave(browser)
    wait_matches(failed)
    refusal = fixtures.terminal_result(refused, ShareResult.CERTIFICATE_REFUSED, deadline=deadline(30))
    disconnect_failed = control(browser, "button", "Disconnect", DISCONNECT_CONTROL)
    ui.perform(Press(disconnect_failed), matches(refusal), deadline=deadline(60), requires=matches(failed))
    leave(browser)
    fixtures.forget(refused, deadline=deadline(30))
    close(browser)
    fixtures.trust_fixture_ca(session, deadline=deadline(60))
    fixtures.restart_session(session, deadline=deadline(90))
    display()

    # This app predates both mounts. Its retained launch/process birth is used
    # later to prove propagation, independently of the new-app namespace.
    early = fixtures.launch_probe_app(session, deadline=deadline(45))
    browser = fixtures.launch_explorer(session, deadline=deadline(45))

    cancelled = add(browser, ShareKind.SMB, "Cancelled SMB fixture")
    question = fixtures.challenge(cancelled, browser, deadline=deadline(60))
    cancelled_result = fixtures.terminal_result(cancelled, ShareResult.CANCELLED, deadline=deadline(30))
    # Cancel only the exact observed pending challenge. The positive terminal
    # observation names that attempt; a racing setup failure cannot pass.
    asking = ReceiverState(question.receiver, (("phase", "asking"),
        ("challenge", question.identity), ("attempt", question.attempt)), fresh=False)
    ui.perform(Press(question.cancel), matches(cancelled_result), deadline=deadline(60), requires=asking)
    leave(browser)
    observe.wait(ControlPresent(question.cancel, present=False), deadline=deadline(30))
    fixtures.forget(cancelled, deadline=deadline(30))
    close_panel(browser)

    mounts = []
    for kind, name in ((ShareKind.SMB, "SMB fixture"), (ShareKind.DAV, "Trusted DAV fixture")):
        connection = add(browser, kind, name)
        question = fixtures.challenge(connection, browser, deadline=deadline(60))
        connected = fixtures.terminal_result(connection, ShareResult.CONNECTED, deadline=deadline(30))
        experiment(NetworkSharesExperiment.ANSWER_AUTHENTICATION, AnswerShare(session, browser, question, kind))
        leave(browser)
        wait_matches(connected)
        mount = fixtures.mount(connection, deadline=deadline(60))
        mounts.append(mount)
        observe.wait(AllOf((ModalState(root(browser)), LocationState(listing(browser), mount.path))),
                     deadline=deadline(60))
        wait_matches(fixtures.enumeration(mount, deadline=deadline(60)))
        focus(early)
        wait_matches(fixtures.projected_bridge(early, mount, deadline=deadline(60)))
        focus(browser)

        # Tests explicit native file pulls matching the finite import API (writable shares expose
        # Copy, not Import, in File Explorer, and directory recursion is enumeration-only); each
        # file uses an empty destination and its own baseline.
        for selected in ShareFile:
            download = fixtures.allocate_download(mount, browser, selected, deadline=deadline(30))
            fixtures.native_import(download, deadline=deadline(90))
            wait_matches(fixtures.completed_download(download, deadline=deadline(30)))

    later = fixtures.launch_probe_app(session, deadline=deadline(45))
    for mount in mounts:
        focus(later)
        wait_matches(fixtures.projected_bridge(later, mount, deadline=deadline(60)))
    wait_matches(fixtures.source_unchanged(session, deadline=deadline(30)))

    def disconnect(mount):
        focus(browser)
        opener = control(browser, "button", PANEL_TITLE)
        ui.perform(Press(opener), ModalState(root(browser), PANEL_TITLE), deadline=deadline(30),
                   requires=ModalState(root(browser)))
        row = control(browser, "button", mount.connection.name + " — Connected",
                      "network-connection-" + mount.connection.location_id)
        action = control(browser, "button", "Disconnect", DISCONNECT_CONTROL)
        ui.ensure(Press(row), AllOf((ControlFlags(row, selected=True), ControlFlags(action, enabled=True))),
                  deadline=deadline(30), requires=ModalState(root(browser), PANEL_TITLE))
        result = fixtures.terminal_result(mount.connection, ShareResult.DISCONNECTED, deadline=deadline(30))
        ui.perform(Press(action), matches(result), deadline=deadline(60), requires=ControlFlags(action, enabled=True))
        leave(browser)
        close_panel(browser)
        fixtures.forget(mount.connection, deadline=deadline(30))

    disconnect(mounts[0])
    # Reuse the retained DAV owner/epoch/bridge path. Positive fresh native
    # enumeration and exact reads in both apps prove the other share survived;
    # a saved row or unchanged historical Connected label is insufficient.
    wait_matches(fixtures.enumeration(mounts[1], deadline=deadline(60)))
    for app in (early, later):
        focus(app)
        wait_matches(fixtures.projected_bridge(app, mounts[1], deadline=deadline(60)))
    focus(browser)
    open_explorer_location(context, browser, mounts[1].path, deadline=deadline(30))
    disconnect(mounts[1])
    wait_matches(fixtures.source_unchanged(session, deadline=deadline(30)))
    close(browser)
