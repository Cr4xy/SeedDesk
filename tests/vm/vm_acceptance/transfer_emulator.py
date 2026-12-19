"""Owned readonly QEMU usb-mtp dataset and single-use physical attach/unplug. No block backend
exists for usb-mtp; its directory stays pinned until QEMU exits because QOM unparenting alone does
not prove deferred MTP handles ended.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
import os
import stat
import uuid

from .emulator_devices import DeviceCustodyUncertain, EmulatorDeviceOwner, _Command
from .scenario_transport import TransportRefused
from .scheduling import DelayLane, sleep_for


# Original fixture bytes are held independently of both the exported directory
# and native/FUSE enumeration. This tree is small enough to compare every byte.
PAYLOADS = (
    ("sample.bin", bytes(range(256)) * 16),
    ("DCIM/photo.bin", b"SeedDesk synthetic MTP photograph\n" + bytes(range(255, -1, -1))),
)


def _directory_entries(descriptor):
    # Retain inode custody, but give every observation its own iterator.
    # A description opened before creating entries can retain stale Btrfs
    # enumeration state; dup would share it. Open dot on the held inode.
    iterator = os.open(".", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
    try:
        return set(os.listdir(iterator))
    finally:
        os.close(iterator)


@dataclass(eq=False)
class Dataset:
    owner: object
    path: Path
    serial: str
    directories: dict[str, int] = field(default_factory=dict)
    files: dict[str, int] = field(default_factory=dict)
    created: bool = False
    retired: bool = False


@dataclass(eq=False)
class MtpAttachment:
    owner: object
    dataset: Dataset
    frontend: str
    creates: tuple[_Command, ...]
    deletes: tuple[_Command, ...]
    finished: bool = False
    released: bool = False


class TransferDeviceOwner(EmulatorDeviceOwner):
    """Finite MTP specialization; ordinary callers receive no QMP surface."""

    def __init__(self, guest, ledger):
        super().__init__(guest, ledger)
        self.datasets: list[Dataset] = []

    def allocate(self, *, deadline):
        self._admit()
        deadline.check("MTP dataset allocation")
        nonce = uuid.uuid4().hex
        dataset = Dataset(self, self.guest.work / ("owned-transfer-" + nonce), "st-" + nonce)
        self.datasets.append(dataset)
        dataset.path.mkdir(mode=0o700)
        dataset.created = True
        dataset.directories[""] = os.open(dataset.path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        root = dataset.directories[""]
        os.mkdir("DCIM", mode=0o700, dir_fd=root)
        dataset.directories["DCIM"] = os.open("DCIM", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                                              dir_fd=root)
        for path, content in PAYLOADS:
            parent, _, name = path.rpartition("/")
            descriptor = os.open(name, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                                 0o600, dir_fd=dataset.directories[parent])
            dataset.files[path] = descriptor
            view = memoryview(content)
            while view:
                deadline.check("MTP dataset writing")
                written = os.write(descriptor, view)
                if written <= 0:
                    raise OSError("MTP dataset write made no progress")
                view = view[written:]
        self.verify_source(dataset, deadline=deadline)
        return dataset

    def _dataset(self, dataset):
        if (type(dataset) is not Dataset or dataset.owner is not self
                or dataset not in self.datasets or dataset.retired or "" not in dataset.directories):
            raise DeviceCustodyUncertain("the MTP dataset has no retained ownership")
        root = dataset.path.stat(follow_symlinks=False)
        held = os.fstat(dataset.directories[""])
        if not stat.S_ISDIR(root.st_mode) or (root.st_dev, root.st_ino) != (held.st_dev, held.st_ino):
            raise DeviceCustodyUncertain("the MTP dataset root was replaced")
        for path, descriptor in dataset.directories.items():
            if not path:
                continue
            parent, _, name = path.rpartition("/")
            value = os.stat(name, dir_fd=dataset.directories[parent], follow_symlinks=False)
            held = os.fstat(descriptor)
            if not stat.S_ISDIR(value.st_mode) or (value.st_dev, value.st_ino) != (held.st_dev, held.st_ino):
                raise DeviceCustodyUncertain("an MTP dataset directory was replaced")
        for path, descriptor in dataset.files.items():
            parent, _, name = path.rpartition("/")
            value = os.stat(name, dir_fd=dataset.directories[parent], follow_symlinks=False)
            held = os.fstat(descriptor)
            if not stat.S_ISREG(value.st_mode) or (value.st_dev, value.st_ino) != (held.st_dev, held.st_ino):
                raise DeviceCustodyUncertain("an MTP dataset file was replaced")

    def verify_source(self, dataset, *, deadline):
        self._admit_observation()
        self._dataset(dataset)
        if set(dataset.files) != {path for path, _ in PAYLOADS} or set(dataset.directories) != {"", "DCIM"}:
            raise AssertionError("the MTP source manifest is incomplete")
        for parent, descriptor in dataset.directories.items():
            deadline.check("MTP source directory verification")
            expected = {path.rpartition("/")[2] for path in (*dataset.files, *dataset.directories)
                        if path and path.rpartition("/")[0] == parent}
            observed = _directory_entries(descriptor)
            if observed != expected:
                extra = sorted(observed - expected)
                raise AssertionError("the MTP source acquired or lost an entry: "
                    f"directory={parent or '.'!r}, missing={sorted(expected - observed)!r}, "
                    f"extra={extra[:8]!r}, extra_count={len(extra)}")
        for path, expected in PAYLOADS:
            deadline.check("MTP source byte verification")
            descriptor = dataset.files[path]
            if os.fstat(descriptor).st_size != len(expected) or os.pread(descriptor, len(expected) + 1, 0) != expected:
                raise AssertionError("the MTP source bytes changed")

    def _registered(self, command):
        from .emulator_devices import _payload
        if type(command) is not _Command or command.wire != _payload(command.execute, command.arguments):
            raise TransportRefused("the registered MTP command was replaced")
        for allocation in self.attachments:
            if command is allocation.creates[0]:
                if allocation.finished:
                    raise TransportRefused("MTP creation already ended")
                return
            if command is allocation.deletes[0]:
                if not allocation.finished or not allocation.creates[0].acknowledged:
                    raise TransportRefused("MTP retirement has no acknowledged creation")
                return
        allowed = (
            command.execute == "query-commands" and command.arguments is None
            or command.execute == "device-list-properties" and command.arguments == {"typename": "usb-mtp"}
            or command.execute == "qom-list" and command.arguments == {"path": "/machine/peripheral"}
            or command.execute == "qom-get" and any(
                command.arguments == {"path": "/machine/peripheral/" + item.frontend, "property": prop}
                for item in self.attachments for prop in ("serial", "rootdir", "readonly"))
        )
        if not allowed:
            raise TransportRefused("the command has no finite MTP obligation")

    def _capabilities(self, deadline):
        if self.capable:
            return
        commands = self._query("query-commands", None, deadline)
        names = self._names(commands, "QMP command")
        if not {"device-list-properties", "qom-list", "qom-get", "device_add", "device_del"}.issubset(names):
            raise DeviceCustodyUncertain("QMP lacks the finite MTP contract")
        properties = self._query("device-list-properties", {"typename": "usb-mtp"}, deadline)
        self._names(properties, "MTP property")
        indexed = {item["name"]: item.get("type") for item in properties}
        if any(indexed.get(name) != kind for name, kind in
               (("serial", "str"), ("rootdir", "str"), ("readonly", "bool"))):
            raise DeviceCustodyUncertain("QEMU cannot bind a readonly MTP directory and serial")
        self.capable = True

    @staticmethod
    def _names(values, kind):
        if (type(values) is not list or len(values) > 4096
                or any(type(item) is not dict or type(item.get("name")) is not str for item in values)):
            raise DeviceCustodyUncertain(kind + " observation is incomplete")
        names = [item["name"] for item in values]
        if len(set(names)) != len(names):
            raise DeviceCustodyUncertain(kind + " observation is ambiguous")
        return set(names)

    def _frontend(self, allocation, deadline, *, cleanup=False):
        entries = self._query("qom-list", {"path": "/machine/peripheral"}, deadline, cleanup=cleanup)
        self._names(entries, "MTP frontend")
        found = [item for item in entries if item["name"] == allocation.frontend]
        if not found:
            return False
        if found[0].get("type") != "child<usb-mtp>":
            raise DeviceCustodyUncertain("the allocated MTP frontend has another type")
        for name, expected in (("serial", allocation.dataset.serial),
                               ("rootdir", str(allocation.dataset.path)), ("readonly", True)):
            value = self._query("qom-get", {"path": "/machine/peripheral/" + allocation.frontend,
                                          "property": name}, deadline, cleanup=cleanup)
            if type(value) is not type(expected) or value != expected:
                raise DeviceCustodyUncertain("the MTP frontend has another serial, source or capability")
        return True

    def attach(self, dataset, *, deadline):
        self._admit()
        self.verify_source(dataset, deadline=deadline)
        if any(item.dataset is dataset and not item.released for item in self.attachments):
            raise DeviceCustodyUncertain("the dataset still belongs to an earlier MTP attachment")
        frontend = "mt-" + uuid.uuid4().hex
        create = _Command("device_add", {"driver": "usb-mtp", "id": frontend,
                           "rootdir": str(dataset.path), "serial": dataset.serial, "readonly": True})
        allocation = MtpAttachment(self, dataset, frontend, (create,), (_Command("device_del", {"id": frontend}),))
        self.attachments.append(allocation)
        try:
            self._capabilities(deadline)
            if self._frontend(allocation, deadline):
                raise DeviceCustodyUncertain("the allocated MTP frontend already exists")
            self._exchange(create, deadline)
            while not self._frontend(allocation, deadline):
                deadline.check("MTP frontend publication")
                sleep_for(.25, lane=DelayLane.OBSERVATION, deadline=deadline)
            return allocation
        finally:
            allocation.finished = True

    def detach(self, allocation, *, deadline):
        self._admit()
        self._retire_attachment(allocation, deadline, cleanup=False)

    def _retire_attachment(self, allocation, deadline, *, cleanup):
        if (type(allocation) is not MtpAttachment or allocation.owner is not self
                or allocation not in self.attachments or not allocation.finished):
            raise DeviceCustodyUncertain("the MTP attachment has no retained admission")
        if allocation.released:
            return
        create, delete = allocation.creates[0], allocation.deletes[0]
        if not create.attempted:
            allocation.released = True
            return
        if not create.acknowledged:
            raise DeviceCustodyUncertain("an unconfirmed MTP creation retains its dataset until QEMU exits")
        self._dataset(allocation.dataset)
        if not delete.attempted:
            if not self._frontend(allocation, deadline, cleanup=cleanup):
                raise DeviceCustodyUncertain("the MTP frontend disappeared without its retirement receipt")
            self._exchange(delete, deadline, cleanup=cleanup)
        if not delete.acknowledged:
            raise DeviceCustodyUncertain("an unconfirmed MTP deletion cannot be replayed")
        while self._frontend(allocation, deadline, cleanup=cleanup):
            deadline.check("MTP frontend retirement")
            sleep_for(.25, lane=DelayLane.OBSERVATION, deadline=deadline)
        allocation.released = True

    def _retire_allocations(self, deadline, *, cleanup):
        self._admit(cleanup=cleanup)
        errors = []
        for allocation in self.attachments:
            try:
                self._retire_attachment(allocation, deadline, cleanup=cleanup)
            except BaseException as error:
                errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]

    @property
    def has_custody(self):
        return any(not dataset.retired for dataset in self.datasets)

    def after_emulator_exit(self):
        if self.process is None or self.process.poll() is None:
            raise DeviceCustodyUncertain("the MTP dataset remains held by its retained emulator")
        errors = []
        for dataset in self.datasets:
            if dataset.retired:
                continue
            try:
                if not dataset.created:
                    dataset.retired = True
                    continue
                self._dataset(dataset)
                # Check the complete finite directory set before unlinking any
                # owned entry. Foreign entries never authorize recursive removal.
                for parent, descriptor in dataset.directories.items():
                    expected = {path.rpartition("/")[2] for path in (*dataset.files, *dataset.directories)
                                if path and path.rpartition("/")[0] == parent}
                    observed = _directory_entries(descriptor)
                    if observed != expected:
                        extra = sorted(observed - expected)
                        raise DeviceCustodyUncertain("unowned or missing entries in the MTP dataset: "
                            f"directory={parent or '.'!r}, missing={sorted(expected - observed)!r}, "
                            f"extra={extra[:8]!r}, extra_count={len(extra)}")
                for path in tuple(dataset.files):
                    parent, _, name = path.rpartition("/")
                    os.unlink(name, dir_fd=dataset.directories[parent])
                    os.close(dataset.files.pop(path))
                for path in sorted(dataset.directories, key=len, reverse=True):
                    if path:
                        parent, _, name = path.rpartition("/")
                        os.rmdir(name, dir_fd=dataset.directories[parent])
                    else:
                        os.rmdir(dataset.path)
                    os.close(dataset.directories.pop(path))
                dataset.retired = True
            except BaseException as error:
                errors.append(error)
        if errors:
            for error in errors[1:]:
                errors[0].add_note(str(error))
            raise errors[0]
