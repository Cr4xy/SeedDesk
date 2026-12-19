from __future__ import annotations
from dataclasses import dataclass, replace
from .explorer_location import open_explorer_location
from .operation_executor import KeyChord, Press, ScenarioContext
from .sshfs_fixtures import (
    ATTENTION_TITLE, CLOSE_CONTROL, PANEL_FORM_TITLE, PANEL_LIST_TITLE, ConnectForm,
    DisplaySshfs, FocusWindow, SshfsConnectionState, SshfsExperiment, connection_row,
    status_label,
)
from .ui_outcomes import (
    AllOf, ControlFlags, ControlIntent, ControlPresent, ControlRef, ModalState,
    NewWorkCompleted, ReceiverState, TextContent, WindowGone, WindowRef, WorkResult,
)

DISCONNECTED = SshfsConnectionState.DISCONNECTED

@dataclass(frozen=True)
class Browser:

    window: WindowRef
    root: ControlRef
    listing: ControlRef
    status: ControlRef

class SshfsRun:

    def __init__(self, context: ScenarioContext):
        self.context = context
        self.fixtures, self.ui, self.observe, self.deadline = self.context.fixtures, self.context.ui, self.context.observations, self.context.deadline
        self.session = self.fixtures.prepare(deadline=self.deadline(90))
        self.context.experiments.run(SshfsExperiment.DISPLAY_VT_RELEASE, DisplaySshfs(self.session),
                                deadline=self.deadline(30))
        self.fixtures.await_service(self.session, deadline=self.deadline(30))
        self.early = self.fixtures.launch_early_terminal(self.session, deadline=self.deadline(45))
        self.b = self.browse(self.fixtures.launch_explorer(self.session, deadline=self.deadline(30)))

    def control(self, window, role, label, *, identity=None, ancestor=None):
        return self.observe.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity, ancestor=ancestor),
            deadline=self.deadline(30))

    def browse(self, window):
        return Browser(window,
                       self.control(window, "window", "File Explorer", identity="file-explorer-window"),
                       self.control(window, "list", "File list", identity="browser-location"),
                       self.control(window, "text", "Status", identity="browser-status-message"))

    def matched(self, reference):
        return ReceiverState(reference, (("matches", True),), fresh=False)

    def effect(self, kind):
        return self.matched(self.fixtures.effect(kind, deadline=self.deadline(30)))

    def refusal(self, location_id, kind):
        return self.matched(self.fixtures.refusal(location_id, kind, deadline=self.deadline(30)))

    def intent(self, window, role, label):
        return ControlIntent(window, role, label)

    def present(self, window, role, label):
        self.observe.wait(ControlPresent(self.intent(window, role, label)), deadline=self.deadline(30))

    def gone(self, window, role, label):
        self.observe.wait(ControlPresent(self.intent(window, role, label), present=False), deadline=self.deadline(30))

    def go(self, address):
        open_explorer_location(self.context, self.b.window, address, deadline=self.deadline(30))

    def row(self, name, role="file"):
        found = self.control(self.b.window, role, name)
        self.ui.ensure(Press(found), ControlFlags(found, selected=True, focused=True),
                  deadline=self.deadline(30), requires=ModalState(self.b.root))
        return found

    def chord(self, keys, outcome, *, requires=None, seconds=30):
        return self.ui.perform(KeyChord(self.b.window, keys), outcome, deadline=self.deadline(seconds), requires=requires)

    def open_dialog(self, keys, title, *, requires):
        self.chord(keys, ModalState(self.b.root, title), requires=requires)
        # The producer's actual creation ID becomes this saved dialog's
        # ancestry. A later same-title dialog cannot replace its controls.
        return self.control(self.b.window, "dialog", title)

    def notice(self, text):
        return TextContent(self.b.status, status_label(text))

    def cut(self, name):
        selected = self.row(name)
        self.chord(("ctrl", "x"), self.notice(f"Cut {name} — paste with Ctrl+V."),
              requires=AllOf((ModalState(self.b.root), ControlFlags(selected, selected=True))))

    def copy_all(self, unselected_row, copied):
        # Ctrl+A is proved by a row the listing did not select on arrival, and
        # Ctrl+C by the status line naming what the clipboard now holds.
        other = self.control(self.b.window, "file", unselected_row)
        self.ui.ensure(KeyChord(self.b.window, ("ctrl", "a")), ControlFlags(other, selected=True),
                  deadline=self.deadline(30), requires=ModalState(self.b.root))
        self.chord(("ctrl", "c"), self.notice(copied), requires=ModalState(self.b.root))

    def paste(self, *outcomes):
        self.chord(("ctrl", "v"), AllOf((NewWorkCompleted(self.b.root), *outcomes)), requires=ModalState(self.b.root))

    def refused_work(self):
        # Built per use: the reload experiment relaunches the Explorer and
        # rebinds `b`, and an outcome built once before that would name the
        # window that is gone, another input scope than the chord it follows.
        return AllOf((NewWorkCompleted(self.b.root, WorkResult.FAILED), ModalState(self.b.root, ATTENTION_TITLE)))

    def dismiss_attention(self, text=None):
        close = self.control(self.b.window, "button", "Close", ancestor=("dialog", ATTENTION_TITLE))
        closed = ModalState(self.b.root) if text is None else AllOf((ModalState(self.b.root), self.notice(text)))
        self.ui.perform(Press(close), closed, deadline=self.deadline(30), requires=ModalState(self.b.root, ATTENTION_TITLE))

    def paste_refused(self, text):
        self.chord(("ctrl", "v"), self.refused_work(), requires=ModalState(self.b.root))
        self.dismiss_attention(text)

    def close_window(self, window):
        self.ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window), deadline=self.deadline(30))
        self.fixtures.closed_window(window, deadline=self.deadline(30))

    def panel(self):
        return self.control(self.b.window, "dialog", PANEL_LIST_TITLE)

    def showing(self, title, opening):
        return ModalState(self.b.root, title, opening.selector.control_id)

    def open_form(self):
        add = self.control(self.b.window, "button", "Add network location…")
        self.ui.perform(Press(add), ModalState(self.b.root, PANEL_FORM_TITLE), deadline=self.deadline(30),
                   requires=ModalState(self.b.root))
        return self.panel()

    def open_list(self):
        opener = self.control(self.b.window, "button", PANEL_LIST_TITLE)
        self.ui.perform(Press(opener), ModalState(self.b.root, PANEL_LIST_TITLE), deadline=self.deadline(30),
                   requires=ModalState(self.b.root))
        return self.panel()

    def select_connection(self, opening, connection, action_label, action_identity, *, state="Connected"):
        entry = self.control(self.b.window, "button", connection.name + " — " + state,
                        identity=connection_row(connection.location_id))
        action = self.control(self.b.window, "button", action_label, identity=action_identity)
        self.ui.ensure(Press(entry), AllOf((ControlFlags(entry, selected=True), ControlFlags(action, enabled=True))),
                  deadline=self.deadline(30), requires=self.showing(PANEL_LIST_TITLE, opening))
        return entry, action

    def close_panel(self, opening):
        close = self.control(self.b.window, "button", "Close", identity=CLOSE_CONTROL)
        self.ui.perform(Press(close), ModalState(self.b.root), deadline=self.deadline(30),
                   requires=self.showing(PANEL_LIST_TITLE, opening))

    def add_location(self, name, *, server="", host="", folder=""):
        self.open_form()
        connection = self.context.experiments.run(
            SshfsExperiment.CONNECT_FORM,
            ConnectForm(self.session, self.b.window, name, server=server, host=host, folder=folder),
            deadline=self.deadline(60))
        self.leave_network_panel()
        return connection

    def leave_network_panel(self):
        # Automatic list and question changes wait while the pointer is over
        # the panel. Leave it before observing the service's next UI state.
        self.context.experiments.run(SshfsExperiment.LEAVE_NETWORK_PANEL, FocusWindow(self.session, self.b.window),
                                deadline=self.deadline(30))

    def release(self, connection):
        self.fixtures.service_disconnect(connection.location_id, deadline=self.deadline(30))
        self.fixtures.await_state(connection.location_id, DISCONNECTED, deadline=self.deadline(45))
        self.fixtures.forget(connection.location_id, deadline=self.deadline(30))
        # The forgotten row leaves the sidebar before anything else is aimed there.
        self.gone(self.b.window, "button", connection.name + " — Disconnected")

    def focus(self, window):
        self.context.experiments.run(SshfsExperiment.FOCUS_WINDOW, FocusWindow(self.session, window),
                                deadline=self.deadline(30))
