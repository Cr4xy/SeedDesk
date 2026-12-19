"""
Approved AccountsService and passwd/PAM round trip on a disposable account fixture;
only the password experiment types credentials, while profile edits reuse Settings' semantic editor.
"""
from __future__ import annotations

from dataclasses import replace

from .account_settings_fixtures import AccountSettingsExperiment, ChangeAccountPassword
from .explorer_location import open_explorer_location
from .operation_executor import GiveKeyboard, KeyChord, Press, ScenarioContext
from .ui_outcomes import (AllOf, ControlFlags, LocationState, ModalState, NewApplication,
                          NewWorkCompleted, WindowGone, WindowState, WorkResult)


def account_control(context, window, role, label, identity, *, deadline):
    return context.observations.resolve_control(
        replace(window.instance.selector(role, label), control_id=identity), deadline=deadline)


def choose_account_picture(context, window, files, scope):
    choose = account_control(context, window, "button", "Choose picture…", "account-choose-photo",
                             deadline=context.deadline(30))
    # The file chooser gets keyboard focus via Settings' launch request if it arrives within
    # `FOREGROUND_LAUNCH_MICROS` (`foreground.rs`), following the keyboard from Settings' switcher
    # row.
    result = context.ui.perform(Press(choose), NewApplication("file-explorer"),
                                deadline=context.deadline(60), requires=ModalState(scope))
    if len(result.evidence.windows) != 1:
        raise RuntimeError("Account picture selection did not acquire exactly one native chooser")
    picker = result.evidence.windows[0]
    context.ui.ensure(GiveKeyboard(picker, through=window), WindowState(picker, mapped=True, focused=True),
                      deadline=context.deadline(60))
    context.fixtures.retain_picture_chooser(picker, deadline=context.deadline(30))
    context.fixtures.await_chooser_settled(picker, deadline=context.deadline(30))
    account_control(context, picker, "window", "Choose your account picture", None,
                    deadline=context.deadline(30))
    directory, _, filename = files.photo.rpartition("/")
    open_explorer_location(context, picker, directory, deadline=context.deadline(30))
    listing = account_control(context, picker, "list", "File list", "browser-location",
                              deadline=context.deadline(30))
    row = account_control(context, picker, "file", filename, None, deadline=context.deadline(30))
    # An Open panel rejects an unchosen highlight even when only one file exists;
    # Ctrl+L moves focus to the path bar first so pressing the row registers as an explicit user
    # choice.
    path = account_control(context, picker, "text-field", "Path", "browser-path",
                           deadline=context.deadline(30))
    context.ui.perform(KeyChord(picker, ("ctrl", "l")), ControlFlags(path, focused=True),
                       deadline=context.deadline(30), requires=ControlFlags(listing, focused=True))
    context.ui.ensure(Press(row), ControlFlags(row, selected=True, focused=True),
                      deadline=context.deadline(30), requires=LocationState(listing, directory))
    accept = account_control(context, picker, "button", "Choose picture", None,
                             deadline=context.deadline(30))
    context.ui.perform(Press(accept), WindowGone(picker), deadline=context.deadline(30),
                       requires=AllOf((LocationState(listing, directory), ControlFlags(row, selected=True))))
    context.fixtures.closed_window(picker, deadline=context.deadline(30))
    save = account_control(context, window, "button", "Save picture", "account-save-photo",
                           deadline=context.deadline(30))
    context.observations.wait(AllOf((WindowState(window, focused=True), ControlFlags(save, enabled=True))),
                              deadline=context.deadline(60))
    context.ui.perform(Press(save), NewWorkCompleted(scope), deadline=context.deadline(60),
                       requires=ModalState(scope))


def account_settings_phase(context: ScenarioContext) -> None:
    files = context.fixtures.prepare(deadline=context.deadline(60))
    window = context.fixtures.launch(deadline=context.deadline(60))

    def control(role, label, identity):
        return account_control(context, window, role, label, identity, deadline=context.deadline(30))

    page = control("tree-item", "Account", "page-account")
    context.ui.ensure(Press(page), ControlFlags(page, selected=True), deadline=context.deadline(30))
    scope = control("window", "Settings window", "settings-window")
    # Refresh must have published a usable profile before the first editor is
    # resolved. Controls become enabled only for the accepted own-account data.
    name = control("text-field", "Full name", "account-real-name")
    context.observations.wait(ControlFlags(name, enabled=True), deadline=context.deadline(30))
    context.ui.replace_text(name, files.real_name, deadline=context.deadline(30))
    context.ui.perform(Press(control("button", "Save name", "account-save-name")),
                       NewWorkCompleted(scope), deadline=context.deadline(60))
    context.fixtures.assert_name(deadline=context.deadline(30))
    choose_account_picture(context, window, files, scope)
    context.fixtures.assert_photo(deadline=context.deadline(30))

    # Only the disposable account's own-data action is refused. The fixture
    # observes the installed PolicyKit decision before the one GUI submission.
    context.fixtures.deny_profile_edit(window, deadline=context.deadline(30))
    context.ui.replace_text(name, files.denied_name, deadline=context.deadline(30))
    context.ui.perform(Press(control("button", "Save name", "account-save-name")),
                       NewWorkCompleted(scope, WorkResult.FAILED), deadline=context.deadline(60))
    context.fixtures.assert_denied(deadline=context.deadline(30))
    # A refused save keeps the person's draft. Discard only this fixture's
    # changed draft through its real editor before password work and closing.
    context.ui.replace_text(name, files.real_name, deadline=context.deadline(30))

    context.experiments.run(AccountSettingsExperiment.CHANGE_PASSWORD, ChangeAccountPassword(window),
                            deadline=context.deadline(120))
    context.fixtures.assert_password(deadline=context.deadline(60))
    context.ui.perform(Press(control("button", "Close", "account-password-cancel")),
                       ModalState(scope), deadline=context.deadline(30),
                       requires=ModalState(scope, "Change password", "account-password"))
    context.ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window),
                       deadline=context.deadline(30))
    context.fixtures.closed_window(window, deadline=context.deadline(30))
