"""Private finite USB-media custody at the emulator transport boundary. The retained Popen object is
birth authority (never reusable numeric PID), lost mutation replies leave custody uncertain until
that exact process exits, and queries do not turn a reconnect into a command-ordering fence.
"""
from __future__ import annotations

from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field
from pathlib import Path
import base64
import json
import os
import stat
import uuid

from .operation import Deadline, current_deadline, operation_scope
from .scenario_transport import AccessPurpose, TransportRefused, check_transport


DEVICE_COMMANDS = frozenset({
    "query-commands", "device-list-properties", "query-named-block-nodes", "query-block",
    "qom-list", "qom-get", "blockdev-add", "blockdev-del", "device_add", "device_del",
})
_REQUIRED = DEVICE_COMMANDS - {"query-commands"}
_IMAGE_BYTES = 96 * 1024 * 1024


class DeviceCustodyUncertain(RuntimeError):
    """The image may still belong to an emulator resource."""


@dataclass
class _Command:
    execute: str
    arguments: dict | None
    attempted: bool = False
    acknowledged: bool = False
    wire: str = field(init=False)

    def __post_init__(self):
        self.wire = _payload(self.execute, self.arguments)


@dataclass(eq=False)
class MediaImage:
    """Private retained file, not a caller-supplied pathname."""
    owner: object
    directory: Path
    path: Path
    serial: str
    directory_fd: int | None = None
    descriptor: int | None = None
    identity: tuple[int, int] | None = None
    directory_created: bool = False
    directory_removed: bool = False
    file_removed: bool = False
    retired: bool = False


@dataclass(eq=False)
class UsbAttachment:
    """One registered creation/retirement set for one frontend incarnation."""
    owner: object
    image: MediaImage
    serial: str
    file_node: str
    raw_node: str
    frontend: str
    creates: tuple[_Command, ...]
    deletes: tuple[_Command, ...]
    finished: bool = False
    uncertain: bool = False
    released: bool = False
    retired_parts: set[int] = field(default_factory=set)


@dataclass
class _Permit:
    owner: EmulatorDeviceOwner
    command: _Command
    payload: str
    deadline: Deadline
    cleanup: bool
    active: bool = True
    consumed: bool = False


_PERMIT: ContextVar[_Permit | None] = ContextVar("emulator_device_permit", default=None)


def _payload(execute, arguments):
    return json.dumps([execute, arguments], sort_keys=True, separators=(",", ":"), allow_nan=False)


def consume_device_permit(guest, execute, arguments, *, batched=False):
    """Called only by Guest's transport check, immediately before dispatch."""
    permit = _PERMIT.get()
    if (batched or permit is None or not permit.active or permit.consumed
            or permit.owner.guest is not guest
            or permit.payload != _payload(execute, arguments)
            or current_deadline() is None
            or current_deadline().expires > permit.deadline.expires
            or current_deadline().clock is not permit.deadline.clock):
        raise TransportRefused("the emulator command has no exact one-use device permit")
    permit.owner._admit(cleanup=permit.cleanup)
    permit.owner._registered(permit.command)
    permit.deadline.check("emulator device dispatch")
    permit.consumed = True
    # Record uncertainty before the actual transport can partially send bytes.
    permit.command.attempted = True


class EmulatorDeviceOwner:
    """Finite runner-owned USB fixture; no public arbitrary QMP arguments API."""

    def __init__(self, guest, ledger):
        self.guest = guest
        self.ledger = ledger
        self.case = getattr(guest, "_scenario_transport_case", None)
        self.process = guest.process
        self.incarnation = guest._qemu_incarnation
        self.session = guest.qmp_session
        self.token = guest.observation_authority.capture()
        self.images: list[MediaImage] = []
        self.attachments: list[UsbAttachment] = []
        self.capable = False
        self._admit()
        # This happens before any fixture file or emulator mutation. The Guest
        # retains uncertain files through case failure and its final teardown.
        owners = getattr(guest, "_emulator_device_owners", None)
        if owners is None:
            owners = []
            guest._emulator_device_owners = owners
        owners.append(self)

    def _owner_access(self):
        """Validate retained ownership without authorizing a device command."""
        # The ledger owns cross-case refusal accounting even when the caller
        # catches the later capability error. Check it before our local case.
        self.ledger._admit()
        if (self.case is None or not self.case.active
                or getattr(self.guest, "_scenario_transport_case", None) is not self.case
                or self.case.ledger is not self.ledger):
            raise TransportRefused("emulator custody belongs to another or ended case")
        self.token.check()
        purpose = check_transport(self.guest)
        if (self.process is None or self.guest.process is not self.process
                or self.guest._qemu_incarnation != self.incarnation
                or self.guest.qmp_session is not self.session
                or self.process.poll() is not None):
            raise TransportRefused("the retained emulator birth is no longer current and live")
        return purpose

    def _admit(self, *, cleanup=False):
        purpose = self._owner_access()
        if cleanup:
            if purpose is not AccessPurpose.CLEANUP:
                raise TransportRefused("device retirement needs the runner cleanup grant")
        elif purpose not in {AccessPurpose.FIXTURE, AccessPurpose.EXPERIMENT}:
            raise TransportRefused("device creation needs its finite fixture or experiment")

    def _admit_observation(self):
        """Admit local read-only witnesses, never QMP permits or mutations."""
        if self._owner_access() not in {
                AccessPurpose.OBSERVATION, AccessPurpose.FIXTURE, AccessPurpose.EXPERIMENT}:
            raise TransportRefused("device observation needs its declared observation or fixture")

    @contextmanager
    def _permit(self, command, deadline, *, cleanup):
        self._admit(cleanup=cleanup)
        self._registered(command)
        if command.attempted:
            raise DeviceCustodyUncertain("an emulator command permit cannot be recreated after dispatch")
        deadline.check("emulator device permit")
        permit = _Permit(self, command, _payload(command.execute, command.arguments), deadline, cleanup)
        reset = _PERMIT.set(permit)
        try:
            yield permit
        finally:
            permit.active = False
            _PERMIT.reset(reset)

    def _registered(self, command):
        if type(command) is not _Command or command.wire != _payload(command.execute, command.arguments):
            raise TransportRefused("the registered emulator command was replaced")
        for allocation in self.attachments:
            if any(item is command for item in allocation.creates):
                index = next(index for index, item in enumerate(allocation.creates) if item is command)
                if allocation.finished or not all(item.acknowledged for item in allocation.creates[:index]):
                    raise TransportRefused("emulator creation is outside its registered admission")
                return
            if any(item is command for item in allocation.deletes):
                index = next(index for index, item in enumerate(allocation.deletes) if item is command)
                if not allocation.finished or any(prior not in allocation.retired_parts for prior in range(index)):
                    raise TransportRefused("emulator retirement is outside its registered dependency order")
                return
        allowed = (
            command.execute in {"query-commands", "query-named-block-nodes", "query-block"} and command.arguments is None
            or command.execute == "device-list-properties" and command.arguments == {"typename": "usb-storage"}
            or command.execute == "qom-list" and command.arguments == {"path": "/machine/peripheral"}
            or command.execute == "qom-get" and any(
                command.arguments == {"path": "/machine/peripheral/" + item.frontend, "property": "serial"}
                for item in self.attachments)
        )
        if not allowed:
            raise TransportRefused("the emulator command has no finite registered obligation")

    def _exchange(self, command, deadline, *, cleanup=False):
        if command.attempted:
            raise DeviceCustodyUncertain("an emulator mutation cannot be replayed")
        with operation_scope(deadline, guest=self.guest) as bound:
            with self._permit(command, bound, cleanup=cleanup) as permit:
                answer = self.guest.qmp(command.execute, command.arguments)
                if not permit.consumed:
                    raise TransportRefused("the emulator endpoint bypassed its actual permit check")
                if (type(answer) is not dict or "error" in answer or "return" not in answer):
                    failure = DeviceCustodyUncertain("the emulator did not confirm its exact command")
                    failure.add_note("QMP command: " + command.execute)
                    detail = answer.get("error") if type(answer) is dict else None
                    if type(detail) is dict:
                        for key, limit in (("class", 128), ("desc", 512)):
                            value = detail.get(key)
                            if type(value) is str:
                                encoded = value.encode("utf-8", errors="backslashreplace")
                                excerpt = encoded[:limit].decode("utf-8", errors="ignore")
                                suffix = " [truncated]" if len(encoded) > limit else ""
                                failure.add_note("QMP " + key + ": "
                                                 + json.dumps(excerpt, ensure_ascii=True) + suffix)
                    raise failure
                if command.execute in {"blockdev-add", "blockdev-del", "device_add", "device_del"} and answer["return"] != {}:
                    raise DeviceCustodyUncertain("the emulator mutation returned an unexpected result")
                command.acknowledged = True
                return answer["return"]

    def _query(self, execute, arguments, deadline, *, cleanup=False):
        return self._exchange(_Command(execute, arguments), deadline, cleanup=cleanup)

    def _capabilities(self, deadline):
        if self.capable:
            return
        commands = self._query("query-commands", None, deadline)
        if (type(commands) is not list or len(commands) > 4096
                or any(type(item) is not dict or type(item.get("name")) is not str for item in commands)):
            raise DeviceCustodyUncertain("QMP command capabilities are incomplete")
        names = [item["name"] for item in commands]
        if len(set(names)) != len(names) or not _REQUIRED.issubset(names):
            raise DeviceCustodyUncertain("QMP lacks the finite removable-device command contract")
        properties = self._query("device-list-properties", {"typename": "usb-storage"}, deadline)
        if (type(properties) is not list or len(properties) > 4096
                or any(type(item) is not dict or type(item.get("name")) is not str
                       or type(item.get("type")) is not str for item in properties)):
            raise DeviceCustodyUncertain("USB storage properties are incomplete")
        indexed = {item["name"]: item["type"] for item in properties}
        if len(indexed) != len(properties) or any(indexed.get(name) != "str" for name in ("serial", "drive")):
            raise DeviceCustodyUncertain("this emulator cannot bind USB storage to an exact serial and drive")
        self.capable = True

    def allocate_image(self, *, deadline):
        self._admit()
        deadline.check("removable image allocation")
        identity = uuid.uuid4().hex[:17]
        directory = self.guest.work / ("owned-media-" + identity)
        # USB storage serial sets the SCSI disk's default device_id, which newer QEMU (Fedora 44)
        # caps at 20 chars. "sd-" plus 17 hex chars (68 random bits) fills that limit and matches
        # guest ownership validators; exclusive mkdir refuses repeats.
        image = MediaImage(self, directory, directory / "disk.raw", "sd-" + identity)
        self.images.append(image)
        directory.mkdir(mode=0o700)
        image.directory_created = True
        image.directory_fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        image.descriptor = os.open("disk.raw", os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                                   0o600, dir_fd=image.directory_fd)
        value = os.fstat(image.descriptor)
        image.identity = (value.st_dev, value.st_ino)
        os.ftruncate(image.descriptor, _IMAGE_BYTES)
        deadline.check("removable image allocation")
        return image

    def _image(self, image, *, require_size=True):
        if (type(image) is not MediaImage or image.owner is not self
                or image not in self.images or image.retired or image.descriptor is None
                or image.directory_fd is None or image.identity is None):
            raise DeviceCustodyUncertain("the fixture image has no retained ownership")
        directory = image.directory.stat(follow_symlinks=False)
        held_directory = os.fstat(image.directory_fd)
        value = os.stat("disk.raw", dir_fd=image.directory_fd, follow_symlinks=False)
        held = os.fstat(image.descriptor)
        if (not stat.S_ISDIR(directory.st_mode)
                or (directory.st_dev, directory.st_ino) != (held_directory.st_dev, held_directory.st_ino)
                or not stat.S_ISREG(value.st_mode)
                or (value.st_dev, value.st_ino) != image.identity
                or (held.st_dev, held.st_ino) != image.identity
                or require_size and value.st_size != _IMAGE_BYTES):
            raise DeviceCustodyUncertain("the retained fixture image or directory was replaced")

    def attach(self, image, *, deadline):
        self._admit()
        self._image(image)
        if any(item.image is image and not item.released for item in self.attachments):
            raise DeviceCustodyUncertain("the image still belongs to an earlier attachment")
        # QEMU block node names allow 31 bytes. Keep all UUID bytes in a
        # 26-character base32 suffix; the namespace prefix makes 29 bytes.
        identity = base64.b32encode(uuid.uuid4().bytes).decode("ascii").rstrip("=").lower()
        file_node, raw_node, frontend = (prefix + identity for prefix in ("mf-", "mr-", "mu-"))
        # A replug is the same physical medium. Only transport object names
        # change; the consumer separately observes disappearance and the new
        # service arrival before treating the reappearance as usable.
        serial = image.serial
        creates = (
            _Command("blockdev-add", {"driver": "file", "node-name": file_node, "filename": str(image.path)}),
            _Command("blockdev-add", {"driver": "raw", "node-name": raw_node, "file": file_node}),
            _Command("device_add", {"driver": "usb-storage", "id": frontend, "drive": raw_node, "serial": serial}),
        )
        deletes = (_Command("device_del", {"id": frontend}),
                   _Command("blockdev-del", {"node-name": raw_node}),
                   _Command("blockdev-del", {"node-name": file_node}))
        allocation = UsbAttachment(self, image, serial, file_node, raw_node, frontend, creates, deletes)
        self.attachments.append(allocation)
        # All node/frontend names and their retirement obligations exist before
        # capability discovery, and especially before the first creation bytes.
        try:
            self._capabilities(deadline)
            if self._frontend(allocation, deadline) or self._nodes(allocation, deadline):
                raise DeviceCustodyUncertain("allocated emulator resource names already exist")
            for command in creates:
                self._image(image)
                if self._exchange(command, deadline) != {}:
                    raise DeviceCustodyUncertain("emulator creation returned an unexpected result")
            if not self._frontend(allocation, deadline) or self._nodes(allocation, deadline) != {file_node, raw_node}:
                raise DeviceCustodyUncertain("the emulator did not publish every exact owned resource")
            return allocation
        except BaseException:
            allocation.uncertain = any(item.attempted and not item.acknowledged for item in creates)
            raise
        finally:
            allocation.finished = True

    def _frontend(self, allocation, deadline, *, cleanup=False):
        entries = self._query("qom-list", {"path": "/machine/peripheral"}, deadline, cleanup=cleanup)
        if (type(entries) is not list or len(entries) > 4096
                or any(type(item) is not dict or type(item.get("name")) is not str
                       or type(item.get("type")) is not str for item in entries)):
            raise DeviceCustodyUncertain("emulator peripheral observation is incomplete")
        names = [item["name"] for item in entries]
        if len(set(names)) != len(names):
            raise DeviceCustodyUncertain("emulator peripheral identity is ambiguous")
        found = [item for item in entries if item["name"] == allocation.frontend]
        if not found:
            return False
        if found[0]["type"] != "child<usb-storage>":
            raise DeviceCustodyUncertain("the allocated frontend has another device type")
        serial = self._query("qom-get", {"path": "/machine/peripheral/" + allocation.frontend,
                                        "property": "serial"}, deadline, cleanup=cleanup)
        if serial != allocation.serial:
            raise DeviceCustodyUncertain("the allocated frontend belongs to another USB serial")
        # A realized usb-storage transfers its drive to a SCSI child and
        # exposes an empty container drive property. Query the actual qdev to
        # block-node relation, retaining the exact canonical frontend scope.
        path = "/machine/peripheral/" + allocation.frontend
        bindings = []
        for item in self._blocks(deadline, cleanup=cleanup):
            if "qdev" not in item:
                continue  # A standalone backend, or one whose device is unparented.
            qdev = item["qdev"]
            if type(qdev) is not str or len(qdev) > 4096:
                raise DeviceCustodyUncertain("emulator frontend block observation is incomplete")
            if qdev != path and not qdev.startswith(path + "/"):
                continue
            if (any(part in {"", ".", ".."} for part in qdev.split("/")[1:])
                    or any(ord(character) < 32 or ord(character) == 127 for character in qdev)):
                raise DeviceCustodyUncertain("emulator frontend block path is not canonical")
            bindings.append(item)
        if len(bindings) != 1:
            raise DeviceCustodyUncertain("the allocated frontend has no unique block binding")
        inserted = bindings[0].get("inserted")
        if (type(inserted) is not dict or inserted.get("node-name") != allocation.raw_node
                or inserted.get("drv") != "raw" or inserted.get("file") != str(allocation.image.path)):
            raise DeviceCustodyUncertain("the allocated frontend uses another block backend")
        return True

    def _blocks(self, deadline, *, cleanup=False):
        blocks = self._query("query-block", None, deadline, cleanup=cleanup)
        if (type(blocks) is not list or len(blocks) > 4096
                or any(type(item) is not dict for item in blocks)):
            raise DeviceCustodyUncertain("emulator frontend block observation is incomplete")
        return blocks

    def _backend_inserted(self, allocation, deadline, *, cleanup=False):
        return any(type(item.get("inserted")) is dict
                   and item["inserted"].get("node-name") == allocation.raw_node
                   for item in self._blocks(deadline, cleanup=cleanup))

    def _standing(self, allocation, index, deadline, *, cleanup, deleting):
        """Whether the resource behind one registered deletion still exists."""
        if index == 0:
            if self._frontend(allocation, deadline, cleanup=cleanup):
                return True
            # Deleted frontends leave the peripheral container immediately, but QEMU finalizes the
            # device and its anonymous raw-node backend only after ~60 ms on an idle host. Earlier
            # node deletion fails as in-use and refused mutations cannot be replayed here, so treat
            # the frontend as standing until its backend clears.
            return deleting and self._backend_inserted(allocation, deadline, cleanup=cleanup)
        name = allocation.raw_node if index == 1 else allocation.file_node
        return name in self._nodes(allocation, deadline, cleanup=cleanup)

    def _nodes(self, allocation, deadline, *, cleanup=False):
        values = self._query("query-named-block-nodes", None, deadline, cleanup=cleanup)
        if (type(values) is not list or len(values) > 4096
                or any(type(item) is not dict or type(item.get("node-name")) is not str for item in values)):
            raise DeviceCustodyUncertain("emulator block observation is incomplete")
        names = [item["node-name"] for item in values]
        if len(set(names)) != len(names):
            raise DeviceCustodyUncertain("emulator block identity is ambiguous")
        expected = {allocation.file_node: "file", allocation.raw_node: "raw"}
        found = set()
        for item in values:
            name = item["node-name"]
            if name in expected:
                if item.get("drv") != expected[name] or item.get("file") != str(allocation.image.path):
                    raise DeviceCustodyUncertain("an allocated block node has another backing image")
                found.add(name)
        return found

    def detach(self, allocation, *, deadline):
        """A declared unplug experiment uses the same finite retirement path."""
        self._admit()
        self._retire_attachment(allocation, deadline, cleanup=False)

    def _retire_attachment(self, allocation, deadline, *, cleanup):
        if (type(allocation) is not UsbAttachment or allocation.owner is not self
                or allocation not in self.attachments or not allocation.finished):
            raise DeviceCustodyUncertain("the attachment has no completed creation admission")
        if allocation.released:
            return
        self._image(allocation.image)
        for index, command in enumerate(allocation.deletes):
            creation = allocation.creates[2 - index]
            if not creation.attempted:
                allocation.retired_parts.add(index)
                continue
            if index in allocation.retired_parts:
                continue
            present = self._standing(allocation, index, deadline, cleanup=cleanup,
                                     deleting=command.attempted)
            if not command.attempted:
                if not present:
                    # Missing objects without our acknowledged deletion are
                    # unexplained; especially after reconnect, absence is no
                    # proof that an earlier create cannot still take effect.
                    raise DeviceCustodyUncertain("the owned resource vanished without a retirement receipt")
                try:
                    if self._exchange(command, deadline, cleanup=cleanup) != {}:
                        raise DeviceCustodyUncertain("emulator retirement returned an unexpected result")
                except BaseException:
                    allocation.uncertain = True
                    raise
            if not command.acknowledged:
                raise DeviceCustodyUncertain("an unconfirmed retirement cannot be replayed")
            while present:
                deadline.check("emulator resource retirement")
                present = self._standing(allocation, index, deadline, cleanup=cleanup, deleting=True)
                if present:
                    deadline.clock.sleep(min(0.25, deadline.remaining))
            allocation.retired_parts.add(index)
        if allocation.uncertain:
            raise DeviceCustodyUncertain("lost emulator replies retain custody until the emulator exits")
        allocation.released = True

    def retire(self, *, deadline):
        """Attempt every allocation independently within one supplied budget."""
        self._retire_allocations(deadline, cleanup=True)

    def close(self, *, deadline):
        """Complete this finite fixture's release before its case succeeds. Uses ordinary fixture
        admission and the same single-use commands as failed-case cleanup, without acquiring the
        runner's CLEANUP grant.
        """
        self._retire_allocations(deadline, cleanup=False)

    def _retire_allocations(self, deadline, *, cleanup):
        self._admit(cleanup=cleanup)
        errors = []
        for allocation in self.attachments:
            if allocation.released:
                continue
            try:
                self._admit(cleanup=cleanup)
                self._retire_attachment(allocation, deadline, cleanup=cleanup)
            except BaseException as error:
                errors.append(error)
        for image in self.images:
            if image.retired or any(item.image is image and not item.released for item in self.attachments):
                continue
            try:
                deadline.check("owned emulator image retirement")
                self._retire_image(image)
            except BaseException as error:
                errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]

    def _retire_image(self, image):
        if image.retired:
            return
        if not image.directory_created:
            # mkdir failed before any path became ours; never remove that path.
            image.retired = True
            return
        if image.directory_fd is None:
            raise DeviceCustodyUncertain("the allocated directory was not pinned before setup failed")
        if image.directory_removed:
            self._close_image_descriptors(image)
            image.retired = True
            return
        directory = image.directory.stat(follow_symlinks=False)
        held_directory = os.fstat(image.directory_fd)
        if (not stat.S_ISDIR(directory.st_mode)
                or (directory.st_dev, directory.st_ino) != (held_directory.st_dev, held_directory.st_ino)):
            raise DeviceCustodyUncertain("the allocated emulator directory was replaced")
        if image.descriptor is None:
            # No file descriptor means no owned inode may be unlinked. rmdir
            # can remove only our pinned, still-empty allocation directory.
            os.rmdir(image.directory)
            image.directory_removed = True
            self._close_image_descriptors(image)
            image.retired = True
            return
        if not image.file_removed:
            self._image(image, require_size=False)
            os.unlink("disk.raw", dir_fd=image.directory_fd)
            image.file_removed = True
        os.rmdir(image.directory)
        image.directory_removed = True
        self._close_image_descriptors(image)
        image.retired = True

    @staticmethod
    def _close_image_descriptors(image):
        errors = []
        for name in ("descriptor", "directory_fd"):
            descriptor = getattr(image, name)
            setattr(image, name, None)
            if descriptor is not None:
                try:
                    os.close(descriptor)
                except OSError as error:
                    errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]

    @property
    def has_custody(self):
        return any(not image.retired for image in self.images)

    def after_emulator_exit(self):
        """Guest final teardown: file custody only, with no remaining QMP right."""
        if self.process is None or self.process.poll() is None:
            raise DeviceCustodyUncertain("owned images remain held by the retained live emulator")
        errors = []
        for image in self.images:
            if image.retired:
                continue
            try:
                self._retire_image(image)
            except BaseException as error:
                errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]
