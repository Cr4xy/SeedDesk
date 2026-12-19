from dataclasses import replace

from .explorer_location import open_explorer_location
from .operation_executor import Press, ScenarioContext
from .transfer_fixtures import (
    TransferEffect, TransferExperiment, TransferFocus, TransferReload, TransferSetup, TransferUnplug,
)
from .ui_outcomes import (
    AllOf, ControlFlags, FieldValue, LocationState, ModalState, NewWorkCompleted,
    ReceiverState, ResourceIdentity,
)


def transfer_devices_phase(context: ScenarioContext) -> None:
    session = context.fixtures.prepare(deadline=context.deadline(90))
    context.experiments.run(TransferExperiment.DISPLAY, TransferSetup(session), deadline=context.deadline(30))
    first = context.fixtures.explorer(session, deadline=context.deadline(45))
    second = context.fixtures.explorer(session, deadline=context.deadline(45))
    old_client = context.fixtures.terminal(session, deadline=context.deadline(45))

    def focus(window):
        context.experiments.run(TransferExperiment.FOCUS, TransferFocus(session, window),
                                deadline=context.deadline(30))

    def control(window, role, label, identity=None):
        return context.observations.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity), deadline=context.deadline(30))

    def effect(subject, kind):
        reference = context.fixtures.effect(subject, kind, deadline=context.deadline(45))
        return ReceiverState(reference, (("matches", True),), fresh=False)

    def rows(device, action):
        one = context.fixtures.row(first, device, action, deadline=context.deadline(45))
        two = context.fixtures.row(second, device, action, deadline=context.deadline(45))
        if one.key != two.key:
            raise AssertionError('the two registered Explorer clients disagree on the exact MTP attachment')
        return one, two

    def connect(device):
        focus(first)
        one, _ = rows(device, 'connect')
        root = context.fixtures.root_control(first, deadline=context.deadline(30))
        context.ui.perform(Press(one.control),
                           AllOf((NewWorkCompleted(root), effect(device, TransferEffect.MOUNTED))),
                           deadline=context.deadline(60),
                           requires=AllOf((ModalState(root), ResourceIdentity(one.row, one.key))))
        mount = context.fixtures.mounted(device, deadline=context.deadline(60))
        focus(first)
        one, _ = rows(device, 'open')
        listing = control(first, 'list', 'File list', 'browser-location')
        context.ui.perform(Press(one.control),
                           AllOf((NewWorkCompleted(root), LocationState(listing, mount.root))),
                           deadline=context.deadline(45),
                           requires=AllOf((ModalState(root), ResourceIdentity(one.row, one.key))))
        return mount, one.key

    device = context.experiments.run(TransferExperiment.ATTACH, TransferSetup(session),
                                     deadline=context.deadline(60))
    mount, original_key = connect(device)
    focus(old_client)
    context.fixtures.probe(old_client, mount, deadline=context.deadline(45))
    new_client = context.fixtures.terminal(session, deadline=context.deadline(45))
    context.fixtures.probe(new_client, mount, deadline=context.deadline(45))

    # Native enumeration supplied this storage parent; neither the QEMU
    # storage name nor a GVfs URI/root pathname is guessed by the scenario.
    focus(first)
    open_explorer_location(context, first, mount.sample_parent, deadline=context.deadline(45))
    root = context.fixtures.root_control(first, deadline=context.deadline(30))
    listing = control(first, 'list', 'File list', 'browser-location')
    sample = control(first, 'file', mount.sample_name)
    context.ui.perform(Press(sample), ControlFlags(sample, selected=True), deadline=context.deadline(30),
                       requires=AllOf((ModalState(root), LocationState(listing, mount.sample_parent))))
    importing = context.fixtures.import_control(first, mount, deadline=context.deadline(30))
    title = 'Import ' + mount.sample_name
    context.ui.perform(Press(importing.control), ModalState(root, title), deadline=context.deadline(30),
                       requires=AllOf((ResourceIdentity(importing.row, importing.key),
                                       ControlFlags(sample, selected=True),
                                       LocationState(listing, mount.sample_parent))))
    destination = context.fixtures.import_field(first, mount, deadline=context.deadline(30))
    directory = session.root + '/imports'
    context.ui.replace_text(destination, directory, deadline=context.deadline(30))
    confirm = context.fixtures.import_confirm(first, mount, deadline=context.deadline(30))
    context.ui.perform(Press(confirm.control),
                       AllOf((NewWorkCompleted(root), ModalState(root), effect(mount, TransferEffect.IMPORTED))),
                       deadline=context.deadline(60),
                       requires=AllOf((ModalState(root, title), FieldValue(destination, directory),
                                       ResourceIdentity(confirm.row, confirm.key))))
    context.fixtures.import_receipt(first, mount, deadline=context.deadline(30))

    context.experiments.run(TransferExperiment.RELOAD, TransferReload(session, mount),
                            deadline=context.deadline(60))
    one, _ = rows(device, 'open')
    if one.key != original_key:
        raise AssertionError('desktop reload changed the retained MTP attachment resource')

    context.experiments.run(TransferExperiment.UNPLUG, TransferUnplug(device), deadline=context.deadline(45))
    device = context.experiments.run(TransferExperiment.ATTACH, TransferSetup(session),
                                     deadline=context.deadline(60))
    mount, new_key = connect(device)
    if new_key == original_key:
        raise AssertionError('the new MTP arrival reused the retired Explorer resource')
    focus(old_client)
    context.fixtures.probe(old_client, mount, deadline=context.deadline(45))

    disconnect, _ = rows(device, 'disconnect')
    focus(first)
    root = context.fixtures.root_control(first, deadline=context.deadline(30))
    context.ui.perform(Press(disconnect.control),
                       AllOf((NewWorkCompleted(root), effect(mount, TransferEffect.DISCONNECTED))),
                       deadline=context.deadline(45),
                       requires=AllOf((ModalState(root), ResourceIdentity(disconnect.row, disconnect.key))))
    focus(old_client)
    context.fixtures.probe(old_client, mount, absent=True, deadline=context.deadline(45))
    context.fixtures.close(session, deadline=context.deadline(30))
