"""The pure-Python RPM writer, read back by an independent minimal reader."""

import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

import hashlib
import lzma
import os
from pathlib import Path
import stat
import struct
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "root/scripts"))
import host_rpm_package as rpm

HEADER_MAGIC = b"\x8e\xad\xe8\x01\x00\x00\x00\x00"


def read_header(data, offset):
    """(tags, end): tag -> (type, values), checking the region and alignment."""
    if data[offset:offset + 8] != HEADER_MAGIC:
        raise AssertionError("header magic")
    count, size = struct.unpack(">2I", data[offset + 8:offset + 16])
    index = [struct.unpack(">4i", data[offset + 16 + 16 * i:offset + 32 + 16 * i]) for i in range(count)]
    store = data[offset + 16 + 16 * count:offset + 16 + 16 * count + size]
    region, kind, trailer_at, region_size = index[0]
    if kind != 7 or region_size != 16 or trailer_at != size - 16:
        raise AssertionError("region entry")
    trailer = struct.unpack(">4i", store[trailer_at:trailer_at + 16])
    if trailer != (region, 7, -16 * count, 16):
        raise AssertionError("region trailer")
    tags, end = {}, 0
    for tag, kind, at, items in index[1:]:
        if at < end:
            raise AssertionError("overlapping or unordered data")
        if at % {3: 2, 4: 4}.get(kind, 1):
            raise AssertionError(f"tag {tag} is misaligned")
        if kind == 3:
            values, end = list(struct.unpack(f">{items}H", store[at:at + 2 * items])), at + 2 * items
        elif kind == 4:
            values, end = list(struct.unpack(f">{items}I", store[at:at + 4 * items])), at + 4 * items
        elif kind == 7:
            values, end = store[at:at + items], at + items
        else:
            values, position = [], at
            for _ in range(items):
                stop = store.index(b"\0", position)
                values.append(store[position:stop].decode())
                position = stop + 1
            end = position
        if tag in tags:
            raise AssertionError(f"tag {tag} repeats")
        tags[tag] = (kind, values)
    return region, tags, offset + 16 + 16 * count + size


def read_package(data):
    if data[:4] != b"\xed\xab\xee\xdb" or len(data) < 96:
        raise AssertionError("lead magic")
    major, minor, kind, _arch = struct.unpack(">BBhh", data[4:10])
    name = data[10:76].rstrip(b"\0").decode()
    _os, signature_type = struct.unpack(">hh", data[76:80])
    region, signature, end = read_header(data, 96)
    padding = -(end - 96) % 8
    if data[end:end + padding] != b"\0" * padding:
        raise AssertionError("signature padding")
    start = end + padding
    main_region, main, payload_start = read_header(data, start)
    return SimpleRpm((major, minor, kind, signature_type, name), region, signature, main_region, main,
                     data[start:payload_start], data[payload_start:])


class SimpleRpm:
    def __init__(self, lead, region, signature, main_region, main, header, payload):
        self.lead, self.region, self.signature = lead, region, signature
        self.main_region, self.main, self.header, self.payload = main_region, main, header, payload

    def value(self, tag):
        return self.main[rpm.TAGS[tag]][1]


def cpio_entries(archive):
    entries, position = [], 0
    while True:
        assert archive[position:position + 6] == b"070701", "cpio magic"
        fields = [int(archive[position + 6 + 8 * i:position + 14 + 8 * i], 16) for i in range(13)]
        name_end = position + 110 + fields[11]
        name = archive[position + 110:name_end - 1].decode()
        data_start = name_end + (-name_end % 4)
        data = archive[data_start:data_start + fields[6]]
        position = data_start + fields[6] + (-(data_start + fields[6]) % 4)
        if name == "TRAILER!!!":
            assert position == len(archive), "data after the trailer"
            return entries
        entries.append((name, fields[0], fields[1], fields[2], fields[3], data))


ARGUMENTS = dict(
    name="seeddesk-host-install", version="2.0", release="sha256.0123abcd", architecture="x86_64",
    summary="SeedDesk install host requirements", description="Holds dnf dependencies.\nSecond line.",
    license="MIT",
    requires=["glibc", "pam-libs >= 1.4", "(pipewire-pulseaudio or  pulseaudio)", "zxing-cpp >= 2.2.1"],
    files=[("usr/share/seeddesk/policy.json", b"{}\n", 0o644),
           ("usr/lib/seeddesk/helper.py", b"print(1)\n", 0o755),
           ("usr/lib/systemd/system/sysinit.target.d/60.conf", b"[Unit]\n", 0o644)],
    directories=["usr/lib/seeddesk", "usr/share/seeddesk", "usr/lib/systemd/system/sysinit.target.d"],
    post="set -- configure\necho post\n", preun='[ "$1" -eq 0 ] || exit 0\n', postun='[ "$1" -eq 0 ] || exit 0\n',
)


class HostRpmPackageTests(unittest.TestCase):
    def setUp(self):
        self.data = rpm.build(**ARGUMENTS)
        self.package = read_package(self.data)

    def test_lead_and_signature_digests_cover_the_header_and_payload(self):
        major, minor, kind, signature_type, name = self.package.lead
        self.assertEqual((major, minor, kind, signature_type), (3, 0, 0, 5))
        self.assertEqual(name, "seeddesk-host-install-2.0-sha256.0123abcd")
        self.assertEqual(self.package.region, 62)
        signature = self.package.signature
        header, payload = self.package.header, self.package.payload
        self.assertEqual(signature[273], (6, [hashlib.sha256(header).hexdigest()]))
        self.assertEqual(signature[269], (6, [hashlib.sha1(header).hexdigest()]))
        self.assertEqual(signature[1004], (7, hashlib.md5(header + payload).digest()))
        self.assertEqual(signature[1000], (4, [len(header) + len(payload)]))
        archive = lzma.decompress(payload, format=lzma.FORMAT_XZ)
        self.assertEqual(signature[1007], (4, [len(archive)]))
        self.assertEqual(self.package.main_region, 63)
        self.assertEqual(self.package.value("PAYLOADSHA256"), [hashlib.sha256(payload).hexdigest()])
        self.assertEqual(self.package.value("PAYLOADSHA256ALT"), [hashlib.sha256(archive).hexdigest()])
        self.assertEqual(self.package.value("PAYLOADSHA256ALGO"), [8])
        self.assertEqual(self.package.main[rpm.TAGS["PAYLOADSHA256"]][0], 8)
        self.assertEqual([self.package.value(tag) for tag in ("PAYLOADFORMAT", "PAYLOADCOMPRESSOR")],
                         [["cpio"], ["xz"]])

    def test_header_describes_a_binary_root_owned_package(self):
        value = self.package.value
        self.assertEqual(value("NAME"), ["seeddesk-host-install"])
        self.assertEqual((value("VERSION"), value("RELEASE")), (["2.0"], ["sha256.0123abcd"]))
        self.assertEqual(value("SOURCERPM"), ["seeddesk-host-install-2.0-sha256.0123abcd.src.rpm"])
        self.assertEqual(value("BUILDTIME"), [0])
        self.assertEqual((value("OS"), value("ARCH")), (["linux"], ["x86_64"]))
        self.assertEqual(self.package.main[rpm.TAGS["SUMMARY"]][0], 9)
        self.assertEqual(self.package.main[100], (8, ["C"]))
        self.assertEqual(value("SIZE"), [3 + 9 + 7])
        self.assertEqual(value("PROVIDENAME"), ["seeddesk-host-install", "seeddesk-host-install(x86-64)"])
        self.assertEqual(value("PROVIDEVERSION"), ["2.0-sha256.0123abcd"] * 2)
        self.assertEqual(value("PROVIDEFLAGS"), [8, 8])
        noarch = read_package(rpm.build(**{**ARGUMENTS, "architecture": "noarch"}))
        self.assertEqual(noarch.value("PROVIDENAME"), ["seeddesk-host-install"])

    def test_requirements_keep_rich_dependencies_scriptlet_interpreters_and_rpmlib_features(self):
        value = self.package.value
        requires = list(zip(value("REQUIRENAME"), value("REQUIREFLAGS"), value("REQUIREVERSION")))
        rpmlib = (1 << 24) | 2 | 8
        self.assertEqual(requires, [
            ("(pipewire-pulseaudio or pulseaudio)", 0, ""),
            ("/bin/sh", 256 | 1024, ""), ("/bin/sh", 256 | 2048, ""), ("/bin/sh", 256 | 4096, ""),
            ("glibc", 0, ""), ("pam-libs", 12, "1.4"),
            ("rpmlib(CompressedFileNames)", rpmlib, "3.0.4-1"), ("rpmlib(FileDigests)", rpmlib, "4.6.0-1"),
            ("rpmlib(PayloadFilesHavePrefix)", rpmlib, "4.0-1"), ("rpmlib(PayloadIsXz)", rpmlib, "5.2-1"),
            ("rpmlib(RichDependencies)", rpmlib, "4.12.0-1"), ("zxing-cpp", 12, "2.2.1"),
        ])
        plain = read_package(rpm.build(**{**ARGUMENTS, "requires": ["glibc"], "post": None,
                                          "preun": None, "postun": None}))
        self.assertNotIn("rpmlib(RichDependencies)", plain.value("REQUIRENAME"))
        self.assertNotIn("/bin/sh", plain.value("REQUIRENAME"))
        self.assertNotIn(rpm.TAGS["POSTIN"], plain.main)
        for tag, text in (("POSTIN", ARGUMENTS["post"]), ("PREUN", ARGUMENTS["preun"]), ("POSTUN", ARGUMENTS["postun"])):
            self.assertEqual(value(tag), [text])
            self.assertEqual(value(tag + "PROG"), ["/bin/sh"])

    def test_payload_matches_the_compressed_file_list(self):
        value = self.package.value
        names = ["%s%s" % (value("DIRNAMES")[index], base)
                 for index, base in zip(value("DIRINDEXES"), value("BASENAMES"))]
        expected = sorted("/" + path for path in [*ARGUMENTS["directories"], *(f[0] for f in ARGUMENTS["files"])])
        self.assertEqual(names, expected)
        self.assertTrue(all(directory.endswith("/") for directory in value("DIRNAMES")))
        archive = lzma.decompress(self.package.payload, format=lzma.FORMAT_XZ)
        entries = cpio_entries(archive)
        self.assertEqual([entry[0] for entry in entries], ["." + name for name in names])
        contents = {"/" + path: (content, mode) for path, content, mode in ARGUMENTS["files"]}
        for position, (name, inode, mode, uid, gid, data) in enumerate(entries):
            path = name[1:]
            self.assertEqual(inode, value("FILEINODES")[position])
            self.assertEqual(mode, value("FILEMODES")[position])
            self.assertEqual((uid, gid), (0, 0))
            self.assertEqual(value("FILEUSERNAME")[position], "root")
            if path in contents:
                self.assertEqual(data, contents[path][0])
                self.assertEqual(mode, stat.S_IFREG | contents[path][1])
                self.assertEqual(value("FILEDIGESTS")[position], hashlib.sha256(data).hexdigest())
                self.assertEqual(value("FILESIZES")[position], len(data))
            else:
                self.assertEqual((mode, data), (stat.S_IFDIR | 0o755, b""))
                self.assertEqual(value("FILEDIGESTS")[position], "")
        self.assertEqual(value("FILEINODES"), list(range(1, len(names) + 1)))
        self.assertEqual(value("FILEDIGESTALGO"), [8])
        self.assertEqual(set(value("FILEMTIMES")), {0})

    def test_only_a_declared_changed_mode_is_left_out_of_verification(self):
        # rpm's own flag values: every check, and every check but RPMVERIFY_MODE (bit 6).
        everything, not_mode = 0xFFFFFFFF, 0xFFFFFFBF
        self.assertEqual(set(self.package.value("FILEVERIFYFLAGS")), {everything})
        changed = read_package(rpm.build(**ARGUMENTS, changed_modes=["usr/lib/seeddesk/helper.py"]))
        flags = dict(zip(changed.value("BASENAMES"), changed.value("FILEVERIFYFLAGS")))
        self.assertEqual(flags.pop("helper.py"), not_mode)
        self.assertEqual(set(flags.values()), {everything})
        self.assertEqual(changed.value("FILEMODES"), self.package.value("FILEMODES"))

    def test_output_is_deterministic_and_content_sensitive(self):
        self.assertEqual(rpm.build(**ARGUMENTS), self.data)
        changed = dict(ARGUMENTS, files=[("usr/share/seeddesk/policy.json", b"[]\n", 0o644)])
        self.assertNotEqual(rpm.build(**changed), self.data)
        reordered = dict(ARGUMENTS, files=list(reversed(ARGUMENTS["files"])),
                         directories=list(reversed(ARGUMENTS["directories"])))
        self.assertEqual(rpm.build(**reordered), self.data)

    def test_unsafe_or_ambiguous_inputs_are_refused(self):
        for override in (
            {"name": "-option"}, {"name": "two words"}, {"version": "1-2"}, {"release": ""},
            {"architecture": "x86 64"}, {"summary": "two\nlines"}, {"license": ""},
            {"files": [("/usr/lib/absolute", b"", 0o644)]},
            {"files": [("usr/lib/../escape", b"", 0o644)]},
            {"files": [("usr/lib/nul\0name", b"", 0o644)]},
            {"files": [("usr/lib/new\nline", b"", 0o644)]},
            {"files": [("usr/lib/setuid", b"", 0o4755)]},
            {"files": [("usr/lib/text", "not bytes", 0o644)]},
            {"files": [("usr/lib/a", b"", 0o644), ("usr/lib/a", b"", 0o644)]},
            {"directories": ["usr/lib/seeddesk", "usr/lib/seeddesk"]},
            {"directories": ["usr/share/seeddesk/policy.json"]},
            {"changed_modes": ["usr/lib/seeddesk/absent"]}, {"changed_modes": ["usr/lib/seeddesk"]},
            {"requires": ["(unbalanced or"]}, {"requires": ["(a b)"]}, {"requires": ["a >="]},
            {"requires": ["a => 1"]}, {"requires": ["(a or b) trailing"]}, {"requires": ["-o"]},
        ):
            with self.subTest(override=override), self.assertRaises(ValueError):
                rpm.build(**{**ARGUMENTS, **override})


if __name__ == "__main__":
    unittest.main()
