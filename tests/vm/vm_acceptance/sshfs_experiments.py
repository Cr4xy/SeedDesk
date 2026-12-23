"""
Physical experiment steps for the SSHFS case (no-value secret fields, pointer drag, reload key)
under declared experiment grants.
Presses aim by published control identity and return only after observing the expected business
fact.
"""

from . import account_locations as locations
from dataclasses import dataclass
import re
import shlex

from .application_operations import ApplicationObserver
from .causal_wait import await_condition
from .interactive import _withdraw_pointer, press_control, type_into_control, wait_control
from .journal import journal_event_count, journal_events, journal_snapshot, wait_for_journal
from .application_focus import focus_owned_window
from .keyboard import press_key, switch_display_vt, type_text, walk_switcher_to
from .operation import operation_scope
from .core import require
from .guest_recipes import selected_guest_recipe
from .sshfs_fixture_backend import KEY_PASSPHRASE
from .semantic_operations import Selector
from .sshfs_fixtures import ANSWER_CONTROL, CHOOSE_HOST_CONTROL, CONNECT_CONTROL, FOLDER_FIELD, NAME_FIELD, REFRESH_HOSTS_CONTROL, SECRET_FIELD, SECRET_FIELD_LABEL, SERVER_FIELD, AnswerCredential, ConnectForm, DisplaySshfs, FocusWindow, SshfsConnectionState, SshfsCredential, NotepadSaveAs, ReloadGeneration, SshfsExperiment, SshfsReload, host_row, question_control
from .visual import ppm_color_count, settle_frame
from .visual_constants import MENU_BAR_COLOR


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def answer_through_masked_wire(guest, backend, parameters, *, deadline):
    """
    Types the leased secret into the no-value secret field (like pam-unlock), presses Continue once
    with no replay, and awaits CONNECTED (proving acceptance on password-only and encrypted-key
    hosts).
    Waits for the field because the panel polls asynchronously after the service publishes the
    question (a guest run saw "Connecting" linger).
    """
    backend.require_session(parameters.session)
    # The fixture owns both secrets; lease the one this question names, type it
    # straight through the input route, and never store, return, or publish it.
    secret = {
        SshfsCredential.ACCOUNT_PASSWORD: selected_guest_recipe().password,
        SshfsCredential.KEY_PASSPHRASE: KEY_PASSPHRASE,
    }[parameters.credential]
    instance = backend.owned_window(parameters.window, deadline)
    with operation_scope(deadline, guest=guest) as bound:
        # Find the no-value secret field by control identity rather than question text.
        # Wait for it because the panel displays the service's question only on its next poll.
        field_node = wait_control(guest, Selector(
            instance.application, "password-field", SECRET_FIELD_LABEL,
            window=instance.window, control_id=question_control(parameters.question, SECRET_FIELD)))
        type_into_control(guest, Selector.from_node(instance.application, field_node), secret)
        # One Continue press, under this question; an uncertain submission is
        # never retried or reset.
        press_control(
            guest,
            Selector(instance.application, "button", "Continue",
                     window=instance.window, control_id=question_control(parameters.question, ANSWER_CONTROL)),
            complete=lambda before, after: True,
        )
        return backend.await_state(
            parameters.question.location_id, SshfsConnectionState.CONNECTED, deadline=bound
        )


#: The most of Notepad's visible texts one Save As description names.
SAVE_AS_EVIDENCE_TEXTS = 8


def save_as_evidence(inventory: dict, notepad: str, notepad_window: int, question_window: int) -> str:
    """
    Diagnostic summary after pressing Save: a lingering File Explorer question window indicates an
    ignored press, while Notepad's texts explain failures.
    Strictly descriptive; the press's outcome is still decided by "Saved" alone.
    """
    sources = [source for source in inventory.get("sources", []) if source.get("status") != "unavailable"]
    question = any(source.get("application_id") == "file-explorer" and source.get("window") == question_window
                   for source in sources)
    texts = [node.get("label") for source in sources
             if source.get("application_id") == notepad and source.get("window") == notepad_window
             for node in source.get("nodes", []) if node.get("role") == "text" and node.get("label")]
    shown = texts[:SAVE_AS_EVIDENCE_TEXTS] + (["…"] if len(texts) > SAVE_AS_EVIDENCE_TEXTS else [])
    return (f"File Explorer's question window {'still shown' if question else 'gone'}; "
            f"Notepad shows {shown!r}")


def bind_sshfs_experiments(guest, backend):
    def display(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            switch_display_vt(guest, "ctrl-alt-f9")
            settle_frame(guest, "sshfs-session", lambda frame:
                         ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
                         deadline_seconds=deadline.remaining)
            backend.display_observed(parameters.session)

    def connect_form(parameters, *, deadline):
        backend.require_session(parameters.session)
        instance = backend.owned_window(parameters.window, deadline)
        if instance.application != "file-explorer":
            raise TypeError("the network form belongs to an owned File Explorer window")
        if not parameters.name or bool(parameters.server) == bool(parameters.host):
            raise ValueError("the form needs a saved name and exactly one of a typed server or a picked host")

        def control(role, label, identity):
            return Selector(instance.application, role, label, window=instance.window, control_id=identity)

        with operation_scope(deadline, guest=guest) as bound:
            backend.require_unsaved(parameters.session, parameters.name, bound)
            if parameters.host:
                # Refreshing the picker has no visible transition of its own; it
                # is exercised here so the passive check after it means something.
                press_control(guest, control("button", "Refresh SSH hosts", REFRESH_HOSTS_CONTROL),
                              complete=lambda before, after: True)
                row = control("button", parameters.host, host_row(parameters.host))
                press_control(guest, control("button", "Choose configured host", CHOOSE_HOST_CONTROL),
                              complete=lambda before, after: bool(row.matching(after, enabled=True)))
                backend.assert_passive(parameters.session, deadline=bound)
                server = control("text-field", "Server or address", SERVER_FIELD)
                press_control(guest, row, complete=lambda before, after: bool(server.matching(after)))
            else:
                type_into_control(guest, control("text-field", "Server or address", SERVER_FIELD), parameters.server)
            if parameters.folder:
                type_into_control(guest, control("text-field", "Remote folder (optional)", FOLDER_FIELD),
                                  parameters.folder)
            type_into_control(guest, control("text-field", "Saved name", NAME_FIELD), parameters.name)
            press_control(guest, control("button", "Connect", CONNECT_CONTROL),
                          complete=lambda before, after: True)
            return backend.await_saved(parameters.session, parameters.name,
                                       parameters.server or parameters.host, parameters.folder, bound)

    def answer(parameters, *, deadline):
        return answer_through_masked_wire(guest, backend, parameters, deadline=deadline)


    def reload(parameters, *, deadline):
        backend.require_session(parameters.session)
        if type(parameters.outcome) is not SshfsReload:
            raise TypeError("the reload experiment needs its declared outcome")
        reject = parameters.outcome is SshfsReload.REJECT
        path, applications = backend.reload_candidate(parameters.outcome, deadline)
        with operation_scope(deadline, guest=guest) as bound:
            guest.ssh("/opt/seeddesk/seeddeskctl stage --desktop " + shlex.quote(path) + " --renderer /opt/seeddesk/seeddesk-renderer " + applications)
            if reject:
                candidate = guest.ssh(locations.expand("cat @CANONICAL_GENERATION_PATH@")).stdout.strip()
                target = locations.expand("@GENERATION_CATALOG_DIRECTORY@/") + candidate + "/seeddesk-desktop"
                guest.ssh("chmod u+w " + shlex.quote(target) + "; dd if=/bin/false of="
                          + shlex.quote(target) + " status=none")
            while True:
                bound.check("the SSHFS generation reload")
                before = journal_snapshot(guest)
                activated = journal_event_count(before, "desktop_generation_activated")
                failed = journal_event_count(before, "desktop_reload_failed")
                press_key(guest, "meta_l-w")
                journal, observed = wait_for_journal(guest, before, lambda log:
                    journal_event_count(log, "desktop_generation_activated") > activated
                    or journal_event_count(log, "desktop_reload_failed") > failed, bound.remaining)
                if not observed:
                    raise RuntimeError("the SSHFS fixture never crossed the requested reload boundary")
                failures = journal_events(journal, "desktop_reload_failed")[failed:]
                if failures:
                    error = failures[0].get("error", "the broker reported no reload error detail")
                    if journal_event_count(journal, "desktop_generation_activated") > activated:
                        raise RuntimeError("the SSHFS reload reported both activation and failure: " + error)
                    # A guest fsync can outlast the broker's snapshot budget.
                    # Only this explicit pre-commit refusal permits another
                    # press. Silence, lost input and other failures do not.
                    if re.fullmatch(r'sync generation entry "[^"\n]+" exceeded the generation snapshot deadline', error):
                        print("The guest could not sync the generation in time; retrying the refused SSHFS reload.",
                              flush=True)
                        continue
                    if not reject:
                        raise RuntimeError("the SSHFS generation reload was refused: " + error)
                elif reject:
                    raise RuntimeError("the SSHFS fixture activated the generation it was meant to reject")
                break
            if reject:
                guest.ssh("/opt/seeddesk/seeddeskctl stage --desktop /opt/seeddesk/seeddesk-desktop --renderer /opt/seeddesk/seeddesk-renderer " + applications)

    def notepad_save_as(parameters, *, deadline):
        backend.require_session(parameters.session)
        instance = backend.owned_window(parameters.window, deadline)
        app, window = instance.application, instance.window
        if app != "notepad":
            raise TypeError("the save belongs to an owned Notepad window")
        if not parameters.text.isprintable() or not parameters.file_name.isprintable():
            raise ValueError("Notepad receives printable text and a printable file name")
        with operation_scope(deadline, guest=guest) as bound:
            observer = ApplicationObserver(guest)
            await_condition(lambda: observer.refresh(instance, bound),
                            lambda current: current is not None and current.focused,
                            boundary="the owned Notepad window holding the keyboard",
                            seconds=bound.remaining, interval=0.2)
            open_before = frozenset(launch["serial"] for launch in observer.read(bound)["launches"]
                                    if launch["application_id"] == "file-explorer")
            type_text(guest, parameters.text)
            press_key(guest, "ctrl-shift-s")
            # Notepad asks the desktop, opening a standalone File Explorer question window that gets
            # keyboard focus only if it arrives within FOREGROUND_LAUNCH_MICROS (foreground.rs).
            # Only the window is awaited, and typed keys follow the keyboard focus given through
            # Notepad's switcher row.
            asking = await_condition(
                lambda: observer.candidates(observer.read(bound), "file-explorer", excluding=open_before),
                lambda found: len(found) == 1,
                boundary="File Explorer's window asking where Notepad saves",
                seconds=bound.remaining, interval=0.2)[0]
            focus_owned_window(guest, asking, deadline=bound, through=instance)
            explorer = asking.window
            save = Selector("file-explorer", "button", "Save", window=explorer)
            wait_control(guest, save, enabled=True)
            # Save as starts with its suggested name selected in the field that
            # has the keys, so what is typed replaces it, and choosing a folder
            # afterwards keeps it.
            type_text(guest, parameters.file_name)
            wait_control(guest, Selector("file-explorer", "text-field", parameters.file_name, window=explorer))
            note = Selector("file-explorer", "file", "note", window=explorer)
            press_control(guest, Selector("file-explorer", "button", parameters.target_name + " — Connected",
                                          window=explorer),
                          complete=lambda before, after: bool(note.matching(after, enabled=True)))
            saved = Selector(app, "text", "Saved " + parameters.file_name, window=window)
            press_control(guest, save, complete=lambda before, after: bool(saved.matching(after)),
                          describe=lambda after: save_as_evidence(after, app, window, explorer))
            await_condition(lambda: observer.read(bound),
                            lambda value: all(shown.get("id") != explorer for shown in value["windows"]),
                            boundary="File Explorer's question window closing once answered",
                            seconds=bound.remaining, interval=0.2)

    def focus_window(parameters, *, deadline):
        backend.require_session(parameters.session)
        instance = backend.owned_window(parameters.window, deadline)
        with operation_scope(deadline, guest=guest) as bound:
            observer = ApplicationObserver(guest)

            def holds_keyboard():
                current = observer.refresh(instance, bound)
                return current is not None and current.focused

            require(
                walk_switcher_to(guest, holds_keyboard),
                "the window switcher did not hand the keyboard to the owned window",
                "keep every owned window reachable through the canonical Alt+Tab switcher",
                "journalctl -t seeddesk -o cat",
            )

    def leave_network_panel(parameters, *, deadline):
        backend.require_session(parameters.session)
        instance = backend.owned_window(parameters.window, deadline)
        if instance.application != "file-explorer":
            raise TypeError("the network panel belongs to an owned File Explorer window")
        with operation_scope(deadline, guest=guest):
            # The shared withdrawal goes where no window and no shell control
            # is. No press is sent: leaving lets the stable panel refresh.
            _withdraw_pointer(guest)

    return {
        SshfsExperiment.DISPLAY_VT_RELEASE: ExperimentBinding(DisplaySshfs, display),
        SshfsExperiment.FOCUS_WINDOW: ExperimentBinding(FocusWindow, focus_window),
        SshfsExperiment.LEAVE_NETWORK_PANEL: ExperimentBinding(FocusWindow, leave_network_panel),
        SshfsExperiment.CONNECT_FORM: ExperimentBinding(ConnectForm, connect_form),
        SshfsExperiment.ANSWER_CREDENTIAL: ExperimentBinding(AnswerCredential, answer),
        SshfsExperiment.RELOAD_GENERATION: ExperimentBinding(ReloadGeneration, reload),
        SshfsExperiment.NOTEPAD_SAVE_AS: ExperimentBinding(NotepadSaveAs, notepad_save_as),
    }
