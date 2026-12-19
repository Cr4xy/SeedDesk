from __future__ import annotations
from .operation_executor import KeyChord, Press, ScenarioContext
from .sshfs_fixtures import (
    CHOOSE_HOST_CONTROL, PANEL_FORM_TITLE, PANEL_HOSTS_TITLE, ConnectForm, NotepadSaveAs,
    ReloadGeneration, SshfsConnectionState, SshfsEffect, SshfsExperiment, SshfsNamespaceCheck,
    SshfsNotice, SshfsReload, trash_refused_notice,
)
from .ui_outcomes import (
    AllOf, ControlFlags, ControlIntent, ControlPresent, FieldValue, LocationState, ModalState,
    NewWorkCompleted, ReceiverState, WindowGone, WindowState, WorkResult,
)
from .sshfs_setup import SshfsRun

CONNECTED = SshfsConnectionState.CONNECTED

def sshfs_phase(context: ScenarioContext) -> None:
    run = SshfsRun(context)
    fixtures, ui, observe, deadline = context.fixtures, context.ui, context.observations, context.deadline
    hosts = fixtures.hosts(run.session, deadline=deadline(30))
    assert {"seeddesk-fixture", "seeddesk-second", "seeddesk-via-jump"} <= set(hosts), \
        "static aliases/includes were not discovered"
    assert "127.0.0.*" not in hosts and "127.0.0.1" not in hosts, \
        "wildcard rules were presented as enumerated servers"
    fixtures.assert_passive(run.session, deadline=deadline(30))
    opening = run.open_form()
    choose = run.control(run.b.window, "button", "Choose configured host", identity=CHOOSE_HOST_CONTROL)
    ui.perform(Press(choose), run.showing(PANEL_HOSTS_TITLE, opening), deadline=deadline(30),
               requires=run.showing(PANEL_FORM_TITLE, opening))
    back = run.control(run.b.window, "button", "Back to location", identity=CHOOSE_HOST_CONTROL)
    ui.perform(Press(back), run.showing(PANEL_FORM_TITLE, opening), deadline=deadline(30),
               requires=run.showing(PANEL_HOSTS_TITLE, opening))
    first = context.experiments.run(
        SshfsExperiment.CONNECT_FORM,
        ConnectForm(run.session, run.b.window, "Fixture projects", host="seeddesk-fixture", folder=run.session.projects),
        deadline=deadline(60))
    first = fixtures.await_state(first.location_id, CONNECTED, deadline=deadline(60))
    assert first.local_path, "the connected location has no local path"
    fixtures.bind_mount(first.location_id, deadline=deadline(30))
    observe.wait(AllOf((ModalState(run.b.root), LocationState(run.b.listing, first.local_path),
                        ControlPresent(run.intent(run.b.window, "file", "note")))), deadline=deadline(60))
    observe.wait(run.effect(SshfsEffect.MATCH_EXECUTED), deadline=deadline(30))
    second_window = fixtures.launch_explorer(run.session, deadline=deadline(30))
    other = run.browse(second_window)
    saved_row = run.control(second_window, "button", "Fixture projects — Connected")
    ui.perform(Press(saved_row),
               AllOf((LocationState(other.listing, first.local_path),
                      ControlPresent(run.intent(second_window, "file", "note")))),
               deadline=deadline(60), requires=ModalState(other.root))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    run.close_window(second_window)
    observe.wait(WindowState(run.b.window, mapped=True), deadline=deadline(30))
    run.row("note")
    fixtures.early_terminal(SshfsNamespaceCheck.READS_NOTE, first, deadline=deadline(30))
    foreign = fixtures.plant_foreign_mount(run.session, first, deadline=deadline(30))
    fixtures.save(foreign, "seeddesk-fixture", run.session.projects, connect=True, deadline=deadline(30))
    fixtures.await_state(foreign.location_id, SshfsConnectionState.UNAVAILABLE, deadline=deadline(45))
    fixtures.mount_absent(foreign.location_id, deadline=deadline(30))
    fixtures.forget(foreign.location_id, deadline=deadline(30))
    observe.wait(run.effect(SshfsEffect.FOREIGN_KEPT), deadline=deadline(30))
    fixtures.remove_foreign_mount(run.session, deadline=deadline(30))
    run.gone(run.b.window, "button", "Foreign occupied path — Unavailable")
    fixtures.early_terminal(SshfsNamespaceCheck.WRITES_CREATED, first, deadline=deadline(30))
    observe.wait(run.effect(SshfsEffect.TERMINAL_WROTE_THROUGH), deadline=deadline(30))
    run.focus(run.early)
    chooser = fixtures.start_directory_chooser(run.early, first, deadline=deadline(150))
    picker = ReceiverState(chooser.receiver, (("phase", "picker"),), fresh=False)
    observe.wait(picker, deadline=deadline(150))
    fixtures.await_chooser_settled(chooser, deadline=deadline(30))
    select = run.control(chooser.window, "button", "Select")
    ui.perform(Press(select),
               ReceiverState(chooser.receiver, (("phase", "approved"), ("paths", [first.local_path])), fresh=False),
               deadline=deadline(150), requires=picker)
    observe.wait(WindowGone(chooser.window), deadline=deadline(30))
    fixtures.closed_window(chooser.window, deadline=deadline(30))
    run.focus(run.b.window)
    run.row("note")
    fixtures.prepare_copy_source(run.session, deadline=deadline(30))
    run.go(run.session.copy_source)
    run.present(run.b.window, "file", "copied.txt")
    run.copy_all("link", "Copied 3 items — paste with Ctrl+V.")
    run.go(first.local_path)
    run.present(run.b.window, "file", "note")
    run.paste(run.effect(SshfsEffect.UI_COPY))
    run.present(run.b.window, "file", "copied.txt")
    # Repeated paste/conflicts and raw-name variants run through the real
    # App/worker filesystem matrix in app/recovery_flow.rs.
    selected = run.row("copied.txt")
    confirm = run.open_dialog(("delete",), "Move copied.txt to Trash?", requires=ControlFlags(selected, selected=True))
    run.chord(("ret",), run.refused_work(), requires=ControlPresent(confirm))
    run.dismiss_attention(trash_refused_notice(first.local_path + "/copied.txt"))
    observe.wait(run.effect(SshfsEffect.TRASH_REFUSED), deadline=deadline(30))
    run.cut("copied.txt")
    run.go(run.session.move_target)
    run.paste_refused(SshfsNotice.DIFFERENT_FILESYSTEMS.value)
    observe.wait(run.effect(SshfsEffect.CROSS_FILESYSTEM_MOVE_REFUSED), deadline=deadline(30))
    # Drag and same-mount Cut/Paste refusal/reporting are deterministic
    # App input-route tests; the native unsupported rename remains below.
    run.go(first.local_path)
    selected = run.row("copied.txt")
    rename = ControlIntent(run.b.window, "text-field", "copied.txt")
    run.chord(("f2",), ControlPresent(rename), requires=ControlFlags(selected, selected=True))
    field = run.control(run.b.window, "text-field", "copied.txt", identity="browser-rename")
    ui.replace_text(field, "renamed.txt", deadline=deadline(30))
    complaint = run.notice(SshfsNotice.RENAME_REFUSED.value)
    ui.perform(KeyChord(field, ("ret",)),
               AllOf((NewWorkCompleted(run.b.root, WorkResult.FAILED), FieldValue(field, "renamed.txt"), complaint)),
               deadline=deadline(30), requires=FieldValue(field, "renamed.txt"))
    ui.perform(KeyChord(field, ("esc",)),
               AllOf((ModalState(run.b.root), ControlPresent(field, present=False), complaint)),
               deadline=deadline(30), requires=AllOf((complaint, ControlFlags(field, enabled=True))))
    observe.wait(run.effect(SshfsEffect.RENAME_REFUSED), deadline=deadline(30))
    fixtures.prepare_remote_alias(run.session, first, deadline=deadline(30))
    # Leave the file rows so hover stability does not hold back the alias's folder facts.
    home = run.control(run.b.window, "tree-item", "Home", ancestor=("tree", "Folders"))
    ui.perform(Press(home), LocationState(run.b.listing, run.session.home),
               deadline=deadline(30), requires=ModalState(run.b.root))
    run.go(run.session.root)
    selected = run.row("remote-alias", "folder")
    run.chord(("ret",), ControlPresent(run.intent(run.b.window, "file", "note")), requires=ControlFlags(selected, selected=True))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    run.go(first.local_path)
    run.present(run.b.window, "file", "note")
    notepad = fixtures.launch_notepad(run.session, deadline=deadline(30))
    context.experiments.run(SshfsExperiment.NOTEPAD_SAVE_AS,
                            NotepadSaveAs(run.session, notepad, "Saved from Notepad", "notepad.txt", "Fixture projects"),
                            deadline=deadline(60))
    observe.wait(run.effect(SshfsEffect.NOTEPAD_SAVED), deadline=deadline(30))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    run.close_window(notepad)
    run.row("note")
    run.close_window(run.b.window)
    context.experiments.run(SshfsExperiment.RELOAD_GENERATION, ReloadGeneration(run.session, SshfsReload.ACCEPT),
                            deadline=deadline(60))
    run.b = run.browse(fixtures.launch_explorer(run.session, deadline=deadline(30)))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    context.experiments.run(SshfsExperiment.RELOAD_GENERATION, ReloadGeneration(run.session, SshfsReload.REJECT),
                            deadline=deadline(60))
    fixtures.mount_reused(first.location_id, first, deadline=deadline(30))
    fixtures.early_terminal(SshfsNamespaceCheck.READS_NOTE, first, deadline=deadline(30))

    run.go(run.session.home)
    run.release(first)
