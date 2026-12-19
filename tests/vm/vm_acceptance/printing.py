"""
One real GTK → portal → CUPS → driverless-printer round trip retaining Avahi/cups-pk-helper setup,
app drawing, and GTK/CUPS integration.
Portable consent/reload/refusal/cancellation run in headless sessions, and Printers page UI behavior
runs in Settings' own tests.
"""
from __future__ import annotations

from dataclasses import replace

from .operation_executor import KeyChord, Press, ScenarioContext
from .printing_fixtures import (
    PrintRequest, PrintStatus, PrintingApp,
)
from .ui_outcomes import (
    AllOf, ControlFlags, ControlPresent, FieldValue, ModalState, NewWorkCompleted,
    ReceiverState, VisibleText, WindowGone, WorkResult,
)


def approve_print(context, client, expected, deadline, owned=None):
    if owned is None:
        context.observations.wait(ReceiverState(client.receiver, (("phase", "picker"),), fresh=False),
                                  deadline=deadline)
        current = context.fixtures.dialog(client, deadline=deadline)
    else:
        current = owned
    context.ui.perform(Press(current.approve), expected, deadline=deadline,
        requires=AllOf((
            ModalState(current.output, "Print document", current.identity),
            ControlPresent(current.dialog),
            VisibleText(current.approve, current.document_label),
        )))
    context.observations.wait(ModalState(current.output), deadline=deadline)


def printing_phase(context: ScenarioContext) -> None:
    files = context.fixtures.prepare(deadline=context.deadline(30))

    def control(window, role, label, identity=None):
        return context.observations.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity),
            deadline=context.deadline(30))

    def launch_control():
        # Settings opens on its first page; the Printers page is chosen in its
        # sidebar, and its own first refresh finishes before anything else.
        window = context.fixtures.launch(PrintingApp.CONTROL, deadline=context.deadline(30))
        printers = control(window, "tree-item", "Printers", "page-printers")
        context.ui.ensure(Press(printers), ControlFlags(printers, selected=True),
                          deadline=context.deadline(30))
        context.fixtures.await_printers(window, deadline=context.deadline(30))
        return window

    def owner(window):
        # Settings states the window state of the page it shows on its root.
        return control(window, "window", "Settings window", "settings-window")

    def page(window, chosen):
        tabs = tuple(control(window, "button", label, identity) for label, identity in (
            ("Printers", "printer-tab-printers"), ("Your jobs", "printer-tab-jobs"),
            ("Add printer", "printer-tab-add")))
        target = tabs[chosen]
        context.ui.ensure(Press(target), AllOf(tuple(
            ControlFlags(tab, selected=index == chosen) for index, tab in enumerate(tabs))),
            deadline=context.deadline(30))

    def work(window, target, result=WorkResult.SUCCEEDED):
        context.ui.perform(Press(target), NewWorkCompleted(owner(window), result),
                           deadline=context.deadline(30))

    def refresh(window, result=WorkResult.SUCCEEDED):
        work(window, control(window, "button", "Refresh", "printer-refresh"), result)

    def close(window, deadline=None):
        deadline = deadline or context.deadline(30)
        if window.instance.application == "seedterm":
            context.fixtures.finish_callers(window, deadline=deadline)
        context.ui.perform(KeyChord(window, ("alt", "f4")), WindowGone(window),
                           deadline=deadline)
        context.fixtures.closed_window(window, deadline=deadline)

    def allocate(request, deadline):
        client = context.fixtures.allocate_client(terminal, request, deadline=deadline)
        context.fixtures.release_client(client, deadline=deadline)
        return client

    def state(client, phase, *fields):
        return ReceiverState(client.receiver, (("phase", phase), *fields), fresh=False)

    def status(window, expected):
        context.fixtures.assert_status(window, expected, deadline=context.deadline(30))

    printer = launch_control()
    page(printer, 2)
    work(printer, control(printer, "button", "Discover driverless printers", "printer-discover"))
    found = context.fixtures.discovered_printer(printer, deadline=context.deadline(30))
    assert "SeedDesk Printing Fixture" in found.label, "discovery omitted the advertised name"
    context.fixtures.assert_no_queues(deadline=context.deadline(30))
    name = control(printer, "text-field", "Queue name", "printer-queue-name")
    address = control(printer, "text-field", "Address", "printer-address")
    discovered_address = found.label.rsplit(" — ", 1)[-1]
    context.ui.perform(Press(found.control), FieldValue(address, discovered_address),
                       deadline=context.deadline(30))
    context.ui.replace_text(name, files.queue, deadline=context.deadline(30))
    context.ui.perform(KeyChord(name, ("tab",)),
        AllOf((ControlFlags(name, focused=False), ControlFlags(address, focused=True))),
        deadline=context.deadline(30))
    context.observations.wait(FieldValue(address, discovered_address),
                              deadline=context.deadline(30))
    work(printer, control(printer, "button", "Add system printer", "printer-add"))
    status(printer, PrintStatus.ADDED)
    page(printer, 0)
    refresh(printer)
    work(printer, context.fixtures.queue_control(printer, deadline=context.deadline(30)))
    status(printer, PrintStatus.DETAILS)
    context.fixtures.assert_painted(printer, deadline=context.deadline(8))
    work(printer, control(printer, "button", "Use as my default printer", "printer-default"))
    status(printer, PrintStatus.DEFAULT)
    context.fixtures.assert_user_default(deadline=context.deadline(30))
    close(printer)
    terminal = context.fixtures.launch(PrintingApp.TERMINAL, deadline=context.deadline(30))

    deadline = context.deadline(150)
    toolkit = allocate(PrintRequest.GTK, deadline)
    approve_print(context, toolkit, state(toolkit, "accepted"), deadline)
    gtk_job = context.fixtures.accepted_job(toolkit, deadline=deadline)
    context.fixtures.assert_gtk_document(gtk_job, deadline=deadline)
    context.fixtures.assert_options(gtk_job, deadline=deadline)
    context.fixtures.complete_delivery(gtk_job, deadline=deadline)
    context.fixtures.assert_only_job(gtk_job, deadline=deadline)
    close(terminal, deadline)
