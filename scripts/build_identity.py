#!/usr/bin/env python3
"""
Stamp/read `.seeddesk_build_id` (and `.seeddesk_shared_build_id` for shared-crate apps, ignored by
install/launch) via ELF section headers and atomic rename/hard-link reuse, keeping layout synced
with Rust readers (`src/build_identity.rs`, `seeddesk_app_commons::widget`,
`src/bin/seeddesk-app-catalog.rs`).
Also zlib-compresses debug info post-link (Rust backtraces read zlib, not zstd) without recompiling
on identity-only changes.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import mmap
import json
import os
import re
import stat
import struct
import subprocess
import sys
import threading
from pathlib import Path
# scripts/atomic_file.py, also under `python3 -I`, which leaves this directory off the path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import atomic_file  # noqa: E402

MARKER = b"SEEDDESK_BUILD_ID_SLOT_V1".ljust(32, b"\0")
MARKER_BYTES = len(MARKER)
#: Room for the identity after the marker, NUL-padded; an empty field is an
#: unstamped executable. `MAX_BUILD_ID_BYTES` in the readers.
FIELD_BYTES = 128
SLOT_BYTES = MARKER_BYTES + FIELD_BYTES
SECTION_NAME = ".seeddesk_build_id"
#: What every slot of the shared build identity begins with, padded the same
#: way, and the section of its own it lies in (`seeddesk-app-storage`'s
#: `build_identity.rs`).
SHARED_MARKER = b"SEEDDESK_SHARED_BUILD_ID_V1".ljust(32, b"\0")
SHARED_SECTION_NAME = ".seeddesk_shared_build_id"
UNIDENTIFIED_BUILD_ID = "unidentified-build"
#: How an identity is spelled: a commit hash, optionally suffixed `-dirty`
#: or `-fault`, and nothing a shell or a path would read differently.
IDENTITY = re.compile(r"[A-Za-z0-9._-]{1,%d}\Z" % FIELD_BYTES)

ELF_MAGIC = b"\x7fELF"
ELF_CLASS_64 = 2
ELF_DATA_LITTLE = 1
SHT_NOBITS = 8
SHN_UNDEF = 0
SHN_XINDEX = 0xFFFF
SHF_ALLOC = 0x2
SHF_COMPRESSED = 0x800
OBJCOPY = "/usr/bin/objcopy"
STAMP_WORKERS = 8
#: Beside the executables a stamp replaced: the last stamp of each, and what
#: it was made from (`reuse_stamp`). A dot name, so no build's listing of its
#: executables picks it up.
STAMPED_DIRECTORY = ".seeddesk-stamped"


class BuildIdentityError(Exception):
    """A file this script cannot stamp or read, with the reason."""


class NoBuildIdentitySlot(BuildIdentityError):
    """An executable that reserves no slot: not built from a SeedDesk crate.

    A build stamps what it produced, and everything it produced reserves a
    slot. A file without one in a build's output directory is a leftover of
    an earlier build, so `stamp --skip-without-slot` leaves it as it is and
    says so, while every other refusal still fails the build.
    """


def plausible_build_id(candidate: str) -> bool:
    return IDENTITY.match(candidate) is not None


def sections(image: bytes, path: Path) -> list[tuple[bytes, int, int, int, int]]:
    """Every section of an ELF image as (name, kind, flags, offset, size)."""
    if image[:4] != ELF_MAGIC:
        raise BuildIdentityError(f"{path} is not an ELF executable")
    if image[4] != ELF_CLASS_64:
        raise BuildIdentityError(f"{path} is not a 64-bit ELF executable")
    endian = "<" if image[5] == ELF_DATA_LITTLE else ">"
    try:
        (section_offset,) = struct.unpack_from(endian + "Q", image, 0x28)
        entry_size, entry_count, names_index = struct.unpack_from(endian + "HHH", image, 0x3A)
    except struct.error as error:
        raise BuildIdentityError(f"{path} has a truncated ELF header") from error
    if section_offset == 0 or entry_size < 64:
        raise BuildIdentityError(f"{path} has no section headers")

    def header(index: int) -> tuple[int, int, int, int, int, int]:
        try:
            name, kind, flags, _address, offset, size, link = struct.unpack_from(
                endian + "IIQQQQI", image, section_offset + index * entry_size
            )
        except struct.error as error:
            raise BuildIdentityError(f"{path} has truncated section headers") from error
        return name, kind, flags, offset, size, link

    # A file with more sections than the header's field can count keeps the
    # true count, and the true name-table index, in section 0.
    if entry_count == 0:
        entry_count = header(0)[4]
    if names_index == SHN_XINDEX:
        names_index = header(0)[5]
    if entry_count == 0 or names_index == SHN_UNDEF or names_index >= entry_count:
        raise BuildIdentityError(f"{path} has no section name table")
    _name, _kind, _flags, names_offset, names_size, _link = header(names_index)
    names = image[names_offset : names_offset + names_size]
    result = []
    for index in range(entry_count):
        name, kind, flags, offset, size, _link = header(index)
        end = names.find(b"\0", name)
        result.append((names[name:end] if end >= 0 else b"", kind, flags, offset, size))
    return result


def uncompressed_debug_information(image: bytes, path: Path) -> bool:
    """Whether any debug section of `image` holds uncompressed bytes objcopy
    would compress: debug information is never loaded, and a section that is
    stays as it is."""
    return any(
        name.startswith(b".debug_") and kind != SHT_NOBITS and size > 0
        and not flags & (SHF_COMPRESSED | SHF_ALLOC)
        for name, kind, flags, _offset, size in sections(image, path)
    )


def section_slots(image: bytes, path: Path, section: str, marker: bytes) -> list[int]:
    offsets: list[int] = []
    for name, kind, _flags, offset, size in sections(image, path):
        if name != section.encode("ascii"):
            continue
        if kind == SHT_NOBITS:
            raise BuildIdentityError(f"{path}: section {section} holds no file bytes")
        if size == 0 or size % SLOT_BYTES != 0 or offset + size > len(image):
            raise BuildIdentityError(
                f"{path}: section {section} is {size} bytes, not a whole number of "
                f"{SLOT_BYTES}-byte slots inside the file"
            )
        for slot in range(offset, offset + size, SLOT_BYTES):
            if image[slot : slot + MARKER_BYTES] != marker:
                raise BuildIdentityError(
                    f"{path}: a slot in section {section} does not begin with the marker; "
                    "the executable was built from a different slot layout than this script stamps"
                )
            offsets.append(slot)
    return offsets


def slot_offsets(image: bytes, path: Path) -> list[int]:
    offsets = section_slots(image, path, SECTION_NAME, MARKER)
    if not offsets:
        raise NoBuildIdentitySlot(
            f"{path} has no build identity slot: it was not built from a SeedDesk crate that "
            f"reserves one in section {SECTION_NAME}"
        )
    return offsets


def field_identity(field: bytes) -> str:
    end = field.find(b"\0")
    candidate = field if end < 0 else field[:end]
    try:
        text = candidate.decode("ascii")
    except UnicodeDecodeError:
        return UNIDENTIFIED_BUILD_ID
    return text if plausible_build_id(text) else UNIDENTIFIED_BUILD_ID


def shared_slot_offsets(image: bytes, path: Path) -> list[int]:
    """Where every shared build identity slot of an ELF image starts; none for
    an executable that reserves none, such as everything but an app built on
    SeedDesk's shared crates."""
    return section_slots(image, path, SHARED_SECTION_NAME, SHARED_MARKER)


def _same_image(before, after) -> bool:
    # A VM run of the checkout may link or unlink the executable meanwhile, which moves no byte.
    from component_store import same_bytes
    return same_bytes(before, after)


@contextmanager
def descriptor_image(descriptor: int, path: Path):
    """On-demand map ELF pages with resource-admitted tables so section/slot parsing avoids loading
    the full payload into the Python heap.
    """
    from component_store import StoreError, admit_memory
    before = os.fstat(descriptor)
    if not stat.S_ISREG(before.st_mode) or before.st_size == 0:
        raise BuildIdentityError(f"{path} is not a nonempty regular ELF image")
    try:
        with mmap.mmap(descriptor, 0, access=mmap.ACCESS_READ) as image:
            if len(image) >= 64 and image[:4] == ELF_MAGIC:
                endian = "<" if image[5] == ELF_DATA_LITTLE else ">"
                table, = struct.unpack_from(endian + "Q", image, 0x28)
                width, count, names = struct.unpack_from(endian + "HHH", image, 0x3a)
                if table + 64 <= len(image) and width >= 64:
                    if count == 0:
                        count, = struct.unpack_from(endian + "Q", image, table + 32)
                    if names == SHN_XINDEX:
                        names, = struct.unpack_from(endian + "I", image, table + 40)
                    names_size = 0
                    if names < count and table + names * width + 64 <= len(image):
                        offset, length = struct.unpack_from(endian + "QQ", image, table + names * width + 24)
                        names_size = min(length, max(0, len(image) - offset))
                    admit_memory(count * 256 + names_size * 4, expansion=1)
            yield image
        if not _same_image(before, os.fstat(descriptor)):
            raise BuildIdentityError(f"{path} changed while its ELF identity was inspected")
    except StoreError as error:
        raise BuildIdentityError(f"{path} needs available memory for ELF metadata: {error}") from error


def descriptor_identities(descriptor: int, path: Path) -> tuple[str, str | None]:
    with descriptor_image(descriptor, path) as image:
        own = slot_offsets(image, path)
        shared = shared_slot_offsets(image, path)
        def identity(offset):
            start = offset + MARKER_BYTES
            return field_identity(image[start:start + FIELD_BYTES])
        return identity(own[0]), identity(shared[0]) if shared else None


def identity_fields(descriptor: int, path: Path, build_id: str, shared_build_id: str | None = None):
    for value in (build_id, shared_build_id):
        if value is not None and not plausible_build_id(value):
            raise BuildIdentityError(f"{value!r} is not spelled like a build identity")
    with descriptor_image(descriptor, path) as image:
        own = slot_offsets(image, path)
        shared = shared_slot_offsets(image, path)
        fields = [(offset + MARKER_BYTES, build_id.encode("ascii").ljust(FIELD_BYTES, b"\0")) for offset in own]
        if shared_build_id is not None:
            fields += [(offset + MARKER_BYTES, shared_build_id.encode("ascii").ljust(FIELD_BYTES, b"\0"))
                       for offset in shared]
        return fields


def stamped_chunks(descriptor: int, path: Path, source, build_id: str, shared_build_id: str | None = None):
    """Overlay identity fields across chunk boundaries; caller must pin descriptor/source until
    exhaustion, and source digest checks complete before return.
    """
    from component_store import chunks
    before = os.fstat(descriptor)
    fields = identity_fields(descriptor, path, build_id, shared_build_id)
    position = 0
    for block in chunks(source):
        end = position + len(block)
        changed = None
        for offset, field in fields:
            first, last = max(position, offset), min(end, offset + len(field))
            if first < last:
                if changed is None:
                    changed = bytearray(block)
                changed[first - position:last - position] = field[first - offset:last - offset]
        yield block if changed is None else bytes(changed)
        position = end
    if position != before.st_size or not _same_image(before, os.fstat(descriptor)):
        raise BuildIdentityError(f"{path} changed while its identity fields were streamed")


def stamp_descriptor(descriptor: int, path: Path, build_id: str, shared_build_id: str | None = None) -> None:
    """Patch a private staged image, without a payload-sized heap allocation."""
    for offset, field in identity_fields(descriptor, path, build_id, shared_build_id):
        written = 0
        while written < len(field):
            written += os.pwrite(descriptor, field[written:], offset + written)
    os.fsync(descriptor)


def read_build_id(path: Path) -> str:
    with path.open("rb") as stream, descriptor_image(stream.fileno(), path) as image:
        first = slot_offsets(image, path)[0]
        return field_identity(image[first + MARKER_BYTES:first + SLOT_BYTES])


def read_shared_build_id(path: Path) -> str | None:
    with path.open("rb") as stream, descriptor_image(stream.fileno(), path) as image:
        offsets = shared_slot_offsets(image, path)
        if not offsets:
            return None
        return field_identity(image[offsets[0] + MARKER_BYTES:offsets[0] + SLOT_BYTES])


def write_fields(image: bytearray, offsets: list[int], build_id: str) -> bool:
    field = build_id.encode("ascii").ljust(FIELD_BYTES, b"\0")
    changed = False
    for offset in offsets:
        start = offset + MARKER_BYTES
        if image[start : start + FIELD_BYTES] != field:
            image[start : start + FIELD_BYTES] = field
            changed = True
    return changed


def stamp_build_id(path: Path, build_id: str, shared_build_id: str | None = None, *, remember: bool = True) -> bool:
    """Stamp `build_id` (and `shared_build_id` if given, else leaving shared slots untouched) and
    compress debug info via temp sibling + rename so running processes keep the old image; no-op and
    returns False if already matching and compressed.
    """
    for identity in (build_id, shared_build_id):
        if identity is not None and not plausible_build_id(identity):
            raise BuildIdentityError(f"{identity!r} is not spelled like a build identity")
    linked = os.stat(path)
    reused = reuse_stamp(path, linked, build_id, shared_build_id) if remember else None
    if reused is not None:
        return reused
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
    temporary = path.with_name(f"{path.name}.stamp.tmp-{os.getpid()}-{threading.get_ident()}")
    try:
        linked = os.fstat(descriptor)
        fields = identity_fields(descriptor, path, build_id, shared_build_id)
        with descriptor_image(descriptor, path) as image:
            changed = any(image[offset:offset + len(field)] != field for offset, field in fields)
            shared_offsets = shared_slot_offsets(image, path) if shared_build_id is not None else []
            compress = uncompressed_debug_information(image, path)
        if not changed and not compress:
            return False
        def contents():
            position = 0
            while block := os.pread(descriptor, 1024 * 1024, position):
                position += len(block)
                yield block
        with open(temporary, "wb") as output:  # atomic-write: exempt private staged sibling; os.replace publishes it whole
            for block in stamped_chunks(descriptor, path, contents(), build_id, shared_build_id):
                if block == bytes(len(block)):
                    output.seek(len(block), os.SEEK_CUR)
                else:
                    output.write(block)
            output.truncate()
        if compress:
            finished = subprocess.run(
                [OBJCOPY, "--compress-debug-sections=zlib", os.fspath(temporary)],
                capture_output=True, text=True, check=False,
            )
            if finished.returncode != 0:
                raise BuildIdentityError(
                    f"{path}: objcopy could not compress its debug information: "
                    f"{finished.stderr.strip()[-2000:]}"
                )
            if read_build_id(temporary) != build_id or (
                    shared_offsets and read_shared_build_id(temporary) != shared_build_id):
                raise BuildIdentityError(f"{path}: compressing its debug information lost its build identity")
        if not _same_image(linked, os.fstat(descriptor)) or file_identity(os.stat(path)) != file_identity(linked):
            raise BuildIdentityError(f"{path} changed while its build identity was stamped")
        # Preserve the existing no-fsync publication policy: a power cut costs
        # another link/stamp, while a rename prevents partial executable reads.
        os.chmod(temporary, stat.S_IMODE(linked.st_mode))
        stamped = os.lstat(temporary)
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    finally:
        os.close(descriptor)
    if remember:
        remember_stamp(path, linked, stamped, build_id, shared_build_id)
    return True


def file_identity(metadata: os.stat_result) -> list[int]:
    """What names one unchanged file: its inode, its size, its last write and
    its mode. A linker writes a new file, a rename replaces one, and each of
    them changes this."""
    return [metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns,
            stat.S_IMODE(metadata.st_mode)]


def stamp_record_paths(path: Path) -> tuple[Path, Path]:
    directory = path.parent / STAMPED_DIRECTORY
    return directory / path.name, directory / f"{path.name}.json"


def reuse_stamp(path: Path, linked: os.stat_result, build_id: str,
                shared_build_id: str | None = None) -> bool | None:
    """Hard-link back a cached stamp if Cargo re-linked the same unstamped binary (Cargo re-links
    every build even when nothing compiled, otherwise rewriting gigabytes/day); matches only when
    both build IDs match (True=restored, False=already stamped, None=miss).
    """
    kept, record_path = stamp_record_paths(path)
    try:
        record = json.loads(record_path.read_text(encoding="utf-8"))
        kept_metadata = os.lstat(kept)
    except (OSError, ValueError):
        return None
    if (
        not isinstance(record, dict)
        or record.get("build_id") != build_id
        or record.get("shared_build_id") != shared_build_id
        or not stat.S_ISREG(kept_metadata.st_mode)
        or file_identity(kept_metadata) != record.get("stamped")
    ):
        return None
    if file_identity(linked) == record["stamped"]:
        return False
    if file_identity(linked) != record.get("source"):
        return None
    temporary = path.with_name(f"{path.name}.stamp.tmp-{os.getpid()}-{threading.get_ident()}")
    try:
        os.link(kept, temporary)
        # Another stamp may have replaced the kept file between the check and
        # the link; only the file the record names is taken.
        if file_identity(os.lstat(temporary)) != record["stamped"]:
            temporary.unlink()
            return None
        os.replace(temporary, path)
    except OSError:
        temporary.unlink(missing_ok=True)
        return None
    return True


def remember_stamp(path: Path, linked: os.stat_result, stamped: os.stat_result, build_id: str,
                   shared_build_id: str | None = None) -> None:
    """Keep what the stamp just placed at `path` for `reuse_stamp`, by a hard
    link, never a copy. Best effort: a stamp never fails because it could not
    be remembered, and the next one then stamps again."""
    kept, record_path = stamp_record_paths(path)
    suffix = f".tmp-{os.getpid()}-{threading.get_ident()}"
    kept_temporary = kept.with_name(kept.name + suffix)
    record_temporary = record_path.with_name(record_path.name + suffix)
    try:
        kept.parent.mkdir(exist_ok=True)
        os.link(path, kept_temporary)
        if file_identity(os.lstat(kept_temporary)) != file_identity(stamped):
            return
        os.replace(kept_temporary, kept)
        atomic_file.write_text(record_temporary, json.dumps({
            "build_id": build_id,
            "shared_build_id": shared_build_id,
            "source": file_identity(linked),
            "stamped": file_identity(stamped),
        }), encoding="utf-8")
        os.replace(record_temporary, record_path)
    except OSError:
        pass
    finally:
        kept_temporary.unlink(missing_ok=True)
        record_temporary.unlink(missing_ok=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="scripts/build_identity.py",
        description="Stamp a build identity into SeedDesk executables, or read one.",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    stamp = commands.add_parser("stamp", help="write the identity into each executable's slot")
    stamp.add_argument("--build-id", required=True, help="the identity to stamp")
    stamp.add_argument(
        "--shared-build-id",
        help="the SeedDesk revision whose shared crates the executables were compiled with, stamped into "
             "every shared build identity slot one reserves",
    )
    stamp.add_argument(
        "--skip-without-slot",
        action="store_true",
        help="leave an executable that reserves no slot as it is, with a note, instead of failing",
    )
    stamp.add_argument("executables", nargs="+", type=Path, metavar="EXECUTABLE")
    read = commands.add_parser("read", help="print the identity an executable carries")
    read.add_argument(
        "--shared", action="store_true",
        help="print its shared build identity instead, refusing an executable that reserves no slot for one",
    )
    read.add_argument("executable", type=Path, metavar="EXECUTABLE")
    arguments = parser.parse_args(argv)
    try:
        if arguments.command == "stamp":
            def finish(executable: Path) -> BaseException | None:
                try:
                    stamp_build_id(executable, arguments.build_id, arguments.shared_build_id)
                except BaseException as error:
                    return error
                return None

            # Compressing a large executable's debug information takes a
            # second or so; the executables are independent.
            with ThreadPoolExecutor(max_workers=STAMP_WORKERS) as workers:
                outcomes = list(workers.map(finish, arguments.executables))
            for executable, error in zip(arguments.executables, outcomes):
                if isinstance(error, NoBuildIdentitySlot) and arguments.skip_without_slot:
                    print(
                        f"scripts/build_identity.py: {executable} reserves no build identity "
                        "slot, so this build did not produce it; left as it is",
                        file=sys.stderr,
                    )
                elif error is not None:
                    raise error
        elif arguments.shared:
            shared = read_shared_build_id(arguments.executable)
            if shared is None:
                raise BuildIdentityError(
                    f"{arguments.executable} reserves no shared build identity slot in section "
                    f"{SHARED_SECTION_NAME}: it was not built on SeedDesk's shared crates")
            print(shared)
        else:
            print(read_build_id(arguments.executable))
    except (BuildIdentityError, OSError) as error:
        print(f"scripts/build_identity.py: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
