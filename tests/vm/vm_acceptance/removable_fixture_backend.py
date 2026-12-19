from __future__ import annotations

from dataclasses import dataclass
import json
import shlex
import uuid

from .emulator_devices import EmulatorDeviceOwner
from . import file_ops_probe
from .fixture_backend import (
    GuestFixtureBackend, await_value, raise_cleanup_failures, retire_owners, retire_receivers,
    run_probe_once
)
from .interactive import semantic_ui_inventory
from .launch import launch_command
from .operation import StaleObservation, operation_scope
from .removable_diagnostics import read_automount_state, read_holders
from .removable_mounts import for_guest, image_mount, usb_mount
from .removable_files import ALLOCATE, RETIRE, UNMOUNT_IMAGE, WRITE_NOTE, owned_tool_source
from .removable_fixtures import MediaEffect, MediaRow, MediaRows, MediaSession, UsbMedia
from .removable_source import MediaSource
from .ui_outcomes import ReceiverObservation, ReceiverRef, WindowRef
from .visual_constants import TRUSTED_CONTROLLER_PATH
import atomic_file


@dataclass
class _Attachment:
    public: UsbMedia
    physical: object
    attachment: dict | None = None
    gone: bool = False
    formatted: bool = False


class GuestRemovableFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations, receivers, ledger, *, probe_factory=None):
        self._init_backend(guest, bridge, observations, receivers=receivers)
        self._devices = EmulatorDeviceOwner(guest, ledger)
        self._image = self._source = self._session = self._directories = None
        self._account = None
        self._image_receipt = None
        self._attachments = []
        self._references = []
        self._probe_factory = probe_factory
        self._tool_owners = []
        self._explorer = None
        self._image_close_attachment = None
        self._session_started = self._display_ready = self._image_started = False
        self._attach_pending = False
        self._media_closed = False
        self._operated = False

    def _program(self, program, request, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            answer = self._guest.ssh('python3 -c ' +
                                    shlex.quote(for_guest(program)) + ' ' + shlex.quote(json.dumps(request, separators=(',', ':'))))
        if len(answer.stdout.encode()) > 65536:
            raise RuntimeError('the finite media operation returned an oversized receipt')
        value = json.loads(answer.stdout)
        if type(value) is not dict:
            raise RuntimeError('the finite media operation returned no receipt')
        self._token.check()
        return value

    def _owned_tool(self, operation, request, deadline, accept):
        # The shared constructor is inert. Register the owner before startup
        # can create a unit, launch SSH or lose its first readiness response.
        factory = self._probe_factory
        if factory is None:
            from .guest_probe_process import GuestProbeProcess
            factory = GuestProbeProcess
        envelope = {'operation': operation, 'allocation': self._session.allocation,
                    'uid': self._account[0], 'gid': self._account[1], 'request': request}
        owner = factory(self._guest, None, for_guest(owned_tool_source(operation)),
                        (json.dumps(envelope, separators=(',', ':')),), lifetime=deadline)
        self._tool_owners.append((operation, owner))
        def validate(value):
            if (type(value) is not dict or set(value) != {'operation', 'allocation', 'receipt'}
                    or value['operation'] != operation or value['allocation'] != self._session.allocation
                    or type(value['receipt']) is not dict):
                raise RuntimeError('the owned media tool returned no exact completion receipt')
            # Keep allocation/file evidence before ACK lets the payload close
            # its descriptors and publish terminal success. A later failed
            # main result cannot discard the cleanup identity already learned.
            accept(value['receipt'])
        with operation_scope(deadline, guest=self._guest):
            run_probe_once(owner, deadline, validate,
                           'the finite media tool published another result instead of completion')
            print('removable_tool_retirement ' + json.dumps({'operation': operation,
                'allocation': self._session.allocation, 'retirement': owner.retirement}), flush=True)

    def prepare(self, *, deadline):
        self._token.check()
        if self._session is not None or self._retired:
            raise RuntimeError('the removable-media fixture is already allocated or retired')
        allocation = uuid.uuid4().hex
        root = '/home/seedtest/media-' + allocation
        self._session = MediaSession(allocation, '/home/seedtest', root + '/images',
                                     root + '/images/fixture.iso', image_mount())
        # Both host and guest allocations are registered before their first
        # side effect. A lost reply leaves explicit retained cleanup custody.
        self._image = self._devices.allocate_image(deadline=deadline)
        with operation_scope(deadline, guest=self._guest):
            answer = self._guest.ssh('python3 -c ' + shlex.quote(ALLOCATE) + ' ' + shlex.quote(allocation))
            value = json.loads(answer.stdout)
            if (type(value) is not dict or set(value) != {'directories', 'uid', 'gid'}
                    or type(value['directories']) is not dict or set(value['directories']) != {'root', 'images', 'contents'}
                    or any(type(identity) is not list or len(identity) != 2
                           or any(type(part) is not int or part < 0 for part in identity)
                           for identity in value['directories'].values())
                    or type(value['uid']) is not int or value['uid'] <= 0
                    or type(value['gid']) is not int or value['gid'] < 0):
                raise RuntimeError('media setup did not retain its exact directories and account')
            self._directories, self._account = value['directories'], (value['uid'], value['gid'])
            self._source = MediaSource(self._guest, self._session)
            self._source.serials.append(self._image.serial)
            self._session_started = True
            self._guest.ssh(launch_command('/opt/seeddesk/seeddeskctl', '/opt/seeddesk/seeddesk',
                '/opt/seeddesk/seeddesk-desktop', self._guest.application_ids))
            self._bridge.session_restarted()
            self._source.bind(deadline)
        return self._session

    def require_session(self, session):
        self._require_session_of(
            session, MediaSession, 'this media session is not the live fixture allocation',
            extra_missing=self._source is None,
        )
        return self._source

    def _media(self, media, *, allow_gone=False):
        self.require_session(self._session)
        found = [item for item in self._attachments if item.public == media]
        if (self._media_closed or type(media) is not UsbMedia or len(found) != 1 or found[0].attachment is None
                or found[0].gone and not allow_gone):
            raise StaleObservation('this USB operation names another or ended attachment')
        return found[0]

    def _wait(self, predicate, deadline, label):
        def sample():
            value = self._source.read(deadline)
            if value is None:
                return None
            result = predicate(value)
            return result if result else None
        return await_value(deadline, label, sample, interval=0.25, check_after=False)

    def display_observed(self, session):
        self.require_session(session)
        if not self._session_started or self._display_ready:
            raise RuntimeError('the media VT fence is not a fresh setup transition')
        self._display_ready = True

    def attach_usb(self, session, *, deadline):
        self.require_session(session)
        previous = self._attachments[-1] if self._attachments else None
        if (self._media_closed or not self._display_ready or self._attach_pending
                or previous is not None and (not previous.gone or not previous.physical.released)):
            raise RuntimeError('USB replug requires exact emulator and guest/service retirement')
        self._attach_pending = True
        physical = self._devices.attach(self._image, deadline=deadline)
        record = _Attachment(UsbMedia(session.allocation, physical.serial, physical.frontend), physical)
        self._attachments.append(record)
        current = self._wait(lambda value: self._source.usb(value, physical.serial), deadline,
                             'the exact allocated USB medium reaching the current device service')
        attachment = current['drive']['attachment']
        if previous is not None and (attachment['service'] != previous.attachment['service']
                or attachment['hardware'] != previous.attachment['hardware']
                or attachment['arrival'] <= previous.attachment['arrival']):
            raise StaleObservation('the same USB medium did not receive a fresh service arrival after replug')
        record.attachment = dict(attachment)
        self._attach_pending = False
        return record.public

    def unplug_usb(self, media, *, deadline):
        record = self._media(media)
        self._devices.detach(record.physical, deadline=deadline)
        self._wait(lambda value: self._source.usb_gone(value, media.serial, record.attachment), deadline,
                   'the allocated USB device, accepted service arrival and stale mount disappearing')
        record.gone = True

    def format_usb(self, media, *, deadline):
        record = self._media(media)
        if record.formatted or len(self._attachments) != 1:
            raise RuntimeError('only the initial blank allocated medium may be formatted once')
        current = self._source.usb(self._source.current(deadline), media.serial)
        if (current is None or current['drive']['attachment'] != record.attachment
                or current['block']['uuid'] or current['block']['filesystem']):
            raise RuntimeError('the initial allocated medium is not the retained blank device')
        record.formatted = True
        def accept(answer):
            if (set(answer) != {'formatted', 'serial', 'attachment'} or answer['formatted'] is not True
                    or type(answer['serial']) is not str or answer['serial'] != media.serial
                    or MediaSource.attachment(answer['attachment'], record.attachment['service']) != record.attachment):
                raise RuntimeError('the disk format did not return its exact owned completion receipt')
        self._owned_tool('format', {'serial': media.serial, 'kernel': current['kernel'],
            'attachment': record.attachment, 'uid': self._account[0], 'gid': self._account[1],
            'seconds': deadline.remaining}, deadline, accept)

    def write_and_read_usb(self, media, *, deadline):
        record = self._media(media)
        value = self._source.current(deadline)
        if not self._source.usb_mounted(value, media.serial, record.attachment):
            raise RuntimeError('the note requires the exact allocated mounted USB filesystem')
        mount = self._source.one([item for item in value['mounts'] if item['target'] == usb_mount()],
                                 'the allocated USB mount')
        answer = self._program(WRITE_NOTE, {'mount': mount}, deadline)
        if (set(answer) != {'identity', 'data'} or answer['data'] != 'arrived'
                or type(answer['identity']) is not list or len(answer['identity']) != 2):
            raise RuntimeError('the mounted USB did not return the actual written note')
        checked = self._source.current(deadline)
        if (not self._source.usb_mounted(checked, media.serial, record.attachment)
                or checked['notes'][usb_mount()] !=
                {'kind': 'file', 'identity': answer['identity'], 'data': 'arrived'}):
            raise AssertionError('the mounted volume did not retain what was written to it')

    def operate_on_usb(self, media, *, deadline):
        """Copy, move, case-only rename, save, compress and extract on the mounted
        stick with File Explorer's and Notepad's own code."""
        record = self._media(media)
        if self._operated:
            raise RuntimeError('the file operations on the stick cannot be replayed')
        value = self._source.current(deadline)
        if not self._source.usb_mounted(value, media.serial, record.attachment):
            raise RuntimeError('the file operations require the exact allocated mounted USB filesystem')
        mount = self._source.one([item for item in value['mounts'] if item['target'] == usb_mount()],
                                 'the allocated USB mount')
        self._operated = True

        def accept(answer):
            done = ('copied', 'moved', 'renamed', 'saved', 'compressed', 'extracted')
            if (set(answer) != {*done, 'move_metadata_kept'}
                    or any(answer[step] is not True for step in done)
                    or type(answer['move_metadata_kept']) is not bool):
                raise RuntimeError('the file operations on the stick returned no exact completion receipt')
            print('removable_file_operations ' + json.dumps(answer), flush=True)
        self._owned_tool('file_operations', {'allocation': self._session.allocation, 'mount': mount,
            'home': self._session.home, 'probe': file_ops_probe.GUEST_PATH,
            'seconds': deadline.remaining}, deadline, accept)

    def explorer(self, session, *, deadline):
        self.require_session(session)
        if not self._display_ready or self._explorer is not None:
            raise RuntimeError('the owned Explorer launch requires its completed setup')
        with operation_scope(deadline, guest=self._guest):
            instance = self._bridge.menu_entry('file explorer', 'file-explorer', True, deadline=deadline)
            self._bridge.require_native(instance, deadline=deadline)
        self._explorer = WindowRef(instance)
        return self._explorer

    def rows(self, media, *, deadline):
        record = self._media(media)
        def resolve(value):
            usb, optical = self._source.usb(value, media.serial), self._source.optical(value)
            if usb is None or usb['volume'] is None or optical is None:
                return None
            if usb['drive']['attachment'] != record.attachment:
                raise StaleObservation('the sidebar subject was replaced before row discovery')
            if usb['drive']['can_power_off'] is not True:
                raise AssertionError('the allocated USB does not exercise actual safe removal')
            return MediaRows(self._source.row(usb['drive'], 'removable.drive'),
                             self._source.row(usb['volume'], 'removable.volume'),
                             self._source.row(optical[0], 'removable.drive'),
                             self._source.row(optical[1], 'removable.volume'))
        return self._wait(resolve, deadline, 'the exact USB, optical and artifact-volume sidebar subjects')

    def create_image(self, session, *, deadline):
        self.require_session(session)
        if self._image_started:
            raise RuntimeError('the fixture image creation cannot be replayed')
        self._image_started = True
        self._owned_tool('create_image', {'allocation': session.allocation, 'directories': self._directories,
            'seconds': deadline.remaining}, deadline, self._accept_image_receipt)
        if not self._source.image_unchanged(self._source.current(deadline)):
            raise RuntimeError('the allocated image changed immediately after its creation')

    def _accept_image_receipt(self, answer):
        if (set(answer) != {'identity', 'digest', 'size', 'content_identity'} or type(answer['identity']) is not list
                or len(answer['identity']) != 2 or any(type(part) is not int or part < 0 for part in answer['identity'])
                or type(answer['content_identity']) is not list or len(answer['content_identity']) != 2
                or any(type(part) is not int or part < 0 for part in answer['content_identity'])
                or type(answer['digest']) is not str or len(answer['digest']) != 64
                or any(char not in '0123456789abcdef' for char in answer['digest'])
                or type(answer['size']) is not int or not 0 < answer['size'] <= 16 * 1024 * 1024):
            raise RuntimeError('the allocated image returned no exact file identity and digest')
        self._image_receipt = answer
        self._source.image_identity = tuple(answer['identity'])
        self._source.image_digest = answer['digest']

    def image_drive(self, session, *, deadline):
        self.require_session(session)
        image = self._wait(self._source.image, deadline, 'the service-bound allocated image drive')
        return self._source.row(image[1], 'removable.drive')

    def admit_image_close(self, session, row, *, deadline):
        """Reserve one exact UI attempt before a press can reach the service."""
        self.require_session(session)
        if self._image_close_attachment is not None:
            raise RuntimeError('the allocated image close cannot be replayed')
        if type(row) is not MediaRow or self._image_receipt is None:
            raise RuntimeError('image close requires its allocated file and exact row')
        current = self._source.current(deadline)
        image = self._source.image(current)
        if (image is None or self._source.row(image[1], 'removable.drive') != row
                or not self._source.matches(MediaEffect.IMAGE_MOUNTED, current)):
            raise StaleObservation('the image close subject is no longer the retained mounted attachment')
        self._image_close_attachment = dict(image[0]['attachment'])

    def _image_gone_after_close(self, value):
        # A same-path successor is never a continuation of our admitted
        # request, even while cleanup is only observing and cannot mutate it.
        for image in value['snapshot']['images']:
            if (image['path'] == self._session.image_path and image['attachment'] is not None
                    and self._image_close_attachment is not None
                    and image['attachment'] != self._image_close_attachment):
                raise StaleObservation('the image attachment changed after close admission')
        return self._source.matches(MediaEffect.IMAGE_GONE, value)

    def effect(self, subject, expected, *, deadline):
        self.require_session(self._session)
        if type(expected) is not MediaEffect:
            raise TypeError('media effects use the finite declared effect type')
        record = None
        if expected in {MediaEffect.USB_MOUNTED, MediaEffect.USB_GONE}:
            record = self._media(subject)
        else:
            self.require_session(subject)
            if self._source.image_identity is None:
                raise RuntimeError('image effects require the actual allocated file receipt')
        owner = self._explorer
        nonce = uuid.uuid4().hex
        reference = ReceiverRef('removable-media', self._session.allocation + ':' + nonce,
                                nonce, 'removable-media-v1', self._token, owner)
        def read(deadline):
            self.require_session(self._session)
            if owner is not None:
                owner.instance.check(self._guest)
            value = self._source.read(deadline)
            matched = self._source.matches(expected, value,
                serial=None if record is None else record.public.serial,
                attachment=None if record is None else record.attachment)
            return None if matched is None else ReceiverObservation(reference, 0, {'matches': matched})
        self._receivers.register(reference, read)
        self._references.append(reference)
        return reference

    def capture_failure(self, error, *, deadline):
        def frame():
            self._guest.hmp(f'screendump {self._guest.work / "removable-failure.ppm"}')

        def inventory():
            inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
            atomic_file.write_text(self._guest.work / 'removable-failure-inventory.json', json.dumps(inventory, indent=2) + '\n')

        def devices():
            if self._source is None:
                raise RuntimeError('media setup has no device source')
            value = self._source.read(deadline)
            if value is None:
                raise RuntimeError('the device source did not provide a complete observation')
            atomic_file.write_text(self._guest.work / 'removable-failure-devices.json', json.dumps(value, indent=2) + '\n')
            try:
                state = read_automount_state(self._guest, value['peer'][0], deadline=deadline)
                state['snapshot_service'] = value['snapshot']['service']
                atomic_file.write_text(self._guest.work / 'removable-failure-automount.json', json.dumps(state, indent=2) + '\n')
            except Exception as diagnostic:
                atomic_file.write_text(self._guest.work / 'removable-failure-automount.json', json.dumps(
                    {'status': 'unavailable', 'reason': str(diagnostic)[:2048]}) + '\n')
                error.add_note('automatic-mount state unavailable: ' + type(diagnostic).__name__)

        def holders():
            if self._session is None:
                raise RuntimeError('media setup has no allocated diagnostic scope')
            value = read_holders(self._guest, self._session.allocation, deadline=deadline)
            atomic_file.write_text(self._guest.work / 'removable-failure-holders.json', json.dumps(value, indent=2) + '\n')

        # Every stage borrows the same original five-second capture deadline.
        # A failure cannot suppress another independently available artifact.
        for name, capture in (('frame', frame), ('inventory', inventory), ('devices', devices), ('holders', holders)):
            try:
                self._token.check()
                deadline.check('before removable-media ' + name + ' failure capture')
                with operation_scope(deadline, guest=self._guest):
                    capture()
            except Exception as diagnostic:
                error.add_note('removable-media ' + name + ' diagnostic unavailable: ' + type(diagnostic).__name__)
                try:
                    atomic_file.write_text(self._guest.work / ('removable-failure-' + name + '.json'), json.dumps(
                        {'status': 'unavailable', 'reason': type(diagnostic).__name__}) + '\n')
                except Exception as artifact_error:
                    error.add_note('removable-media ' + name + ' diagnostic record unavailable: '
                                   + type(artifact_error).__name__)

    def close_media(self, session, *, deadline):
        self.require_session(session)
        if self._media_closed:
            raise RuntimeError('the finite media release already completed')
        if any(not owner.retired for _, owner in self._tool_owners):
            raise RuntimeError('the media tools retain process custody before device release')
        self._devices.close(deadline=deadline)
        self._media_closed = True

    def retire_dependents(self, *, deadline):
        self._token.check()
        owners = [owner for _, owner in reversed(self._tool_owners) if not owner.retired]
        failures = retire_owners(owners, deadline, reserve=1)
        # A still-running formatter must not lose its block underneath it, and
        # QEMU keeps the host backing image until its own exact release/exit.
        if any(not owner.retired for _, owner in self._tool_owners):
            failures.append(RuntimeError('unresolved media tool custody keeps the device allocation'))
        else:
            try:
                self._devices.retire(deadline=deadline)
            except BaseException as error:
                failures.append(error)
        raise_cleanup_failures(failures, note_prefix='another media dependent failed: ')

    def restore_resources(self, *, deadline):
        self._check_not_retired('the media fixture already retired')
        self._token.check()
        failures = []
        native_ended = False
        tools_ended = all(owner.retired for _, owner in self._tool_owners)
        if not tools_ended:
            failures.append(RuntimeError('the media tools retain process custody before file restoration'))
        image_ended = self._image_receipt is None
        with operation_scope(deadline, guest=self._guest):
            try:
                self._bridge.require_native_retired()
                native_ended = True
            except Exception as error:
                failures.append(error)
            # Retire an image only through the service-owned exact attachment.
            # Failed or pending/unbound source observations cannot authorize a
            # broad umount/losetup fallback or removal of its backing file.
            if native_ended and tools_ended and self._image_receipt is not None and self._session_started:
                try:
                    # Keep part of the original cleanup allowance for the
                    # unconditional session stop even if a close never ends.
                    image_deadline = deadline.cap(deadline.remaining / 2, dilate=False)
                    value = self._source.current(image_deadline)
                    if not self._image_gone_after_close(value):
                        image = self._source.image(value)
                        if image is None:
                            raise RuntimeError('the allocated image has unresolved cleanup custody')
                        if self._image_close_attachment is None:
                            # No UI close was admitted. Cleanup may dispatch
                            # the first and only removal, with custody already
                            # retained if its response is lost.
                            attachment = dict(image[0]['attachment'])
                            self._image_close_attachment = attachment
                            answer = self._program(UNMOUNT_IMAGE, {'attachment': attachment,
                                'seconds': image_deadline.remaining}, image_deadline)
                            if answer != {'retired': attachment}:
                                raise RuntimeError('the image retirement reply named another attachment')
                        self._wait(self._image_gone_after_close, image_deadline,
                                   'the original image close releasing its exact loop and mount')
                    image_ended = True
                except Exception as error:
                    failures.append(error)
            try:
                if self._session_started:
                    self._guest.ssh('sudo ' + TRUSTED_CONTROLLER_PATH + ' stop')
                    self._session_started = False
            except Exception as error:
                failures.append(error)
            try:
                if (self._session is not None and native_ended and tools_ended and image_ended
                        and not self._session_started):
                    if self._directories is None:
                        raise RuntimeError('partial media setup has no directory receipt; Guest teardown owns it')
                    answer = self._program(RETIRE, {'allocation': self._session.allocation,
                        'directories': self._directories, 'image': self._image_receipt}, deadline)
                    if answer != {'retired': self._session.allocation}:
                        raise RuntimeError('media file retirement returned another allocation')
            except Exception as error:
                failures.append(error)
            retire_receivers(self._receivers, self._references, failures)
        if not image_ended and not failures:
            failures.append(RuntimeError('the allocated image retains unresolved cleanup custody'))
        raise_cleanup_failures(failures, note_prefix='another owned media retirement failed: ')
        self._retired = True
