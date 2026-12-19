"""The root byte receiver against scratch storage; no privileged operation."""

import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import hashlib
import gzip
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import tarfile
import tempfile
import sys
import unittest
from unittest.mock import patch

import atomic_file

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("artifact_transfer", ROOT / "root/setup/artifact_transfer.py")
transfer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(transfer)


def lzma_error():
    import lzma
    return lzma.LZMAError


class RootArchiveTransferTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.directory = Path(self.scratch.name)
        self.directory.chmod(0o700)
        self.name = transfer.archive_names("dpkg")[0]

    def stream(self, payload=b"prepared archive", **fields):
        header = dict(version=1, name=self.name, size=len(payload), sha256=hashlib.sha256(payload).hexdigest())
        header.update(fields)
        return io.BytesIO(json.dumps(header).encode() + b"\n" + payload + b'{"version":1,"end":true}\n')

    def receive(self, stream):
        return transfer.receive(stream, self.directory, transfer.archive_names("dpkg"), owner=os.geteuid())

    def test_transfer_publishes_only_verified_bytes_with_explicit_modes(self):
        for mask in (0o002, 0o022, 0o077):
            with self.subTest(umask=mask):
                previous = os.umask(mask)
                try:
                    paths = self.receive(self.stream())
                finally:
                    os.umask(previous)
                self.assertEqual(paths, (self.directory / self.name,))
                self.assertEqual(paths[0].read_bytes(), b"prepared archive")
                self.assertEqual(stat.S_IMODE(paths[0].stat().st_mode), 0o600)
                self.assertEqual(paths[0].stat().st_nlink, 1)
                paths[0].unlink()

    def test_header_cannot_select_a_path_or_overwrite_an_existing_inode(self):
        for name in ("../escape", "/etc/passwd", "different.deb", "", {"name": self.name}):
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.receive(self.stream(name=name))
        existing = self.directory / self.name
        atomic_file.write_bytes(existing, b"keep existing")
        with self.assertRaises(FileExistsError):
            self.receive(self.stream())
        self.assertEqual(existing.read_bytes(), b"keep existing")
        self.assertEqual(list(self.directory.glob(".*.incoming")), [])

    def test_bad_digest_truncation_types_duplicates_and_extra_fields_refuse(self):
        samples = [self.stream(sha256="0" * 64), self.stream(size=True), self.stream(version=True),
                   self.stream(extra="unsupported"), self.stream(size=transfer.MAX_FILE_BYTES + 1),
                   io.BytesIO(b'{"version":1,"version":1}\n'),
                   io.BytesIO(self.stream().getvalue()[:-20]),
                   io.BytesIO(b'{"version":1,"end":1}\n')]
        first = self.stream().getvalue().split(b'{"version":1,"end":true}\n')[0]
        samples.append(io.BytesIO(first + self.stream().getvalue()))
        for sample in samples:
            with self.subTest(sample=sample.getvalue()), self.assertRaises((ValueError, json.JSONDecodeError)):
                self.receive(sample)
            self.assertEqual(list(self.directory.iterdir()), [])

    def test_sender_uses_one_open_inode_and_rejects_links_and_special_files(self):
        source = self.directory / "account-built"
        atomic_file.write_bytes(source, b"opened bytes")
        output = io.BytesIO()
        transfer.send_file(source, self.name, output)
        transfer.finish(output)
        paths = self.receive(io.BytesIO(output.getvalue()))
        self.assertEqual(paths[0].read_bytes(), b"opened bytes")
        alias = self.directory / "alias"
        alias.symlink_to(source)
        with self.assertRaises(OSError):
            transfer.send_file(alias, self.name, io.BytesIO())
        fifo = self.directory / "fifo"
        os.mkfifo(fifo)
        with self.assertRaises(ValueError):
            transfer.send_file(fifo, self.name, io.BytesIO())
        hard_link = self.directory / "hard-link"
        os.link(source, hard_link)
        with self.assertRaises(ValueError):
            transfer.send_file(source, self.name, io.BytesIO())

    def test_staging_cannot_be_a_link_or_accessible_to_another_account(self):
        self.directory.chmod(0o755)
        with self.assertRaises(ValueError):
            self.receive(self.stream())
        self.directory.chmod(0o700)
        alias = self.directory / "linked-stage"
        alias.symlink_to(self.directory)
        with self.assertRaises(ValueError):
            transfer.receive(self.stream(), alias, (self.name,), owner=os.geteuid())

    def tar(self, members):
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w") as output:  # atomic-write: exempt in-memory BytesIO archive, creates no file
            for name, kind, mode, uid in members:
                member = tarfile.TarInfo(name)
                member.type = kind
                member.mode = mode
                member.uid = uid
                if kind == tarfile.REGTYPE:
                    member.size = 1
                output.addfile(member, io.BytesIO(b"x") if member.size else None)
        archive.seek(0)
        return tarfile.open(fileobj=archive, mode="r:")

    def test_archive_validation_refuses_links_traversal_duplicate_and_privileged_modes(self):
        safe = ("usr/lib/seeddesk/fixed", tarfile.REGTYPE, 0o755, 0)
        with self.tar([safe]) as archive:
            self.assertEqual(transfer.check_members(archive), {safe[0]})
        for extra in [("../escape", tarfile.REGTYPE, 0o644, 0),
                      ("/etc/passwd", tarfile.REGTYPE, 0o644, 0),
                      ("usr//lib/fixed", tarfile.REGTYPE, 0o644, 0),
                      ("alias", tarfile.SYMTYPE, 0o644, 0),
                      ("hard", tarfile.LNKTYPE, 0o644, 0),
                      ("device", tarfile.CHRTYPE, 0o644, 0),
                      ("suid", tarfile.REGTYPE, 0o4755, 0),
                      ("writeable", tarfile.REGTYPE, 0o666, 0),
                      ("foreign", tarfile.REGTYPE, 0o644, 1000), safe]:
            with self.subTest(extra=extra), self.tar([safe, extra]) as archive:
                with self.assertRaises(ValueError):
                    transfer.check_members(archive)
        with patch.object(transfer, "MAX_UNPACKED_BYTES", 1):
            reader = transfer.BoundedReader(io.BytesIO(b"too much"))
            reader.remaining = 1
            with self.assertRaises(ValueError):
                reader.read(8)

    def packed_tar(self, entries):
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode="w") as archive:  # atomic-write: exempt in-memory archive, creates no file
            for name, contents in entries:
                member = tarfile.TarInfo(name)
                member.mode = 0o644
                member.size = len(contents)
                archive.addfile(member, io.BytesIO(contents))
        return buffer.getvalue()

    def deb(self, name):
        control = self.packed_tar([("control", f"Package: {name}\nVersion: 1\nArchitecture: all\nMaintainer: SeedDesk\nDescription: fixture\n".encode())])
        data = self.packed_tar([("usr/share/seeddesk/fixture", b"root policy")])
        result = bytearray(b"!<arch>\n")
        for member, payload in [("debian-binary", b"2.0\n"), ("control.tar.gz", gzip.compress(control)), ("data.tar.gz", gzip.compress(data))]:
            header = f"{member+'/':<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(payload):<10}`\n".encode()
            self.assertEqual(len(header), 60)
            result.extend(header)
            result.extend(payload)
            if len(payload) % 2:
                result.extend(b"\n")
        return bytes(result)

    def test_debian_archive_decodes_bounded_payload_and_requires_its_fixed_claim(self):
        path = self.directory / self.name
        atomic_file.write_bytes(path, self.deb("seeddesk-host-install"))
        self.assertEqual(transfer.check_debian(path), {"usr/share/seeddesk/fixture"})
        atomic_file.write_bytes(path, self.deb("different-root-package"))
        with self.assertRaises(ValueError):
            transfer.check_debian(path)
        atomic_file.write_bytes(path, b"!<arch>\ntruncated header")
        with self.assertRaises(ValueError):
            transfer.check_debian(path)

    def rpm(self, name, files, *, directories=()):
        sys.path.insert(0, str(ROOT / "root/scripts"))
        try:
            import host_rpm_package
        finally:
            sys.path.remove(str(ROOT / "root/scripts"))
        return host_rpm_package.build(name=name, version="2.0", release="sha256.fixture", architecture="noarch",
                                      summary="fixture", description="fixture", license="MIT", requires=["bash"],
                                      files=files, directories=directories)

    def test_rpm_archive_requires_its_fixed_claim_and_safe_payload_entries(self):
        path = self.directory / transfer.archive_names("dnf")[0]
        self.assertEqual(path.name, "seeddesk-host-install.rpm")
        atomic_file.write_bytes(path, self.rpm("seeddesk-host-install", [("usr/share/seeddesk/fixture", b"policy", 0o644)],
                                               directories=["usr/share/seeddesk"]))
        self.assertEqual(transfer.check_archive("dnf", path), {"usr/share/seeddesk", "usr/share/seeddesk/fixture"})
        atomic_file.write_bytes(path, self.rpm("different-root-package", [("usr/share/seeddesk/fixture", b"policy", 0o644)]))
        with self.assertRaisesRegex(ValueError, "fixed SeedDesk claim"):
            transfer.check_rpm(path)
        valid = self.rpm("seeddesk-host-install", [("usr/share/seeddesk/fixture", b"policy", 0o644)])
        for damaged in (valid[:200], b"\x00" * 96 + valid[96:], valid[:-40]):
            with self.subTest(length=len(damaged)):
                atomic_file.write_bytes(path, damaged)
                with self.assertRaises((ValueError, EOFError, lzma_error())):
                    transfer.check_rpm(path)

    def test_an_rpm_claim_of_dependencies_alone_has_an_empty_payload(self):
        # Fedora's development claim carries no files, only dependencies.
        path = self.directory / "seeddesk-host-development.rpm"
        atomic_file.write_bytes(path, self.rpm("seeddesk-host-development", []))
        self.assertEqual(transfer.check_archive("dnf", path), set())
        atomic_file.write_bytes(path, self.rpm("different-root-package", []))
        with self.assertRaisesRegex(ValueError, "fixed SeedDesk claim"):
            transfer.check_rpm(path)

    def test_pacman_archive_requires_the_fixed_claim_inside_pkginfo(self):
        import lzma
        path = self.directory / transfer.archive_names("pacman")[0]
        for name, valid in [("seeddesk-host-install", True), ("different-root-package", False)]:
            payload = self.packed_tar([(".PKGINFO", f"pkgname = {name}\npkgver = 1\n".encode()),
                                       ("usr/share/seeddesk/fixture", b"policy")])
            atomic_file.write_bytes(path, lzma.compress(payload))
            if valid:
                self.assertIn("usr/share/seeddesk/fixture", transfer.check_pacman(path))
            else:
                with self.assertRaises(ValueError):
                    transfer.check_pacman(path)
