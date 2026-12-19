from dataclasses import replace

from .explorer_location import open_explorer_location
from .operation_executor import KeyChord, Press, ScenarioContext
from .removable_fixtures import (
    AttachMedia, DisplayMedia, MediaEffect, MediaExperiment, UnplugMedia,
)
from .ui_outcomes import (
    AllOf, ControlFlags, ControlPresent, LocationState, ModalState,
    NewWorkCompleted, ReceiverState, ResourceIdentity,
)




def removable_media_phase(context: ScenarioContext) -> None:
    """Preserves USB, mount, removal-word, and read-only image oracles: narrow experiments own the
    VT chord and physical USB attach/unplug, while app presses wait on both UI and allocation-bound
    filesystem/device effects.
    """
    session = context.fixtures.prepare(deadline=context.deadline(30))
    context.experiments.run(MediaExperiment.DISPLAY_VT_RELEASE, DisplayMedia(session),
                            deadline=context.deadline(30))

    blank = context.experiments.run(MediaExperiment.ATTACH_USB, AttachMedia(session),
                                    deadline=context.deadline(60))
    context.fixtures.format_usb(blank, deadline=context.deadline(45))
    context.experiments.run(MediaExperiment.UNPLUG_USB, UnplugMedia(blank),
                            deadline=context.deadline(45))
    media = context.experiments.run(MediaExperiment.ATTACH_USB, AttachMedia(session),
                                    deadline=context.deadline(60))

    def effect(subject, kind):
        reference = context.fixtures.effect(subject, kind, deadline=context.deadline(45))
        return ReceiverState(reference, (("matches", True),), fresh=False)

    context.observations.wait(effect(media, MediaEffect.USB_MOUNTED), deadline=context.deadline(45))
    context.fixtures.write_and_read_usb(media, deadline=context.deadline(45))
    # Runs File Explorer copy/move/case-only rename/compress/extract and Notepad save on a real
    # FAT32 stick to test kernel quirks absent from headless filesystems: case-insensitivity,
    # refused chmod, 2s timestamps, and mount-inherited folder permissions.
    context.fixtures.operate_on_usb(media, deadline=context.deadline(90))
    # This is an intentional surprise unplug of a mounted, usable filesystem.
    # The experiment retains exact emulator resources and separately requires
    # the allocated guest device and its stale mount to disappear.
    context.experiments.run(MediaExperiment.UNPLUG_USB, UnplugMedia(media),
                            deadline=context.deadline(45))
    media = context.experiments.run(MediaExperiment.ATTACH_USB, AttachMedia(session),
                                    deadline=context.deadline(60))
    context.observations.wait(effect(media, MediaEffect.USB_MOUNTED), deadline=context.deadline(45))

    window = context.fixtures.explorer(session, deadline=context.deadline(30))
    root = context.observations.resolve_control(
        replace(window.instance.selector("window", "File Explorer"), control_id="file-explorer-window"),
        deadline=context.deadline(30))

    def control(role, label, *, identity=None, ancestor=None):
        return context.observations.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity, ancestor=ancestor),
            deadline=context.deadline(30))

    def device_button(row, word):
        if not row.title:
            raise AssertionError("a removal action must name the exact device it acts on")
        found = context.observations.resolve_resource_control(
            window, row.key, "button", word + " " + row.title, deadline=context.deadline(45))
        context.observations.wait(
            AllOf((ResourceIdentity(found.row, row.key),
                   ControlFlags(found.control, enabled=True, supports_press=True))),
            deadline=context.deadline(45))
        return found

    rows = context.fixtures.rows(media, deadline=context.deadline(45))
    # These two controls belong to the harness's actual borrowed optical
    # drive and mounted artifact volume. The fixture never acts on or retires
    # either one; their distinct offered words remain the business oracle.
    device_button(rows.optical_drive, "Eject")
    device_button(rows.optical_volume, "Unmount")
    removal = device_button(rows.usb_drive, "Safely Remove")
    title = "Safely Remove"
    context.ui.perform(Press(removal.control), ModalState(root, title),
                       deadline=context.deadline(45),
                       requires=AllOf((ModalState(root), ResourceIdentity(removal.row, rows.usb_drive.key))))
    dialog = control("dialog", title)
    # The fixed heading and the separate device name carry the same confirmation.
    device_name = control("text", rows.usb_drive.title, ancestor=("dialog", title))
    confirm = control("button", "Safely Remove", ancestor=("dialog", title))
    context.ui.perform(Press(confirm),
                       AllOf((NewWorkCompleted(root), ModalState(root), effect(media, MediaEffect.USB_GONE))),
                       deadline=context.deadline(45),
                       requires=AllOf((ControlPresent(dialog), ControlPresent(device_name))))

    context.fixtures.create_image(session, deadline=context.deadline(45))
    open_explorer_location(context, window, session.image_directory, deadline=context.deadline(45))
    listing = control("list", "File list", identity="browser-location")
    row = control("file", "fixture.iso")
    # The allocated directory contains only this image. The accepted listing
    # may already select it; otherwise the original Down selects that row.
    context.ui.ensure(KeyChord(window, ("down",)), ControlFlags(row, selected=True, focused=True),
                       deadline=context.deadline(30),
                       requires=AllOf((ModalState(root), LocationState(listing, session.image_directory))))
    actions = control("button", "Actions")
    context.ui.perform(Press(actions), ControlFlags(actions, expanded=True),
                       deadline=context.deadline(30),
                       requires=AllOf((ModalState(root), ControlFlags(row, selected=True))))
    mount_image = control("menu-item", "Mount Disk Image (read-only)")
    context.ui.perform(Press(mount_image),
                       AllOf((NewWorkCompleted(root), LocationState(listing, session.image_mount),
                              effect(session, MediaEffect.IMAGE_MOUNTED))),
                       deadline=context.deadline(45),
                       requires=AllOf((ControlFlags(actions, expanded=True), ControlFlags(row, selected=True))))

    image_row = context.fixtures.image_drive(session, deadline=context.deadline(45))
    close_image = device_button(image_row, "Unmount Image")
    # Retain the attempted attachment before the original press. If its
    # completion is lost, cleanup observes this attempt without replaying it.
    context.fixtures.admit_image_close(session, image_row, deadline=context.deadline(45))
    context.ui.perform(Press(close_image.control),
                       AllOf((NewWorkCompleted(root), LocationState(listing, session.home),
                              effect(session, MediaEffect.IMAGE_GONE))),
                       deadline=context.deadline(45),
                       requires=AllOf((ModalState(root), ResourceIdentity(close_image.row, image_row.key),
                                       LocationState(listing, session.image_mount))))
    context.fixtures.close_media(session, deadline=context.deadline(30))
