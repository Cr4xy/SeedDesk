#!/usr/bin/env python3
"""Tests scripts/build_identity.py ELF section-header stamping and reading (never image-scanning, so
stray bytes aren't overwritten), including dual slots (app + shared SeedDesk crates via
scripts/app.mk) across all repository readers.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

import importlib.util
import os
import re
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path
import atomic_file
from pool_host_stand_in import fixture_run  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/build_identity.py"
SPEC = importlib.util.spec_from_file_location("seeddesk_build_identity", SCRIPT)
BUILD_IDENTITY = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(BUILD_IDENTITY)

SHT_PROGBITS = 1
SHT_STRTAB = 3
SHF_ALLOC = 0x2


def elf_image(sections: list[tuple[bytes, int, bytes]], unloaded: tuple[bytes, ...] = ()) -> bytes:
    """Minimal 64-bit little-endian ELF builder (header, data, shstrtab, section headers; no program
    headers); sections in unloaded omit SHF_ALLOC, matching debug info.
    """
    names = b"\0"
    name_offsets = []
    for name, _kind, _data in sections:
        name_offsets.append(len(names))
        names += name + b"\0"
    shstrtab_name = len(names)
    names += b".shstrtab\0"
    body = b""
    offsets = []
    for _name, _kind, data in sections:
        offsets.append(64 + len(body))
        body += data
    names_offset = 64 + len(body)
    body += names
    section_header_offset = 64 + len(body)
    headers = [struct.pack("<IIQQQQIIQQ", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)]
    for (name, kind, data), name_offset, offset in zip(sections, name_offsets, offsets):
        headers.append(
            struct.pack("<IIQQQQIIQQ", name_offset, kind, 0 if name in unloaded else SHF_ALLOC, 0,
                        offset, len(data), 0, 0, 1, 0)
        )
    headers.append(
        struct.pack(
            "<IIQQQQIIQQ", shstrtab_name, SHT_STRTAB, 0, 0, names_offset, len(names), 0, 0, 1, 0
        )
    )
    header = (
        b"\x7fELF"
        + bytes([2, 1, 1, 0])
        + b"\0" * 8
        + struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, 0, section_header_offset, 0, 64, 0, 0, 64, len(headers), len(headers) - 1)
    )
    assert len(header) == 64
    return header + body + b"".join(headers)


def unstamped_slot() -> bytes:
    return BUILD_IDENTITY.MARKER + b"\0" * BUILD_IDENTITY.FIELD_BYTES


def image_with_slots(count: int, rodata: bytes = b"") -> bytes:
    sections = []
    if rodata:
        sections.append((b".rodata", SHT_PROGBITS, rodata))
    sections.append((BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot() * count))
    return elf_image(sections)


def unstamped_shared_slot() -> bytes:
    return BUILD_IDENTITY.SHARED_MARKER + b"\0" * BUILD_IDENTITY.FIELD_BYTES


def app_image(rodata: bytes = b"an app's code") -> bytes:
    return elf_image([
        (b".rodata", SHT_PROGBITS, rodata),
        (BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()),
        (BUILD_IDENTITY.SHARED_SECTION_NAME.encode(), SHT_PROGBITS, unstamped_shared_slot()),
    ])


REPOSITORY_COMMIT = "1111111111111111111111111111111111111111"
SEEDDESK_COMMIT = "2222222222222222222222222222222222222222"


class StampingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def cli(self, *arguments: str, check: bool = False) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *arguments],
            capture_output=True, text=True, check=check,
        )

    def executable(self, image: bytes, name: str = "seeddesk-example") -> Path:
        path = self.directory / name
        atomic_file.write_bytes(path, image)
        path.chmod(0o755)
        return path

    def test_a_vm_runs_link_while_an_identity_is_read_changes_nothing_read(self) -> None:
        """VM runs link/unlink runtime executables into seeddesk-vm-staging concurrently with
        runtime_components._require_outputs reading identities; st_nlink and st_ctime changes must
        not look like image changes.
        """
        path = self.executable(app_image())
        staging = self.directory / "seeddesk-vm-staging"
        staging.mkdir()
        for neighbour in (lambda: os.link(path, staging / path.name), lambda: (staging / path.name).unlink()):
            descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
            try:
                with BUILD_IDENTITY.descriptor_image(descriptor, path) as image:
                    neighbour()
                    self.assertEqual(bytes(image[:4]), b"\x7fELF")
            finally:
                os.close(descriptor)

    def test_bytes_written_while_an_identity_is_read_are_still_refused(self) -> None:
        path = self.executable(app_image())
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
        self.addCleanup(os.close, descriptor)
        with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, "changed while its ELF identity was inspected"):
            with BUILD_IDENTITY.descriptor_image(descriptor, path):
                with path.open("ab") as stream:  # atomic-write: exempt the fixture's in-place writer is the subject
                    stream.write(b"appended")

    def test_the_stamp_reaches_every_slot_and_nothing_else(self) -> None:
        # A bare marker in another section, followed by bytes that are not a
        # field, is exactly what the stamper must leave alone.
        rodata = b"before " + BUILD_IDENTITY.MARKER + b"not-a-slot-but-live-data" * 8
        path = self.executable(image_with_slots(2, rodata=rodata))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID)
        before = path.stat().st_ino

        identity = "0123456789abcdef0123456789abcdef01234567-dirty"
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, identity))

        self.assertEqual(BUILD_IDENTITY.read_build_id(path), identity)
        image = path.read_bytes()
        self.assertIn(rodata, image, "bytes outside the slot section were changed")
        self.assertEqual(image.count(identity.encode()), 2, "every slot is stamped")
        self.assertNotEqual(path.stat().st_ino, before, "the file is replaced, never rewritten")
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o755)
        self.assertEqual(self.left_behind(), [path.name])

    def test_sparse_payload_stamping_and_readers_use_descriptors_without_hydration(self):
        image = image_with_slots(2, rodata=b"sparse payload fixture")
        path = self.executable(image)
        size = 256 * 1024 ** 2 + 1
        with path.open("r+b") as stream:  # atomic-write: exempt extend owned sparse ELF fixture
            stream.truncate(size)
        with mock.patch.object(Path, "read_bytes", side_effect=AssertionError("whole image hydration")):
            self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
            self.assertEqual(BUILD_IDENTITY.read_build_id(path), "abc123")
            self.assertIsNone(BUILD_IDENTITY.read_shared_build_id(path))
            self.assertFalse(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(path.stat().st_size, size)
        self.assertLess(path.stat().st_blocks * 512, size // 100)
        with path.open("rb") as stream:
            prefix = stream.read(len(image))
        expected = bytearray(image)
        BUILD_IDENTITY.write_fields(expected, BUILD_IDENTITY.slot_offsets(image, path), "abc123")
        self.assertEqual(prefix, expected)

    def test_an_unchanged_stamp_leaves_the_file_alone(self) -> None:
        path = self.executable(image_with_slots(1))
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        inode = path.stat().st_ino
        self.assertFalse(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(path.stat().st_ino, inode)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "def456-fault"))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), "def456-fault")
        self.assertNotIn(b"abc123", path.read_bytes())

    def test_debug_information_is_compressed_once_and_keeps_the_identity(self) -> None:
        line_table = b"a line table entry " * 20000
        path = self.executable(elf_image(
            [(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()),
             (b".debug_line", SHT_PROGBITS, line_table),
             (b".debug_loaded", SHT_PROGBITS, b"allocated, so never compressed")],
            unloaded=(b".debug_line",),
        ))
        self.assertTrue(BUILD_IDENTITY.uncompressed_debug_information(path.read_bytes(), path))
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))

        self.assertEqual(BUILD_IDENTITY.read_build_id(path), "abc123")
        self.assertLess(path.stat().st_size, len(line_table) // 10)
        self.assertFalse(BUILD_IDENTITY.uncompressed_debug_information(path.read_bytes(), path))
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o755)
        inode = path.stat().st_ino
        self.assertFalse(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(path.stat().st_ino, inode)
        self.assertEqual(self.left_behind(), [path.name])

    def relink(self, output: Path, path: Path) -> None:
        """What Cargo does at every build, compiling or not: put a hard link
        to its linker output where the executable is published."""
        path.unlink()
        os.link(output, path)

    def test_the_same_linker_output_takes_its_earlier_stamp_back(self) -> None:
        line_table = b"a line table entry " * 20000
        output = self.executable(elf_image(
            [(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()),
             (b".debug_line", SHT_PROGBITS, line_table)],
            unloaded=(b".debug_line",),
        ), "seeddesk-example-0123abcd")
        path = self.directory / "seeddesk-example"
        os.link(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        stamped = path.stat()
        self.assertNotEqual(stamped.st_ino, output.stat().st_ino)

        # Nothing compiled, Cargo linked the same output back, and the stamp
        # it had is put back by a link: no stamped bytes are written again.
        self.relink(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(path.stat().st_ino, stamped.st_ino)
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), "abc123")
        self.assertFalse(BUILD_IDENTITY.uncompressed_debug_information(path.read_bytes(), path))
        self.assertFalse(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(self.left_behind(), sorted([output.name, path.name]))

        self.relink(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "def456-fault"))
        refaulted = path.stat().st_ino
        self.assertNotIn(refaulted, (stamped.st_ino, output.stat().st_ino))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), "def456-fault")
        self.relink(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "def456-fault"))
        self.assertEqual(path.stat().st_ino, refaulted)

    def test_a_new_linker_output_or_a_changed_kept_stamp_is_stamped_afresh(self) -> None:
        output = self.executable(image_with_slots(1), "seeddesk-example-0123abcd")
        path = self.directory / "seeddesk-example"
        os.link(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        first = path.stat().st_ino

        relinked = self.executable(image_with_slots(1, rodata=b"new code"), "seeddesk-example-4567ef01")
        self.relink(relinked, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertNotEqual(path.stat().st_ino, first)
        self.assertIn(b"new code", path.read_bytes())

        # A kept stamp that is no longer the file its record names is never
        # handed out.
        kept, _record = BUILD_IDENTITY.stamp_record_paths(path)
        kept.unlink()
        atomic_file.write_bytes(kept, b"something else")
        self.relink(relinked, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, "abc123"))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), "abc123")
        self.assertIn(b"new code", path.read_bytes())

    def test_the_shared_identity_goes_into_its_own_slot_and_nowhere_else(self) -> None:
        path = self.executable(app_image())
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(path), BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, SEEDDESK_COMMIT))

        # Every reader of the build identity reads the repository's commit,
        # exactly as before the second slot existed.
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), REPOSITORY_COMMIT)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(path), SEEDDESK_COMMIT)
        image = path.read_bytes()
        self.assertEqual(image.count(REPOSITORY_COMMIT.encode()), 1)
        self.assertEqual(image.count(SEEDDESK_COMMIT.encode()), 1)
        own = BUILD_IDENTITY.slot_offsets(image, path)
        shared = BUILD_IDENTITY.shared_slot_offsets(image, path)
        self.assertEqual(len(own), 1)
        self.assertEqual(len(shared), 1)
        self.assertNotEqual(own, shared)
        self.assertFalse(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, SEEDDESK_COMMIT))

        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, f"{SEEDDESK_COMMIT}-dirty"))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), REPOSITORY_COMMIT)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(path), f"{SEEDDESK_COMMIT}-dirty")

    def test_an_identity_nobody_stamped_stays_unidentified(self) -> None:
        path = self.executable(app_image())
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), REPOSITORY_COMMIT)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(path), BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID,
                         "the build identity is never borrowed for the shared crates")

        # An executable that reserves no shared slot, such as everything the
        # root workspace builds, takes the build identity alone.
        root = self.executable(image_with_slots(1), "seeddesk-root")
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(root, SEEDDESK_COMMIT, SEEDDESK_COMMIT))
        self.assertEqual(BUILD_IDENTITY.read_build_id(root), SEEDDESK_COMMIT)
        self.assertIsNone(BUILD_IDENTITY.read_shared_build_id(root))
        with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, "not spelled like"):
            BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, "has space")

    def test_a_kept_stamp_is_taken_back_only_for_the_same_two_identities(self) -> None:
        output = self.executable(app_image(), "notes-0123abcd")
        path = self.directory / "notes"
        os.link(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, SEEDDESK_COMMIT))
        stamped = path.stat().st_ino

        # The same linker output built against another SeedDesk commit is a
        # new stamp, never the one kept for the first.
        self.relink(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, f"{SEEDDESK_COMMIT}-dirty"))
        self.assertNotEqual(path.stat().st_ino, stamped)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(path), f"{SEEDDESK_COMMIT}-dirty")
        restamped = path.stat().st_ino
        self.relink(output, path)
        self.assertTrue(BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, f"{SEEDDESK_COMMIT}-dirty"))
        self.assertEqual(path.stat().st_ino, restamped)

    def test_a_shared_slot_of_another_layout_is_refused(self) -> None:
        image = elf_image([
            (BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()),
            # The build identity's marker in the shared section is no shared slot.
            (BUILD_IDENTITY.SHARED_SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()),
        ])
        path = self.executable(image)
        with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, "does not begin with the marker"):
            BUILD_IDENTITY.stamp_build_id(path, REPOSITORY_COMMIT, SEEDDESK_COMMIT)
        self.assertEqual(path.read_bytes(), image, "a refused file is left untouched")

    def test_the_command_line_stamps_and_reads_the_shared_identity(self) -> None:
        app = self.executable(app_image(), "notes")
        root = self.executable(image_with_slots(1), "seeddesk")
        stamped = self.cli("stamp", "--build-id", REPOSITORY_COMMIT,
                           "--shared-build-id", SEEDDESK_COMMIT, "--", str(app), str(root))
        self.assertEqual(stamped.returncode, 0, stamped.stderr)
        self.assertEqual(self.cli("read", str(app)).stdout.strip(), REPOSITORY_COMMIT)
        self.assertEqual(self.cli("read", "--shared", str(app)).stdout.strip(), SEEDDESK_COMMIT)
        self.assertEqual(self.cli("read", str(root)).stdout.strip(), REPOSITORY_COMMIT)
        refused = self.cli("read", "--shared", str(root))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("reserves no shared build identity slot", refused.stderr)

    def left_behind(self) -> list[str]:
        """What a stamp left in the directory besides the stamps it keeps:
        never a temporary file."""
        stamps = self.directory / BUILD_IDENTITY.STAMPED_DIRECTORY
        if stamps.exists():
            kept = sorted(child.name for child in stamps.iterdir())
            self.assertTrue(all(name.endswith(".json") or f"{name}.json" in kept for name in kept), kept)
        return sorted(child.name for child in self.directory.iterdir()
                      if child.name != BUILD_IDENTITY.STAMPED_DIRECTORY)

    def test_the_longest_identity_fills_the_field_exactly(self) -> None:
        path = self.executable(image_with_slots(1))
        longest = "a" * BUILD_IDENTITY.FIELD_BYTES
        BUILD_IDENTITY.stamp_build_id(path, longest)
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), longest)
        with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, "not spelled like"):
            BUILD_IDENTITY.stamp_build_id(path, "a" * (BUILD_IDENTITY.FIELD_BYTES + 1))

    def test_identities_the_rest_of_seeddesk_would_refuse_are_refused_here(self) -> None:
        path = self.executable(image_with_slots(1))
        for identity in ("", "has space", "slash/inside", "quote'inside", "umlaut-ü"):
            with self.subTest(identity=identity):
                with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, "not spelled like"):
                    BUILD_IDENTITY.stamp_build_id(path, identity)
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID)

    def test_a_field_holding_something_else_reads_as_unidentified(self) -> None:
        slot = BUILD_IDENTITY.MARKER + b"has space" + b"\0" * (BUILD_IDENTITY.FIELD_BYTES - 9)
        path = self.executable(elf_image([(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, slot)]))
        self.assertEqual(BUILD_IDENTITY.read_build_id(path), BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID)

    def test_files_without_a_proper_slot_are_refused(self) -> None:
        cases = {
            "not an ELF executable": b"#!/bin/sh\nexit 0\n",
            "has no build identity slot": elf_image([(b".rodata", SHT_PROGBITS, b"data")]),
            "not a whole number": elf_image(
                [(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, unstamped_slot()[:-1])]
            ),
            "does not begin with the marker": elf_image(
                [(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, b"X" * BUILD_IDENTITY.SLOT_BYTES)]
            ),
            "has no section headers": b"\x7fELF" + bytes([2, 1, 1, 0]) + b"\0" * 56,
        }
        for reason, image in cases.items():
            with self.subTest(reason=reason):
                path = self.executable(image, name=f"case-{len(reason)}")
                with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, reason):
                    BUILD_IDENTITY.stamp_build_id(path, "abc123")
                with self.assertRaisesRegex(BUILD_IDENTITY.BuildIdentityError, reason):
                    BUILD_IDENTITY.read_build_id(path)
                self.assertEqual(path.read_bytes(), image, "a refused file is left untouched")

    def test_the_command_line_stamps_several_files_and_reports_a_refusal(self) -> None:
        first = self.executable(image_with_slots(1), "first")
        second = self.executable(image_with_slots(1), "second")
        stamped = self.cli("stamp", "--build-id", "abc123", "--", str(first), str(second))
        self.assertEqual(stamped.returncode, 0, stamped.stderr)
        for path in (first, second):
            self.assertEqual(self.cli("read", str(path), check=True).stdout.strip(), "abc123")
        plain = self.executable(b"not an executable image", "plain")
        refused = self.cli("stamp", "--build-id", "abc123", "--", str(plain))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("not an ELF executable", refused.stderr)

    def test_a_build_may_leave_a_leftover_without_a_slot_alone(self) -> None:
        """A build stamps what it produced; a file no build of this revision
        could have produced, one reserving no slot, is left as it is, while
        every other refusal still fails."""
        produced = self.executable(image_with_slots(1), "produced")
        leftover_image = elf_image([(b".rodata", SHT_PROGBITS, b"built before slots")])
        leftover = self.executable(leftover_image, "leftover")
        strict = self.cli("stamp", "--build-id", "abc123", "--", str(leftover))
        self.assertEqual(strict.returncode, 1)
        self.assertIn("has no build identity slot", strict.stderr)

        lenient = self.cli("stamp", "--build-id", "abc123", "--skip-without-slot", "--", str(produced), str(leftover))
        self.assertEqual(lenient.returncode, 0, lenient.stderr)
        self.assertIn("reserves no build identity slot", lenient.stderr)
        self.assertEqual(BUILD_IDENTITY.read_build_id(produced), "abc123")
        self.assertEqual(leftover.read_bytes(), leftover_image)

        broken = self.executable(
            elf_image([(BUILD_IDENTITY.SECTION_NAME.encode(), SHT_PROGBITS, b"X" * BUILD_IDENTITY.SLOT_BYTES)]),
            "broken",
        )
        still_refused = self.cli("stamp", "--build-id", "abc123", "--skip-without-slot", "--", str(broken))
        self.assertEqual(still_refused.returncode, 1)
        self.assertIn("does not begin with the marker", still_refused.stderr)

    def stamp_profile(self) -> subprocess.CompletedProcess:
        wrapper = (ROOT / "scripts/cargo.sh").read_text(encoding="utf-8")
        function = re.search(r"(?ms)^stamp_build_ids\(\) \{.*?^\}", wrapper)
        self.assertIsNotNone(function)
        command = ('set -eu\nROOT=$1\n' + function.group() +
                   '\nstamp_build_ids "$2" abc123\n')
        return subprocess.run(
            ["/bin/sh", "-c", command, "sh", str(ROOT), str(self.directory)],
            capture_output=True, text=True, check=False,
        )

    def test_runtime_data_is_left_untouched_while_executables_are_stamped(self) -> None:
        import runtime_assets

        produced = [self.executable(image_with_slots(1)),
                    self.executable(image_with_slots(1), "seeddesk-merge-manager")]
        assets = [self.executable(b"OTTO font data", asset.name) for asset in runtime_assets.ASSETS]
        before = {asset: (asset.read_bytes(), asset.stat().st_ino) for asset in assets}
        result = self.stamp_profile()
        self.assertEqual(result.returncode, 0, result.stderr)
        for executable in produced:
            self.assertEqual(BUILD_IDENTITY.read_build_id(executable), "abc123")
        for asset in assets:
            self.assertEqual((asset.read_bytes(), asset.stat().st_ino), before[asset])

    def test_an_undeclared_non_elf_executable_still_fails_the_build(self) -> None:
        self.executable(b"not an executable image", "seeddesk-broken")
        result = self.stamp_profile()
        self.assertEqual(result.returncode, 1)
        self.assertIn("not an ELF executable", result.stderr)


class ReaderLayoutTests(unittest.TestCase):
    """Root workspace, standalone catalog, seeddesk-app-storage, and crate-free filter app each
    spell the ELF slot layout independently; tests verify all four match and no other source
    declares a slot so app identities cannot drift.
    """

    READERS = (
        "crates/seeddesk-core/src/build_identity.rs",
        "src/bin/seeddesk-app-catalog.rs",
        "crates/apps/seeddesk-app-storage/src/build_identity.rs",
        # A windowless filter that links no SeedDesk crate at all.
        "apps/text-from-picture/src/main.rs",
    )

    def declared_link_sections(self, section_name: str) -> set[str]:
        section = f'#[link_section = "{section_name}"]'
        declared = set()
        for top in ("src", "crates", "apps"):
            for directory, subdirectories, files in os.walk(ROOT / top):
                # Build output holds generated Rust nobody wrote here.
                subdirectories[:] = [name for name in subdirectories if name != "target"]
                for name in files:
                    path = Path(directory) / name
                    if name.endswith(".rs") and section in path.read_text(encoding="utf-8", errors="replace"):
                        declared.add(path.relative_to(ROOT).as_posix())
        return declared

    def test_only_the_shared_reader_declares_a_shared_slot(self) -> None:
        """The shared build identity is read in one place, the crate every
        app built on SeedDesk's shared crates links, and in no SeedDesk
        executable that judges, installs, keeps or launches a build."""
        reader = "crates/apps/seeddesk-app-storage/src/build_identity.rs"
        self.assertEqual(self.declared_link_sections(BUILD_IDENTITY.SHARED_SECTION_NAME), {reader})
        source = (ROOT / reader).read_text(encoding="utf-8")
        marker = BUILD_IDENTITY.SHARED_MARKER.rstrip(b"\0").decode("ascii")
        self.assertIn(f'b"{marker}"', source, "the marker the stamper looks for")
        self.assertIn('"SEEDDESK_SHARED_BUILD_ID"', source, "the variable a test runner names it in")
        self.assertNotEqual(BUILD_IDENTITY.SHARED_MARKER, BUILD_IDENTITY.MARKER)
        self.assertEqual(len(BUILD_IDENTITY.SHARED_MARKER), BUILD_IDENTITY.MARKER_BYTES)

    def test_no_other_source_declares_a_slot(self) -> None:
        self.assertEqual(self.declared_link_sections(BUILD_IDENTITY.SECTION_NAME), set(self.READERS))

    def test_every_reader_reserves_the_slot_the_stamper_writes(self) -> None:
        marker = BUILD_IDENTITY.MARKER.rstrip(b"\0").decode("ascii")
        for relative in self.READERS:
            with self.subTest(reader=relative):
                source = (ROOT / relative).read_text(encoding="utf-8")
                self.assertIn(f'b"{marker}"', source, "the marker the stamper looks for")
                self.assertIn(
                    f'#[link_section = "{BUILD_IDENTITY.SECTION_NAME}"]',
                    source,
                    "the section the stamper finds the slot in",
                )
                self.assertIn("#[used]", source)
                self.assertTrue(
                    f"[AtomicU8; {BUILD_IDENTITY.SLOT_BYTES}]" in source
                    or "[AtomicU8; BUILD_ID_SLOT_BYTES]" in source,
                    "a slot of exactly the stamped size",
                )
                self.assertIn("AtomicU8", source, "atomic bytes, loads the compiler cannot fold away")

    def test_the_shared_constants_agree_with_the_root_reader(self) -> None:
        source = (ROOT / "crates/seeddesk-core/src/build_identity.rs").read_text(encoding="utf-8")
        self.assertIn(f"pub const MAX_BUILD_ID_BYTES: usize = {BUILD_IDENTITY.FIELD_BYTES};", source)
        self.assertIn(
            f"pub const BUILD_ID_SLOT_MARKER_BYTES: usize = {BUILD_IDENTITY.MARKER_BYTES};", source
        )
        self.assertIn(f'pub const UNIDENTIFIED_BUILD_ID: &str = "{BUILD_IDENTITY.UNIDENTIFIED_BUILD_ID}";', source)
        self.assertEqual(BUILD_IDENTITY.SLOT_BYTES, 160)

    def test_the_standard_app_recipe_stamps_what_it_built(self) -> None:
        for makefile in (ROOT / "scripts/app.mk", ROOT / "docs/agents/reference/APPS.md"):
            with self.subTest(makefile=makefile.relative_to(ROOT)):
                text = makefile.read_text(encoding="utf-8")
                self.assertIn('scripts/build_identity.py" stamp', text)
                self.assertIn("--shared-build-id", text)
                self.assertNotIn("seeddesk-build-id.tmp", text, "no identity file is written beside an executable")


class AppRecipeTests(unittest.TestCase):
    """Runs real make build on scripts/app.mk in isolated Git repos with a Cargo stand-in for both a
    SeedDesk app and an asset-repository app built against a SeedDesk checkout.
    """

    def setUp(self) -> None:
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.seeddesk = self.repository("seeddesk")
        copy_gate_scripts(self.seeddesk, "app.mk")
        self.app_in(self.seeddesk / "apps")
        self.seeddesk_commit = self.commit(self.seeddesk)
        linked = self.directory / "linker-output"
        atomic_file.write_bytes(linked, app_image())
        self.cargo = self.directory / "cargo"
        atomic_file.write_text(self.cargo, (
            "#!/bin/sh\n"
            '[ "$1" = build ] || exit 0\n'
            'mkdir -p "$CARGO_TARGET_DIR/release"\n'
            f'cp "{linked}" "$CARGO_TARGET_DIR/release/notes"\n'
            'chmod 755 "$CARGO_TARGET_DIR/release/notes"\n'
        ))
        self.cargo.chmod(0o755)

    def git(self, repository: Path, *arguments: str) -> str:
        return subprocess.run(["git", "-C", os.fspath(repository), *arguments], check=True,
                              capture_output=True, text=True).stdout.strip()

    def repository(self, name: str) -> Path:
        repository = self.directory / name
        repository.mkdir()
        self.git(repository, "init", "-q", "-b", "main")
        self.git(repository, "config", "user.email", "tests@example.invalid")
        self.git(repository, "config", "user.name", "App Recipe")
        return repository

    def commit(self, repository: Path) -> str:
        self.git(repository, "add", "-A")
        self.git(repository, "commit", "-q", "-m", "fixture")
        return self.git(repository, "rev-parse", "HEAD")

    def app_in(self, parent: Path) -> Path:
        app = parent / "notes"
        app.mkdir(parents=True)
        atomic_file.write_text(app / "Makefile", "include $(SEEDDESK_ROOT)/scripts/app.mk\n")
        return app

    def build(self, app: Path) -> Path:
        """The app's executable as its recipe's `build` goal left it. Its
        `notices` prerequisite reads a real app's inventory, which this
        fixture has none of, so it is taken as done."""
        target = self.directory / f"target-{app.parent.name}"
        environment = {key: value for key, value in os.environ.items()
                       if key not in ("MAKEFLAGS", "MAKELEVEL", "MFLAGS", "SEEDDESK_ROOT")}
        completed = fixture_run(
            ["make", "-s", "-C", os.fspath(app), "-o", "notices", "build",
             f"SEEDDESK_ROOT={self.seeddesk}", f"CARGO={self.cargo}", f"CARGO_TARGET_DIR={target}"],
            env=environment, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        return target / "release" / "notes"

    def test_a_seeddesk_app_carries_its_commit_twice(self) -> None:
        executable = self.build(self.seeddesk / "apps" / "notes")
        self.assertEqual(BUILD_IDENTITY.read_build_id(executable), self.seeddesk_commit)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(executable), self.seeddesk_commit)

    def test_a_repository_app_carries_its_repositorys_commit_and_the_seeddesk_commit_it_was_built_against(
            self) -> None:
        repository = self.repository("garden")
        app = self.app_in(repository)
        repository_commit = self.commit(repository)
        self.assertNotEqual(repository_commit, self.seeddesk_commit)
        executable = self.build(app)
        self.assertEqual(BUILD_IDENTITY.read_build_id(executable), repository_commit)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(executable), self.seeddesk_commit)

        # Built against SeedDesk with uncommitted changes, its shared crates
        # are named as such, while its own sources are still a clean commit.
        atomic_file.write_text(self.seeddesk / "scripts" / "edited.txt", "edited\n")
        executable = self.build(app)
        self.assertEqual(BUILD_IDENTITY.read_build_id(executable), repository_commit)
        self.assertEqual(BUILD_IDENTITY.read_shared_build_id(executable), f"{self.seeddesk_commit}-dirty")
