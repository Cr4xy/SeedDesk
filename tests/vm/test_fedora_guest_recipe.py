"""Offline tests for the Fedora 44 guest recipe using synthetic RPM fixtures, createrepo sqlite
indexes, and injected signature verification without touching the host or network; native acceptance
needs a Fedora 44 host.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import replace
import email.message
import gzip
import hashlib
import io
import json
from pathlib import Path
import sqlite3
import stat
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
import urllib.error

import atomic_file
import host_rpm_package
import release_signatures
from vm_acceptance import fedora_guest, guest_recipes, package_store as transport
from vm_acceptance.fedora_packages import boot, repodata, resolver, rpm, store

FINGERPRINT = fedora_guest.KEY.fingerprint
KEY = resolver.KeyPin(FINGERPRINT, "c" * 64)
SIGNATURE = b"authored header signature fixture"
SCHEMA = """
create table packages (pkgKey integer primary key, pkgId text, name text, arch text, version text, epoch text,
  release text, rpm_sourcerpm text, rpm_vendor text, location_href text, size_package integer, checksum_type text);
create table provides (name text, flags text, epoch text, version text, release text, pkgKey integer);
create table requires (name text, flags text, epoch text, version text, release text, pkgKey integer, pre boolean);
create table conflicts (name text, flags text, epoch text, version text, release text, pkgKey integer);
create table obsoletes (name text, flags text, epoch text, version text, release text, pkgKey integer);
create table files (name text, type text, pkgKey integer);
"""


def dependencies(values):
    result = []
    for value in values:
        if isinstance(value, rpm.Dependency):
            result.append(value)
        elif " " in value and not value.startswith("("):
            name, operator, version = value.split()
            result.append(rpm.Dependency(name, resolver.SENSES[operator], version))
        else:
            result.append(rpm.Dependency(value))
    return tuple(result)


def metadata(name, version="1.0", release="1.fc44", *, epoch=0, arch="x86_64", requires=(), provides=(),
             conflicts=(), obsoletes=(), files=(), vendor="Fedora Project"):
    return rpm.PackageMetadata(name, rpm.Evr(epoch, version, release), arch, f"{name}-{version}-{release}.src.rpm",
                               vendor, dependencies(provides), dependencies(requires), dependencies(conflicts),
                               dependencies(obsoletes), tuple(files))


def write_index(path: Path, packages) -> repodata.ReleaseIndex:
    database = sqlite3.connect(path)
    database.executescript(SCHEMA)
    for key, value in enumerate(packages, start=1):
        database.execute("insert into packages values (?,?,?,?,?,?,?,?,?,?,?,?)", (
            key, hashlib.sha256(value.nevra.encode()).hexdigest(), value.name, value.arch, value.evr.version,
            str(value.evr.epoch), value.evr.release, value.sourcerpm, value.vendor,
            f"Packages/{value.name[0].lower()}/{value.filename}", 1000 + key, "sha256"))
        for table, relations in (("provides", value.provides), ("requires", value.requires),
                                 ("conflicts", value.conflicts), ("obsoletes", value.obsoletes)):
            for relation in relations:
                evr = relation.evr
                row = (relation.name, repodata.SENSE_FLAGS.get(relation.sense), evr and str(evr.epoch),
                       evr and evr.version, evr and evr.release, key)
                if table == "requires":
                    database.execute("insert into requires values (?,?,?,?,?,?,0)", row)
                else:
                    database.execute(f"insert into {table} values (?,?,?,?,?,?)", row)
        for name in value.files:
            database.execute("insert into files values (?,?,?)", (name, "file", key))
    database.commit()
    database.close()
    return repodata.ReleaseIndex(path)


def host(value, digest=None):
    return resolver.HostPackage(value, digest or hashlib.sha256(("header " + value.nevra).encode()).hexdigest())


def signed(data: bytes, signature: bytes = SIGNATURE) -> bytes:
    """Give an assembled claim RPM the header-only signature Fedora's packages carry."""
    parsed = rpm.parse_header(data, rpm.LEAD_BYTES)
    main_start = parsed.end + (-parsed.end % 8)
    main = rpm.parse_header(data, main_start)
    header, payload = data[main.start:main.end], data[main.end:]
    sig = host_rpm_package._Header()
    sig.add(host_rpm_package.SIG_SHA256, host_rpm_package.STRING, hashlib.sha256(header).hexdigest())
    sig.add(host_rpm_package.SIG_SIZE, host_rpm_package.INT32, len(header) + len(payload))
    sig.add(rpm.SIG_RSAHEADER, host_rpm_package.BIN, signature)
    blob = sig.blob(host_rpm_package.HEADER_SIGNATURES)
    blob += b"\0" * (-len(blob) % 8)
    return data[:rpm.LEAD_BYTES] + blob + header + payload


def package_bytes(name="fixture", version="1.0", release="1.fc44", **kwargs) -> bytes:
    return host_rpm_package.build(
        name=name, version=version, release=release, architecture="x86_64", summary="fixture",
        description="An authored fixture package.", license="MIT", requires=kwargs.get("requires", ()),
        files=kwargs.get("files", (("usr/bin/" + name, b"#!/bin/sh\n", 0o755),)), directories=())


def verify(header: bytes, signature: bytes) -> None:
    if signature != SIGNATURE:
        raise store.StoreError("injected bad header signature")


class Response:
    def __init__(self, body, status=200):
        self.status = status
        self.headers = email.message.Message()
        self.headers["Content-Length"] = str(len(body))
        self.body = io.BytesIO(body)

    def read(self, count):
        return self.body.read(count)

    def close(self):
        pass


class Origins:
    def __init__(self):
        self.routes, self.calls = {}, []

    def __call__(self, url, timeout):
        self.calls.append(url)
        value = self.routes.get(url, 404)
        if isinstance(value, int):
            raise urllib.error.HTTPError(url, value, "fixture refusal", email.message.Message(), io.BytesIO())
        return Response(value)


CLOCK = transport.Clock(lambda: 1000.0, lambda seconds: None)


def _write_executable(path: Path, text: str) -> Path:
    atomic_file.write_text(path, text)
    path.chmod(0o755)
    return path


class _BytesResponse(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *error):
        return False


class _TempRootTestCase(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def write(self, data: bytes, name: str = "package.rpm") -> Path:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, data)
        return path


class VersionTests(unittest.TestCase):
    def test_version_order_is_rpms_including_tilde_caret_and_epochs(self):
        for left, right, order in (("1.0", "1.0", 0), ("2.10", "2.9", 1), ("1.0~rc1", "1.0", -1),
                                   ("1.0^git1", "1.0", 1), ("1.0^git1", "1.0.1", -1), ("1.0a", "1.0", 1),
                                   ("1.001", "1.1", 0), ("1.0.fc44", "1.0", 1), ("a", "1", -1)):
            with self.subTest(left=left, right=right):
                self.assertEqual(rpm.vercmp(left, right), order)
                self.assertEqual(rpm.vercmp(right, left), -order)
        self.assertGreater(rpm.compare_evr(rpm.Evr.parse("1:0.1-1"), rpm.Evr.parse("9-9")), 0)
        # A relation without a release matches every release of its version.
        self.assertEqual(rpm.compare_evr(rpm.Evr.parse("1.0"), rpm.Evr.parse("0:1.0-7.fc44")), 0)
        self.assertEqual(rpm.Evr.parse(":1.02-2.fc44"), rpm.Evr(0, "1.02", "2.fc44"))

    def test_relation_ranges_overlap_as_rpmds_compares_them(self):
        provide = rpm.Dependency("libfoo", rpm.SENSE_EQUAL, "1.2-1.fc44")
        for required, expected in (("libfoo >= 1.0", True), ("libfoo < 1.0", False), ("libfoo = 1.2", True),
                                   ("libfoo = 1.2-2.fc44", False), ("libfoo", True), ("libbar", False)):
            with self.subTest(required=required):
                self.assertEqual(rpm.overlaps(dependencies((required,))[0], provide), expected)

    def test_rich_dependencies_keep_parenthesized_names_and_conditions(self):
        parsed = resolver.parse_rich("(glibc-gconv-extra(x86-64) = 2.43-2.fc44 if redhat-rpm-config)")
        self.assertEqual(parsed[0], "if")
        self.assertEqual(parsed[1], rpm.Dependency("glibc-gconv-extra(x86-64)", rpm.SENSE_EQUAL, "2.43-2.fc44"))
        self.assertEqual(parsed[2], rpm.Dependency("redhat-rpm-config"))
        present = {"pipewire-pulseaudio"}
        satisfied = lambda value: value.name in present
        self.assertTrue(resolver.rich_satisfied(resolver.parse_rich("(pulseaudio or pipewire-pulseaudio)"), satisfied))
        self.assertTrue(resolver.rich_satisfied(parsed, satisfied))
        self.assertEqual(resolver.rich_needs(resolver.parse_rich("(a and (b or c))"), satisfied, lambda value: value.name == "c"),
                         [rpm.Dependency("a"), rpm.Dependency("c")])
        for text in ("(a b)", "(a and)", "(a and b or c)", "a"):
            with self.subTest(text=text), self.assertRaises(resolver.ResolutionError):
                resolver.parse_rich(text)


class PackageFileTests(_TempRootTestCase):
    def test_both_digests_and_the_header_signature_authenticate_every_byte(self):
        data = signed(package_bytes(requires=("glibc >= 2.43",)))
        package = rpm.read_package(self.write(data))
        self.assertEqual(package.signature, SIGNATURE)
        self.assertEqual(package.metadata.nevra, "fixture-0:1.0-1.fc44.x86_64")
        self.assertEqual(package.metadata.files, ("/usr/bin/fixture",))
        self.assertEqual(package.metadata.requires, (rpm.Dependency("glibc", rpm.SENSE_GREATER | rpm.SENSE_EQUAL, "2.43"),))
        self.assertEqual(package.header_sha256, hashlib.sha256(package.header_bytes).hexdigest())
        self.assertEqual((package.sha256, package.size), (hashlib.sha256(data).hexdigest(), len(data)))
        main = rpm.parse_header(data, package.header_range[0])
        for position, label in ((len(data) - 1, "payload"), (main.end - 2, "header")):
            corrupt = bytearray(data)
            corrupt[position] ^= 0xFF
            with self.subTest(label=label), self.assertRaisesRegex(rpm.PackageError, "digest"):
                rpm.read_package(self.write(bytes(corrupt), label))

    def test_an_unsigned_or_malformed_package_is_refused(self):
        with self.assertRaisesRegex(rpm.PackageError, "no OpenPGP header signature"):
            rpm.read_package(self.write(package_bytes()))
        for data in (b"not an rpm", signed(package_bytes())[:200]):
            with self.assertRaises(rpm.PackageError):
                rpm.read_package(self.write(data, "broken"))


class ResolverTests(_TempRootTestCase):
    def setUp(self):
        super().setUp()
        self.library = metadata("libsample", "2.0", provides=("libsample.so.2()(64bit)",))
        self.release = [
            metadata("libsample", "1.0", provides=("libsample.so.2()(64bit)",)),
            metadata("fixture", requires=("libsample.so.2()(64bit)", "/usr/bin/sh")),
            metadata("bash", "5.3", files=("/usr/bin/sh",), provides=("/bin/sh",)),
            metadata("image-tool", "1.0", requires=("libsample >= 1.0",)),
            metadata("kernel-core", "6.19.10", "300.fc44", provides=(resolver.INSTALL_ONLY,)),
        ]
        self.installed = resolver.InstalledDatabase((host(self.library),))
        self.bootstrap = (("bash", "0:5.3-1.fc44", "x86_64"), ("image-tool", "0:1.0-1.fc44", "x86_64"),
                          ("kernel-core", "0:6.19.10-300.fc44", "x86_64"))

    def index(self, packages=None, name="index.sqlite"):
        path = self.root / name
        index = (repodata.ReleaseIndex(path) if path.exists()
                 else write_index(path, self.release if packages is None else packages))
        self.addCleanup(index.close)
        return index

    def resolve(self, **kwargs):
        arguments = dict(installed=self.installed, host=resolver.capture_manifest(("libsample",), self.installed),
                         release=self.index(), release_index_sha256="d" * 64, bootstrap=self.bootstrap,
                         guest_packages=("fixture",), key=KEY, recipe_identity={"case": "fixture"})
        arguments.update(kwargs)
        return resolver.resolve(**arguments)

    def test_exact_host_builds_win_the_release_fills_gaps_and_the_image_stays(self):
        plan = self.resolve()
        self.assertEqual({value.metadata.nevra: value.host for value in plan.packages},
                         {"libsample-0:2.0-1.fc44.x86_64": True, "fixture-0:1.0-1.fc44.x86_64": False})
        self.assertEqual(plan.expected(), {
            "bash": "bash-0:5.3-1.fc44.x86_64", "fixture": "fixture-0:1.0-1.fc44.x86_64",
            "image-tool": "image-tool-0:1.0-1.fc44.x86_64", "kernel-core": "kernel-core-0:6.19.10-300.fc44.x86_64",
            "libsample": "libsample-0:2.0-1.fc44.x86_64"})
        self.assertEqual(plan.header_pins(), {"libsample": self.installed.packages[0].header_sha256})
        release = [value for value in plan.packages if not value.host][0]
        self.assertEqual(release.location, "Packages/f/fixture-1.0-1.fc44.x86_64.rpm")
        self.assertEqual(plan.vm_image, self.resolve().vm_image)

    def test_a_reviewed_rebuild_pins_every_binary_of_its_source_by_name_and_version(self):
        plan = self.resolve(exact_sources={"fixture": "fixture-1.0-1.fc44.src.rpm"})
        self.assertEqual(plan.expected()["fixture"], "fixture-0:1.0-1.fc44.x86_64")
        # A newer build of the source refuses rather than replacing the reviewed one.
        with self.assertRaisesRegex(resolver.ResolutionError,
                                    "fixture 0:1.0-1.fc44 is built from fixture-1.0-1.fc44.src.rpm, "
                                    "not fixture-0.9-1.fc44.src.rpm"):
            self.resolve(exact_sources={"fixture": "fixture-0.9-1.fc44.src.rpm"})
        self.assertEqual(resolver.source_name("cups-2.4.19-3.fc44.src.rpm"), "cups")
        self.assertEqual(resolver.source_name("python3-cups-2.0.4-1.fc44.src.rpm"), "python3-cups")

    def test_image_additions_join_the_image_identity_without_replacing_the_plan(self):
        plain = self.resolve()
        added = self.resolve(image_additions={"native_printing": {"profile": "fixture"}})
        self.assertEqual(added.image_identity_document(),
                         {**plain.image_identity_document(), "native_printing": {"profile": "fixture"}})
        self.assertNotEqual(added.vm_image, plain.vm_image)
        with self.assertRaisesRegex(resolver.ResolutionError, "would replace the package plan"):
            self.resolve(image_additions={"packages": []}).image_identity_document()

    def test_origins_name_the_tree_its_archive_and_kojis_signed_copy(self):
        candidate = self.resolve().packages[1]
        self.assertEqual(fedora_guest.ORIGINS.urls(candidate, fedora_guest.KEY), (
            "https://dl.fedoraproject.org/pub/fedora/linux/updates/44/Everything/x86_64/Packages/l/libsample-2.0-1.fc44.x86_64.rpm",
            "https://dl.fedoraproject.org/pub/archive/fedora/linux/updates/44/Everything/x86_64/Packages/l/libsample-2.0-1.fc44.x86_64.rpm",
            "https://kojipkgs.fedoraproject.org/packages/libsample/2.0/1.fc44/data/signed/6d9f90a6/x86_64/libsample-2.0-1.fc44.x86_64.rpm",
            "https://codecs.fedoraproject.org/openh264/44/x86_64/Packages/l/libsample-2.0-1.fc44.x86_64.rpm"))
        release = self.resolve().packages[0]
        self.assertEqual(fedora_guest.ORIGINS.urls(release, fedora_guest.KEY), (
            "https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/os/Packages/f/fixture-1.0-1.fc44.x86_64.rpm",
            "https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Everything/x86_64/os/Packages/f/fixture-1.0-1.fc44.x86_64.rpm",
            "https://kojipkgs.fedoraproject.org/packages/fixture/1.0/1.fc44/data/signed/6d9f90a6/x86_64/fixture-1.0-1.fc44.x86_64.rpm"))

    def test_a_host_change_gives_a_new_image_and_refuses_the_old_plan(self):
        plan = self.resolve()
        upgraded = resolver.InstalledDatabase((host(self.library, "e" * 64),))
        changed = self.resolve(installed=upgraded, host=resolver.capture_manifest(("libsample",), upgraded))
        self.assertNotEqual(plan.vm_image, changed.vm_image)
        with self.assertRaisesRegex(resolver.ResolutionError, "changed after guest planning"):
            plan.require_same_host(changed.host)
        self.assertNotEqual(plan.vm_image, self.resolve(recipe_identity={"case": "other"}).vm_image)

    def test_installed_kernels_and_foreign_vendors_never_replace_release_builds(self):
        newer_kernel = metadata("kernel-core", "6.20.1", "200.fc44", provides=(resolver.INSTALL_ONLY,))
        foreign = metadata("fixture", "9.0", vendor="Another Vendor")
        installed = resolver.InstalledDatabase((host(self.library), host(newer_kernel), host(foreign)))
        plan = self.resolve(installed=installed, host=resolver.capture_manifest(("libsample",), installed))
        self.assertEqual(plan.expected()["kernel-core"], "kernel-core-0:6.19.10-300.fc44.x86_64")
        self.assertEqual(plan.expected()["fixture"], "fixture-0:1.0-1.fc44.x86_64")

    def test_missing_foreign_or_older_exact_host_builds_refuse_by_name_and_version(self):
        with self.assertRaisesRegex(resolver.ResolutionError, "declared library provider absent is not installed"):
            resolver.capture_manifest(("absent",), self.installed)
        foreign = resolver.InstalledDatabase((host(replace(self.library, vendor="Another Vendor")),))
        with self.assertRaisesRegex(resolver.ResolutionError, "exact host package libsample 0:2.0-1.fc44 cannot be served"):
            self.resolve(installed=foreign, host=resolver.capture_manifest(("libsample",), foreign))
        older = metadata("image-tool", "0.5", provides=("libsample.so.2()(64bit)",))
        downgrade = resolver.InstalledDatabase((host(self.library), host(older)))
        with self.assertRaisesRegex(resolver.ResolutionError, "would downgrade base image"):
            self.resolve(installed=downgrade, host=resolver.capture_manifest(("libsample", "image-tool"), downgrade))
        missing = self.release + [metadata("needy", requires=("libabsent.so.1()(64bit)",))]
        with self.assertRaisesRegex(resolver.ResolutionError, "libabsent.so.1"):
            self.resolve(release=self.index(missing, "missing.sqlite"), guest_packages=("needy",))

    def test_an_updated_hosts_lacking_packages_come_from_updates_at_its_builds(self):
        # The Cloud image's dracut-config-generic pins exactly the image's
        # dracut; an updated host's closure carries its newer dracut, and only
        # the updates repository has the matching subpackage build.
        newer = metadata("dracut", "2.0")
        installed = resolver.InstalledDatabase((host(self.library), host(newer)))
        release = self.index(self.release + [
            metadata("dracut", "1.0"), metadata("dracut-config-generic", requires=("dracut = 0:1.0-1.fc44",))],
            "pinned-release.sqlite")
        updates = self.index([metadata("dracut-config-generic", "2.0", requires=("dracut = 0:2.0-1.fc44",))],
                             "pinned-updates.sqlite")
        arguments = dict(installed=installed, release=release,
                         host=resolver.capture_manifest(("libsample", "dracut"), installed),
                         bootstrap=(*self.bootstrap, ("dracut", "0:1.0-1.fc44", "x86_64"),
                                    ("dracut-config-generic", "0:1.0-1.fc44", "x86_64")))
        with self.assertRaisesRegex(resolver.ResolutionError, "dracut = 0:1.0-1.fc44 of dracut-config-generic"):
            self.resolve(**arguments)
        plan = self.resolve(**arguments, updates=updates)
        self.assertEqual(plan.expected()["dracut"], "dracut-0:2.0-1.fc44.x86_64")
        self.assertEqual(plan.expected()["dracut-config-generic"], "dracut-config-generic-0:2.0-1.fc44.x86_64")
        chosen = {value.metadata.name: value for value in plan.packages}["dracut-config-generic"]
        self.assertEqual((chosen.tree, chosen.host, chosen.location),
                         ("updates", False, "Packages/d/dracut-config-generic-2.0-1.fc44.x86_64.rpm"))
        self.assertEqual(chosen.identity()["tree"], "updates")
        self.assertEqual(len(chosen.identity()["sha256"]), 64)
        self.assertEqual(fedora_guest.ORIGINS.urls(chosen, fedora_guest.KEY), (
            "https://dl.fedoraproject.org/pub/fedora/linux/updates/44/Everything/x86_64/Packages/d/dracut-config-generic-2.0-1.fc44.x86_64.rpm",
            "https://dl.fedoraproject.org/pub/archive/fedora/linux/updates/44/Everything/x86_64/Packages/d/dracut-config-generic-2.0-1.fc44.x86_64.rpm",
            "https://kojipkgs.fedoraproject.org/packages/dracut-config-generic/2.0/1.fc44/data/signed/6d9f90a6/x86_64/dracut-config-generic-2.0-1.fc44.x86_64.rpm"))
        hosted = {value.metadata.name: value for value in plan.packages}["dracut"]
        self.assertNotIn("tree", hosted.identity())

    def test_a_guest_package_the_host_lacks_takes_the_build_its_private_libraries_match(self):
        # The guest's samba links the host's newer samba libraries by a
        # private, versioned symbol set, which the release build predates.
        libraries = metadata("samba-client-libs", "2.0", provides=("libsmb-private.so(SAMBA_2.0)(64bit)",))
        installed = resolver.InstalledDatabase((host(self.library), host(libraries)))
        release = self.index(self.release + [
            metadata("samba", requires=("libsmb-private.so(SAMBA_1.0)(64bit)",)),
            metadata("samba-client-libs", provides=("libsmb-private.so(SAMBA_1.0)(64bit)",))], "samba-release.sqlite")
        updates = self.index([metadata("samba", "2.0", requires=("libsmb-private.so(SAMBA_2.0)(64bit)",))],
                             "samba-updates.sqlite")
        arguments = dict(installed=installed, release=release, guest_packages=("fixture", "samba"),
                         host=resolver.capture_manifest(("libsample", "samba-client-libs"), installed))
        with self.assertRaisesRegex(resolver.ResolutionError, "SAMBA_1.0.* of samba has no unique compatible provider"):
            self.resolve(**arguments)
        plan = self.resolve(**arguments, updates=updates)
        self.assertEqual(plan.expected()["samba"], "samba-0:2.0-1.fc44.x86_64")
        self.assertEqual(plan.expected()["samba-client-libs"], libraries.nevra)

    def test_an_alternative_the_image_already_provides_keeps_the_images_choice(self):
        # fedora-release-common needs one fedora-release-identity at its own
        # build. The Workstation host has the workstation identity at that
        # build; the Cloud image keeps its cloud identity, updated to match.
        common = metadata("fedora-release-common", "2.0", requires=("fedora-release-identity = 0:2.0-1.fc44",))
        workstation = metadata("fedora-release-identity-workstation", "2.0",
                               provides=("fedora-release-identity = 0:2.0-1.fc44",),
                               conflicts=("fedora-release-identity",))
        installed = resolver.InstalledDatabase((host(self.library), host(common), host(workstation)))
        cloud = lambda version: metadata("fedora-release-identity-cloud", version,  # noqa: E731
                                         provides=(f"fedora-release-identity = 0:{version}-1.fc44",),
                                         conflicts=("fedora-release-identity",))
        release = self.index(self.release + [
            metadata("fedora-release-common", requires=("fedora-release-identity = 0:1.0-1.fc44",)), cloud("1.0")],
            "identity-release.sqlite")
        updates = self.index([cloud("2.0")], "identity-updates.sqlite")
        plan = self.resolve(installed=installed, release=release, updates=updates,
                            host=resolver.capture_manifest(("libsample", "fedora-release-common"), installed),
                            bootstrap=(*self.bootstrap, ("fedora-release-common", "0:1.0-1.fc44", "x86_64"),
                                       ("fedora-release-identity-cloud", "0:1.0-1.fc44", "x86_64")))
        self.assertEqual(plan.expected()["fedora-release-identity-cloud"],
                         "fedora-release-identity-cloud-0:2.0-1.fc44.x86_64")
        self.assertNotIn("fedora-release-identity-workstation", plan.expected())
        self.assertEqual([value.metadata.name for value in plan.host], ["fedora-release-common", "libsample"])

    def test_an_image_package_whose_exclusive_alternative_the_host_carries_is_swapped_out(self):
        # The Cloud image ships the full libcurl; a Workstation host's closure
        # carries libcurl-minimal, which conflicts with what both provide.
        minimal = metadata("libcurl-minimal", "2.0", provides=("libcurl(x86-64) = 0:2.0-1.fc44",),
                           conflicts=("libcurl(x86-64)",))
        installed = resolver.InstalledDatabase((host(self.library), host(minimal)))
        release = self.index(self.release + [
            metadata("libcurl", provides=("libcurl(x86-64) = 0:1.0-1.fc44",)),
            metadata("curl", requires=("libcurl(x86-64) >= 0:1.0",))], "curl-release.sqlite")
        updates = self.index([metadata("libcurl", "2.0", provides=("libcurl(x86-64) = 0:2.0-1.fc44",))],
                             "curl-updates.sqlite")
        bootstrap = (*self.bootstrap, ("libcurl", "0:1.0-1.fc44", "x86_64"), ("curl", "0:1.0-1.fc44", "x86_64"))
        plan = self.resolve(installed=installed, release=release, updates=updates, bootstrap=bootstrap,
                            host=resolver.capture_manifest(("libsample", "libcurl-minimal"), installed))
        self.assertEqual(plan.removed, ("libcurl",))
        self.assertNotIn("libcurl", plan.expected())
        self.assertEqual(plan.expected()["libcurl-minimal"], minimal.nevra)
        self.assertEqual(plan.expected()["curl"], "curl-0:1.0-1.fc44.x86_64")
        self.assertEqual(plan.identity_document()["removed"], ["libcurl"])
        # A package the plan requests is never swapped out: both stay, and
        # the conflict refuses.
        with self.assertRaisesRegex(resolver.ResolutionError, "libcurl-minimal conflicts with libcurl"):
            self.resolve(installed=installed, release=release, updates=updates, bootstrap=bootstrap,
                         host=resolver.capture_manifest(("libsample", "libcurl-minimal"), installed),
                         guest_packages=("fixture", "libcurl"))
        self.assertNotIn("removed", self.resolve().identity_document())

    def test_updates_never_replace_the_image_kernel_and_the_newest_build_wins(self):
        updates = self.index([
            metadata("kernel-core", "6.20.1", "200.fc44", provides=(resolver.INSTALL_ONLY,)),
            metadata("fixture", "1.5"), metadata("fixture", "1.2")], "kernel-updates.sqlite")
        plan = self.resolve(updates=updates)
        self.assertEqual(plan.expected()["kernel-core"], "kernel-core-0:6.19.10-300.fc44.x86_64")
        self.assertEqual(plan.expected()["fixture"], "fixture-0:1.5-1.fc44.x86_64")
        # The host's own build still comes first.
        self.assertEqual(plan.expected()["libsample"], self.library.nevra)

    def test_ambiguous_providers_refuse_unless_the_recipe_names_one(self):
        packages = self.release + [metadata("player", requires=("libjack.so.0()(64bit)",)),
                                   metadata("jack-one", provides=("libjack.so.0()(64bit)",)),
                                   metadata("jack-two", provides=("libjack.so.0()(64bit)",))]
        index = self.index(packages, "jack.sqlite")
        with self.assertRaisesRegex(resolver.ResolutionError, "no unique compatible provider: jack-one, jack-two"):
            self.resolve(release=index, guest_packages=("player",))
        plan = self.resolve(release=index, guest_packages=("player", "jack-two"))
        self.assertIn("jack-two", plan.expected())
        self.assertNotIn("jack-one", plan.expected())

    def test_rich_conditions_conflicts_and_replacements_are_checked(self):
        packages = self.release + [
            metadata("portal", requires=("(portal-gtk if gtk3)",)), metadata("gtk3"), metadata("portal-gtk"),
            metadata("audio", requires=("(pulse or pipewire-pulse)",)), metadata("pipewire-pulse"), metadata("pulse")]
        plan = self.resolve(release=self.index(packages, "rich.sqlite"), guest_packages=("portal", "gtk3", "audio",
                                                                                         "pipewire-pulse"))
        self.assertIn("portal-gtk", plan.expected())
        self.assertNotIn("pulse", plan.expected())
        conflicting = self.release + [metadata("a", conflicts=("b",)), metadata("b")]
        with self.assertRaisesRegex(resolver.ResolutionError, "a conflicts with b"):
            self.resolve(release=self.index(conflicting, "conflict.sqlite"), guest_packages=("a", "b"))
        replacing = self.release + [metadata("new-tool", obsoletes=("image-tool < 2",))]
        with self.assertRaisesRegex(resolver.ResolutionError, "would replace image-tool"):
            self.resolve(release=self.index(replacing, "obsolete.sqlite"), guest_packages=("new-tool",))

    def test_installed_database_rows_are_parsed_strictly(self):
        text = "".join((
            "@\tlibsample\t0\t2.0\t1.fc44\tx86_64\tlibsample-2.0-1.fc44.src.rpm\tFedora Project\t" + "a" * 64 + "\n",
            "R\t/usr/libexec/helper\t0\t\n", "R\trpmlib(PayloadIsZstd)\t16777226\t5.4.18-1\n",
            "P\tlibsample.so.2()(64bit)\t0\t\n", "P\tlibsample(x86-64)\t8\t2.0-1.fc44\n",
            "F\t/usr/lib64/libsample.so.2\n", "F\t/usr/bin/sample\n",
            "@\thelper\t0\t1\t1.fc44\tnoarch\thelper-1-1.fc44.src.rpm\tFedora Project\t" + "b" * 64 + "\n",
            "F\t/usr/libexec/helper\n",
            "@\tlibsample\t0\t2.0\t1.fc44\ti686\tlibsample-2.0-1.fc44.src.rpm\tFedora Project\t" + "c" * 64 + "\n",
            "@\tgpg-pubkey\t0\t6d9f90a6\t1\t(none)\t(none)\t(none)\t(none)\n"))
        installed = resolver.parse_installed(text)
        self.assertEqual([value.metadata.nevra for value in installed.packages],
                         ["helper-0:1-1.fc44.noarch", "libsample-0:2.0-1.fc44.x86_64"])
        self.assertEqual(installed.packages[1].metadata.files, ("/usr/bin/sample",))
        self.assertEqual(installed.packages[1].metadata.requires, (rpm.Dependency("/usr/libexec/helper"),))
        self.assertEqual([value.metadata.name for value in resolver.capture_manifest(("libsample",), installed)],
                         ["helper", "libsample"])
        for broken in ("X\tunknown\n", "@\tshort\n", "R\torphan\t0\t\n"):
            with self.subTest(broken=broken), self.assertRaises(resolver.ResolutionError):
                resolver.parse_installed(broken)

    def test_the_rpmdb_query_is_fixed_and_its_parents_must_be_protected(self):
        calls = []

        def run(command, **kwargs):
            calls.append((command, kwargs))
            return subprocess.CompletedProcess(command, 0, b"", b"")
        resolver.read_installed(self.root, run=run, require_root_owner=False)
        self.assertEqual(calls[0][0], ["/usr/bin/rpm", "--dbpath", str(self.root), "-qa", "--queryformat",
                                       resolver.QUERY_FORMAT])
        self.assertEqual((calls[0][1]["cwd"], calls[0][1]["env"]["LC_ALL"]), ("/", "C"))
        with self.assertRaisesRegex(resolver.ResolutionError, "untrusted parent"):
            resolver.read_installed(self.root, run=run)
        # Inside a sealed user namespace, unmapped root-owned system components report overflowuid while `/` is
        # the sandbox's own root; mapped overflowuid or writable modes must still be refused.
        self.assertTrue(resolver._immutable_root_owner(0, 65534, "1000 1000 1\n"))
        self.assertTrue(resolver._immutable_root_owner(65534, 65534, "1000 1000 1\n"))
        self.assertFalse(resolver._immutable_root_owner(65534, 65534, "0 0 4294967295\n"))
        self.assertFalse(resolver._immutable_root_owner(1000, 65534, "1000 1000 1\n"))
        self.assertFalse(resolver._immutable_root_owner(65534, 65534, None))
        fake_db = Path("/usr/lib/sysimage/rpm")
        fake_entry = fake_db / "rpmdb.sqlite"
        def fake_lstat(path):
            if path == Path("/"):
                return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=1000)
            if path == fake_entry:
                return SimpleNamespace(st_mode=stat.S_IFREG | 0o644, st_uid=65534)
            return SimpleNamespace(st_mode=stat.S_IFDIR | 0o755, st_uid=65534)
        with mock.patch.object(resolver, "_root_owner_context", return_value=(65534, "1000 1000 1\n")), \
             mock.patch.object(Path, "lstat", fake_lstat), \
             mock.patch.object(Path, "iterdir", return_value=iter([fake_entry])):
            resolver.read_installed(fake_db, run=run)
        failing = lambda command, **kwargs: subprocess.CompletedProcess(command, 1, b"", b"error: rpmdb")
        with self.assertRaisesRegex(resolver.ResolutionError, "query failed"):
            resolver.read_installed(self.root, run=failing, require_root_owner=False)

    def test_library_needs_resolve_through_the_profile_and_gaps_refuse(self):
        class Requirements:
            def __init__(self, backend="dnf"):
                self.backend = backend

            def names_for_needs(self, needs):
                need = tuple(needs)[0]
                if need == "gap":
                    raise ValueError("host need gap is unavailable: fixture")
                return () if need == "not-applicable" else ("lib" + need,)
        self.assertEqual(fedora_guest.provider_names(Requirements(), ("one", "not-applicable", "two")),
                         ("libone", "libtwo"))
        with self.assertRaisesRegex(resolver.ResolutionError, "declared library need gap has no Fedora provider"):
            fedora_guest.provider_names(Requirements(), ("one", "gap"))
        with self.assertRaisesRegex(resolver.ResolutionError, "dnf"):
            fedora_guest.provider_names(Requirements("pacman"), ("one",))


class StoreTests(_TempRootTestCase):
    def setUp(self):
        super().setUp()
        self.data = signed(package_bytes())
        self.package = rpm.read_package(self.write(self.data, "source.rpm"))
        self.origins = Origins()
        self.target = "/fedora/" + "f" * 64 + "/seeddesk/Packages/fixture-1.0-1.fc44.x86_64.rpm"
        self.first = "https://updates.fixture/fixture-1.0-1.fc44.x86_64.rpm"
        self.second = "https://koji.fixture/signed/fixture-1.0-1.fc44.x86_64.rpm"

    def resource(self, **pins):
        pins = pins or {"header_sha256": self.package.header_sha256}
        return store.Resource(self.target, (self.first, self.second), "fixture-0:1.0-1.fc44.x86_64", **pins)

    def store(self, *resources, generated=(), verifier=verify):
        config = store.StoreConfig(self.root / "store", resources, KEY, self.root / "key.asc",
                                   generated=generated, log=self.root / "events.log")
        return store.Store(config, verifier, opener=self.origins, clock=CLOCK)

    def events(self):
        return [json.loads(line)["event"] for line in (self.root / "events.log").read_text().splitlines()]

    def test_a_host_build_comes_from_a_later_origin_and_is_reused_offline(self):
        self.origins.routes[self.second] = self.data
        instance = self.store(self.resource())
        path, package = instance.package(self.resource())
        self.assertEqual((path.read_bytes(), package.header_sha256), (self.data, self.package.header_sha256))
        self.assertEqual(self.origins.calls, [self.first, self.second])
        self.origins.routes.clear()
        self.assertEqual(instance.package(self.resource())[0].read_bytes(), self.data)
        self.assertEqual(self.events(), ["incomplete", "stored", "hit"])
        self.assertIn('"origin_kind": "fallback"', (self.root / "events.log").read_text())

    def test_wrong_unsigned_or_badly_signed_bytes_are_never_published(self):
        other = signed(package_bytes(version="1.1"))
        for label, data, expected in (("other build", other, "not the host's exact installed build"),
                                      ("unsigned", package_bytes(), "no OpenPGP header signature"),
                                      ("bad signature", signed(package_bytes(), b"forged"), "bad header signature")):
            with self.subTest(label=label):
                self.origins.routes = {self.first: data, self.second: data}
                with self.assertRaisesRegex(store.StoreError, "no Fedora origin still serves exact package "
                                            "fixture-0:1.0-1.fc44.x86_64") as raised:
                    self.store(self.resource()).package(self.resource())
                self.assertIn(expected, str(raised.exception))
                self.assertFalse(any((self.root / "store/objects").rglob("data")))

    def test_a_release_record_also_binds_the_whole_file(self):
        resource = self.resource(sha256=self.package.sha256, size=self.package.size)
        self.origins.routes[self.first] = self.data
        self.assertEqual(self.store(resource).package(resource)[1].sha256, self.package.sha256)
        wrong = self.resource(sha256="0" * 64, size=self.package.size)
        with self.assertRaisesRegex(store.StoreError, "release repository record"):
            self.store(wrong).package(wrong)

    def test_the_curated_repository_is_generated_pinned_and_served_with_the_packages(self):
        resource = self.resource()
        self.origins.routes[self.first] = self.data
        instance = self.store(resource)
        generated = instance.prepare_repository("/fedora/" + "f" * 64 + "/seeddesk",
                                                [(resource, instance.package(resource)[1])])
        files = repodata.curated_repository([(self.package, "Packages/fixture-1.0-1.fc44.x86_64.rpm")])
        self.assertEqual([value.target.rsplit("/", 2)[-2:] for value in generated],
                         [name.split("/") for name in sorted(files)])
        primary = gzip.decompress(files[[name for name in files if name.endswith("primary.xml.gz")][0]]).decode()
        self.assertIn(f'<checksum type="sha256" pkgid="YES">{self.package.sha256}</checksum>', primary)
        self.assertIn('<location href="Packages/fixture-1.0-1.fc44.x86_64.rpm"/>', primary)
        self.assertIn('<rpm:entry name="fixture" flags="EQ" epoch="0" ver="1.0" rel="1.fc44"/>', primary)
        self.assertIn("<file>/usr/bin/fixture</file>", primary)
        self.assertIn(hashlib.sha256(files[[name for name in files if name.endswith(".gz")][0]]).hexdigest(),
                      files["repodata/repomd.xml"].decode())
        serving = self.store(resource, generated=generated)
        connection = store.Connection(serving)
        for target, status in ((generated[1].target, b"200"), (resource.target, b"200"),
                               (resource.target.replace("/fixture-", "/%66ixture-"), b"200"),
                               ("/fedora/" + "f" * 64 + "/seeddesk/Packages/other.rpm", b"404")):
            output = []
            connection.answer(transport.Request("GET", target, {}, False), transport.Client(output.append))
            self.assertEqual(output[0].split(b"\r\n")[0].split(b" ")[1], status)
        with self.assertRaises(ValueError):
            connection.prefetch((generated[0].target,))

    def test_the_serving_manifest_round_trips_one_exact_allowlist(self):
        generated = (store.Generated("/fedora/" + "f" * 64 + "/seeddesk/repodata/repomd.xml", "1" * 64, 10),)
        config = store.StoreConfig(self.root / "store", (self.resource(),), KEY, self.root / "key.asc",
                                   generated=generated, log=self.root / "log",
                                   external=(("2" * 64, "https://external.fixture/file.zip"),))
        command = store.serve_command(config=config, manifest=self.root / "manifest.json")
        self.assertEqual(command[1:], [str(Path(store.__file__).resolve().parents[2] / "fedora_package_store_server.py"),
                                       "--config", str(self.root / "manifest.json")])
        self.assertEqual(store.read_config(self.root / "manifest.json"), config)
        for invalid in (dict(target="/arch/x.rpm"), dict(origins=("http://plain.fixture/fixture-1.0-1.fc44.x86_64.rpm",)),
                        dict(origins=("https://other.fixture/other.rpm",)), dict(header_sha256=None)):
            with self.subTest(invalid=invalid), self.assertRaises((store.StoreError, rpm.PackageError)):
                replace(self.resource(), **invalid)

    def test_only_the_pinned_fedora_key_may_sign(self):
        key = b"authored public key fixture"
        pin = resolver.KeyPin(FINGERPRINT, hashlib.sha256(key).hexdigest())
        status = {"value": b""}

        def run(command, **kwargs):
            return subprocess.CompletedProcess(command, 0, status["value"] if "--verify" in command else b"", b"")
        verifier = store.SignatureVerifier(self.root / "home", pin, key, run=run)
        status["value"] = f"[GNUPG:] GOODSIG X\n[GNUPG:] VALIDSIG {FINGERPRINT} 2026-01-01 1 0 4 0 1 8 00 {FINGERPRINT}\n".encode()
        verifier(b"header", SIGNATURE)
        other = "B" * 40
        for value in (f"[GNUPG:] VALIDSIG {other} 2026-01-01 1 0 4 0 1 8 00 {other}\n".encode(),
                      b"[GNUPG:] BADSIG X\n", b"[GNUPG:] ERRSIG X\n[GNUPG:] NO_PUBKEY X\n",
                      f"[GNUPG:] EXPKEYSIG X\n[GNUPG:] VALIDSIG {FINGERPRINT} 2026-01-01 1 0 4 0 1 8 00 {FINGERPRINT}\n".encode()):
            status["value"] = value
            with self.subTest(status=value), self.assertRaisesRegex(store.StoreError, "pinned Fedora key"):
                verifier(b"header", SIGNATURE)
        with self.assertRaisesRegex(store.StoreError, "disagrees with its pin"):
            store.SignatureVerifier(self.root / "other", pin, b"unpinned key", run=run)


class BootTests(_TempRootTestCase):
    RELEASE = "6.19.10-300.fc44.x86_64"

    def setUp(self):
        super().setUp()
        self.kernel = b"authored kernel image"
        self.add(f"/usr/lib/modules/{self.RELEASE}/vmlinuz", self.kernel)
        self.add(f"/usr/lib/modules/{self.RELEASE}/modules.builtin",
                 b"kernel/drivers/block/virtio_blk.ko\nkernel/fs/btrfs/btrfs.ko\n")
        self.add(f"/boot/vmlinuz-{self.RELEASE}", self.kernel)
        self.add(f"/boot/initramfs-{self.RELEASE}.img", b"authored initramfs")
        (self.root / "run").mkdir()
        self.entry(f"/boot/vmlinuz-{self.RELEASE}", f"/boot/initramfs-{self.RELEASE}.img")
        self.listing = f"Image: initramfs\n-rw-r--r-- 1 root root 1 Jan 1 usr/lib/modules/{self.RELEASE}/modules.dep\n"
        self.owner = "kernel-core\n"
        self.calls = []

    def add(self, name, data):
        return self.write(data, name.lstrip("/"))

    def entry(self, kernel, initrd, name=None):
        self.add(f"/boot/loader/entries/{name or 'machine-' + self.RELEASE}.conf", (
            f"title Fedora Linux ({self.RELEASE}) 44 (Cloud Edition)\nversion {self.RELEASE}\nlinux {kernel}\n"
            f"initrd {initrd}\noptions root=UUID=fixture ro rootflags=subvol=root\n").encode())

    def execute(self, command, **kwargs):
        self.calls.append(command)
        output = self.listing if command[0] == "/usr/bin/lsinitrd" else self.owner
        return subprocess.CompletedProcess(command, 0, output, "")

    def discover(self):
        return boot.discover_boot_files(self.root, self.RELEASE, run=self.execute, require_root_owner=False)

    def test_the_running_kernels_entry_names_exact_boot_files(self):
        kernel, initrd = self.discover()
        self.assertEqual((kernel, initrd), (self.root / f"boot/vmlinuz-{self.RELEASE}",
                                            self.root / f"boot/initramfs-{self.RELEASE}.img"))
        self.assertEqual(self.calls, [["/usr/bin/lsinitrd", str(initrd)]])
        boot.stage_boot_files(self.root, self.RELEASE, run=self.execute, require_root_owner=False)
        self.assertEqual((self.root / "run/seeddesk-boot-vmlinuz").readlink(), kernel)
        self.assertEqual(self.calls[-1][:4], ["/usr/bin/rpm", "-qf", "--queryformat", "%{NAME}\n"])

    def test_a_separate_boot_partition_names_files_from_its_own_root(self):
        self.entry(f"/vmlinuz-{self.RELEASE}", f"/initramfs-{self.RELEASE}.img")
        self.assertEqual(self.discover()[0], self.root / f"boot/vmlinuz-{self.RELEASE}")

    def test_mismatched_ambiguous_driverless_or_unowned_boot_files_refuse(self):
        self.add(f"/boot/vmlinuz-{self.RELEASE}", b"another kernel")
        with self.assertRaisesRegex(ValueError, "does not match the running package kernel"):
            self.discover()
        self.add(f"/boot/vmlinuz-{self.RELEASE}", self.kernel)
        self.entry(f"/boot/vmlinuz-{self.RELEASE}", f"/boot/initramfs-{self.RELEASE}.img", "second")
        with self.assertRaisesRegex(ValueError, "exactly one boot entry, found 2"):
            self.discover()
        (self.root / "boot/loader/entries/second.conf").unlink()
        self.add(f"/usr/lib/modules/{self.RELEASE}/modules.builtin", b"kernel/fs/btrfs/btrfs.ko\n")
        with mock.patch("sys.stderr", io.StringIO()) as retained:
            with self.assertRaisesRegex(ValueError, "root-storage driver virtio_blk"):
                self.discover()
        self.assertIn("Boot validation inputs", retained.getvalue())
        self.listing += f"usr/lib/modules/{self.RELEASE}/kernel/drivers/block/virtio_blk.ko.xz\n"
        self.discover()
        self.owner = "kernel-modules-core\n"
        with self.assertRaisesRegex(ValueError, "not owned by kernel-core"):
            boot.stage_boot_files(self.root, self.RELEASE, run=self.execute, require_root_owner=False)
        (self.root / f"boot/initramfs-{self.RELEASE}.img").unlink()
        (self.root / f"boot/initramfs-{self.RELEASE}.img").symlink_to(self.root / f"boot/vmlinuz-{self.RELEASE}")
        with self.assertRaisesRegex(ValueError, "untrusted boot file"):
            self.discover()
        for text in ("version other\nlinux /boot/a\ninitrd /boot/b\n", f"version {self.RELEASE}\nlinux $kernel\ninitrd /b\n"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                boot.entry_paths(text, self.RELEASE)


class RecipeTests(unittest.TestCase):
    def setUp(self):
        self.recipe = fedora_guest.FEDORA_44
        library = metadata("libsample", "2.0", provides=("libsample.so.2()(64bit)", "libsample(x86-64)"))
        self.plan = resolver.Resolution(
            (host(library),), (resolver.Candidate(library, "a" * 64),),
            (("bash", "bash-0:5.3-1.fc44.x86_64"), ("libsample", library.nevra)), "d" * 64, fedora_guest.KEY,
            store.canonical({"case": "fixture"}))
        self.enterContext(mock.patch.object(fedora_guest, "_ACTIVE", self.plan))
        self.enterContext(mock.patch.object(fedora_guest, "require_current_host"))

    def cloud_config_doc(self, plan=None):
        target = self.plan if plan is None else plan
        with mock.patch.object(fedora_guest, "_ACTIVE", target):
            return json.loads(self.recipe.cloud_config("ssh-ed25519 fixture", target.vm_image)
                              .removeprefix("#cloud-config\n"))

    def make_repomd(self, compressed: bytes, expanded: bytes) -> bytes:
        return self.REPOMD.format(
            sha256=hashlib.sha256(compressed).hexdigest(),
            open_sha256=hashlib.sha256(expanded).hexdigest(),
            size=len(compressed),
            open_size=len(expanded),
        ).encode()

    @contextmanager
    def updates_index_env(self, expanded: bytes, urlopen):
        def decompress(arguments, **options):
            atomic_file.write_bytes(Path(arguments[arguments.index("-o") + 1]), expanded)

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch("vm_acceptance.configuration.CACHE", Path(directory)), \
                mock.patch("urllib.request.urlopen", side_effect=urlopen), \
                mock.patch.object(fedora_guest.subprocess, "run", side_effect=decompress), \
                mock.patch.object(repodata, "ReleaseIndex", side_effect=lambda path, pin: (path, pin)):
            yield Path(directory)

    def test_the_recipe_is_registered_for_its_exact_release_only(self):
        self.assertIs(guest_recipes.recipe_by_name("fedora-44"), self.recipe)
        self.assertIs(guest_recipes.recipe_for_host({"ID": "fedora", "VERSION_ID": "44"}), self.recipe)
        with self.assertRaisesRegex(guest_recipes.UnsupportedGuestRecipe, "fedora-45, which SeedDesk has not validated"):
            guest_recipes.recipe_for_host({"ID": "fedora", "VERSION_ID": "45"})

    def test_pinned_trust_inputs_and_the_image_manifest_are_exact(self):
        key = fedora_guest.KEY_FILE.read_bytes()
        self.assertEqual(hashlib.sha256(key).hexdigest(), fedora_guest.KEY.sha256)
        self.assertEqual(release_signatures.key_fingerprints(key)[0], fedora_guest.KEY.fingerprint)
        manifest = fedora_guest.bootstrap_manifest()
        names = [name for name, _, _ in manifest]
        self.assertEqual(len(names), len(set(names)))
        self.assertTrue({"kernel-core", "kernel-modules-core", "systemd-networkd", "NetworkManager"} <= set(names))
        self.assertTrue(all(arch in rpm.ARCHITECTURES and rpm.Evr.parse(evr).release for _, evr, arch in manifest))
        self.assertIn("kernel-modules-core", self.recipe.guest_packages)
        # The guest's sound card needs snd-hda-intel, which Fedora ships in
        # kernel-modules rather than kernel-modules-core.
        self.assertIn("kernel-modules", self.recipe.guest_packages)
        # The session-device fixture loads USB/IP's vhci-hcd, from -extra.
        self.assertIn("kernel-modules-extra", self.recipe.guest_packages)
        # The printing observation runs ipptool, which Fedora packages alone.
        self.assertIn("cups-ipptool", self.recipe.guest_packages)
        # SeedDesk's controller requires DejaVu Sans, Sans Mono and Serif;
        # the guest installs the profile's own interface-font packages.
        self.assertTrue(set(fedora_guest.profile().names_for_needs(("interface-fonts",)))
                        <= set(self.recipe.guest_packages))
        # Fedora ships no static libXau or libXdmcp, so the managed X server
        # built against them loads both; nothing else in the guest needs libXdmcp.
        self.assertTrue({"libXau", "libXdmcp"} <= set(self.recipe.guest_packages))
        # GTK 3 witnesses import Gdk, whose typelib needs gobject-introspection's
        # xlib and cairo typelibs; PyGObject no longer pulls that package in.
        self.assertIn("gobject-introspection", self.recipe.guest_packages)
        self.assertEqual(set(self.recipe.file_explorer_artifacts), set(self.recipe.file_explorer_packages))
        self.assertEqual(set(self.recipe.transfer_device_artifacts), set(self.recipe.transfer_device_packages))
        self.assertTrue(set(self.recipe.file_chooser_packages) <= set(self.recipe.guest_packages))

    def test_nocloud_installs_the_exact_transaction_then_hands_the_network_to_networkd(self):
        document = self.cloud_config_doc()
        script = document["runcmd"][0]
        files = {value["path"]: value["content"] for value in document["write_files"]}
        self.assertEqual(files["/etc/dnf/dnf.conf"], fedora_guest.dnf_config())
        self.assertIn(f"baseurl=http://{transport.GUEST_ADDRESS}/fedora/{self.plan.vm_image}/seeddesk",
                      files["/etc/seeddesk/provisioning.repos.d/seeddesk.repo"])
        self.assertIn("gpgcheck=1", files["/etc/seeddesk/provisioning.repos.d/seeddesk.repo"])
        self.assertEqual(files[fedora_guest.GUEST_KEY_PATH], fedora_guest.KEY_FILE.read_text())
        self.assertEqual(json.loads(files["/etc/seeddesk-vm-packages.json"]),
                         {"packages": self.plan.expected(), "headers": {"libsample": "a" * 64}})
        self.assertIn("'libsample.so.2'", files["/usr/local/libexec/seeddesk-verify-packages"])
        # A private library outside the loader cache counts by its installed file.
        self.assertIn("'--whatprovides'", files["/usr/local/libexec/seeddesk-verify-packages"])
        compile(files["/usr/local/libexec/seeddesk-verify-packages"], "seeddesk-verify-packages", "exec")
        self.assertIn("Driver=virtio_net", files["/etc/systemd/network/80-seeddesk-virtio.network"])
        self.assertIn("test \"$(getenforce)\" = Enforcing", files["/usr/local/libexec/seeddesk-cache-finalize"])
        install = script.index("dnf --assumeyes --setopt=reposdir=/etc/seeddesk/provisioning.repos.d install libsample-0:2.0-1.fc44.x86_64\n")
        self.assertLess(script.index("restorecon -F"), install)
        self.assertLess(install, script.index("systemctl mask --force " + " ".join(self.recipe.idle_services)))
        self.assertNotIn("NetworkManager.service", script[:install])
        self.assertNotIn("--allowerasing", script)
        swapped = replace(self.plan, removed=("libcurl",))
        swapping = self.cloud_config_doc(swapped)["runcmd"][0]
        self.assertIn("--setopt=reposdir=/etc/seeddesk/provisioning.repos.d install --allowerasing "
                      "libsample-0:2.0-1.fc44.x86_64\n", swapping)
        self.assertNotEqual(swapped.vm_image, self.plan.vm_image)
        self.assertLess(script.index("systemctl enable systemd-networkd.service"), script.index("systemctl reboot"))
        self.assertIn("usermod -aG kvm,audio,render,seat seedtest", script)
        self.assertEqual(document["users"][0]["groups"], ["wheel", "video", "input"])
        with self.assertRaisesRegex(store.StoreError, "exact frozen Fedora plan"):
            self.recipe.cloud_config("ssh-ed25519 fixture", "0" * 64)

    def test_provisioning_verifies_the_distribution_scheduler_headers(self):
        cups = metadata("cups", "2.4.19", "3.fc44", epoch=1)
        plan = replace(self.plan, packages=(*self.plan.packages, resolver.Candidate(cups, "c" * 64)),
                       final=(*self.plan.final, ("cups", cups.nevra)))
        document = self.cloud_config_doc(plan)
        files = {value["path"]: value["content"] for value in document["write_files"]}
        headers = json.loads(files["/etc/seeddesk-vm-packages.json"])["headers"]
        self.assertEqual(headers, plan.header_pins())
        self.assertIn("cups", headers)
        script = document["runcmd"][0]
        self.assertLess(script.index("python3 /usr/local/libexec/seeddesk-verify-packages"),
                        script.index("systemctl reboot"))
        config = self.recipe.store_config(Path("/cache/store.log")).config
        self.assertEqual(config.external, ((fedora_guest.WINDOW_CHROME_SHA256, fedora_guest.WINDOW_CHROME_URL),))

    def facts(self, **changes):
        values = {"marker": self.plan.vm_image, "cloud-init-disabled": "1", "bwrap": "1", "selinux": "Enforcing",
                  "repository-config": store.digest(fedora_guest.dnf_config().encode()) + "  /etc/dnf/dnf.conf",
                  "root-blocks": str(16 * 1024 * 1024)}
        values.update(changes)
        lines = [f"{name} {value}" for name, value in values.items() if value is not None]
        lines += [f"package {name} {nevra}" for name, nevra in self.plan.expected().items()]
        lines += ["sshd-login passwordauthentication no", "sshd-login kbdinteractiveauthentication no"]
        return lines

    def test_boot_facts_require_the_complete_transaction_and_enforcing_selinux(self):
        self.recipe.verify_boot_facts(self.facts(), self.plan.vm_image, Path("/cache/image.qcow2"))
        for change in ({"selinux": "Permissive"}, {"cloud-init-disabled": None}, {"marker": "0" * 64},
                       {"repository-config": "0" * 64 + "  /etc/dnf/dnf.conf"}):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.recipe.verify_boot_facts(self.facts(**change), self.plan.vm_image, Path("/cache/image.qcow2"))
        with self.assertRaisesRegex(RuntimeError, "does not refuse password logins"):
            self.recipe.verify_boot_facts([line.replace("passwordauthentication no", "passwordauthentication yes")
                                           for line in self.facts()], self.plan.vm_image, Path("/cache/image.qcow2"))
        extra = self.facts() + ["package stray stray-0:1-1.fc44.x86_64"]
        with self.assertRaisesRegex(RuntimeError, "complete frozen transaction"):
            self.recipe.verify_boot_facts(extra, self.plan.vm_image, Path("/cache/image.qcow2"))

    def test_queries_and_commands_use_rpm_and_dnf_without_options_from_names(self):
        queries = self.recipe.package_queries
        self.assertEqual(queries.installed("glib2"), "rpm -q --quiet glib2")
        self.assertIn("rpm -qf --queryformat '%{NAME}\\n' /usr/bin/sshd", queries.owner("/usr/bin/sshd"))
        self.assertEqual(self.recipe.host_policy_install_command(),
                         "sudo dnf install --assumeyes /mnt/seeddesk-artifacts/seeddesk-host-install.rpm; ")
        self.assertIn("seeddesk-account.repo", self.recipe.account_install_store_command(4321, self.plan))
        self.assertIn(f"baseurl=http://10.0.2.2:4321/fedora/{self.plan.vm_image}/seeddesk",
                      self.recipe.account_install_store_command(4321, self.plan))
        self.assertEqual(self.recipe.account_install_resolution_command("glib2"),
                         "dnf --quiet repoquery --repo=seeddesk-account --location glib2")
        self.assertIn('--setopt=reposdir="$directory" install lightdm lightdm-gtk',
                      self.recipe.display_manager_install_command(4321, self.plan))
        origins = self.recipe.download_origins()
        self.assertEqual(sorted(origins), ["guest_packages_codecs", "guest_packages_koji", "guest_packages_release",
                                           "guest_packages_updates"])
        self.assertTrue(origins["guest_packages_release"].endswith(fedora_guest.RELEASE_INDEX.location))

    def test_cold_planning_is_read_only_and_names_the_pinned_index(self):
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch("vm_acceptance.configuration.CACHE", Path(directory)), \
                mock.patch("urllib.request.urlopen", side_effect=AssertionError("planning fetched")):
            with self.assertRaisesRegex(fedora_guest.PlanningInputsUnavailable, fedora_guest.RELEASE_INDEX.sha256):
                fedora_guest.release_index(cached_only=True)
            self.assertEqual(list(Path(directory).iterdir()), [])

    REPOMD = ("<?xml version='1.0' encoding='UTF-8'?>\n"
              '<repomd xmlns="http://linux.duke.edu/metadata/repo"><revision>1792887992</revision>'
              '<data type="primary"><checksum type="sha256">' + "1" * 64 + '</checksum>'
              '<location href="repodata/' + "1" * 64 + '-primary.xml.zst"/><size>10</size></data>'
              '<data type="primary_db"><checksum type="sha256">{sha256}</checksum>'
              '<open-checksum type="sha256">{open_sha256}</open-checksum>'
              '<location href="repodata/{sha256}-primary.sqlite.zst"/><size>{size}</size>'
              '<open-size>{open_size}</open-size></data></repomd>\n')

    def test_a_repomd_names_its_one_primary_database_by_digest(self):
        text = self.REPOMD.format(sha256="a" * 64, open_sha256="b" * 64, size=20, open_size=90)
        pin = repodata.primary_database_pin(text.encode())
        self.assertEqual((pin.location, pin.sha256, pin.size, pin.open_sha256, pin.open_size),
                         (f"repodata/{'a' * 64}-primary.sqlite.zst", "a" * 64, 20, "b" * 64, 90))
        for broken in (text.replace("primary_db", "other"), "<!DOCTYPE x>" + text, "not xml",
                       text.replace("<open-size>90</open-size>", "")):
            with self.subTest(broken=broken[:40]), self.assertRaises(rpm.PackageError):
                repodata.primary_database_pin(broken.encode())

    def test_preparation_records_the_updates_index_that_planning_reads_offline(self):
        expanded = b"the fixture updates index, expanded"
        compressed = b"compressed fixture index"
        repomd = self.make_repomd(compressed, expanded)
        fetched = []

        def urlopen(url, timeout):
            fetched.append(url)
            return _BytesResponse(repomd if url.endswith("repomd.xml") else compressed)

        with self.updates_index_env(expanded, urlopen) as cache_dir:
            inputs = cache_dir / fedora_guest.INPUTS
            with self.assertRaisesRegex(fedora_guest.PlanningInputsUnavailable, "updates index named by"):
                fedora_guest.updates_index(cached_only=True)
            self.assertEqual(fetched, [])
            pin = fedora_guest.refresh_updates_pin()
            self.assertEqual(fedora_guest.recorded_updates_pin(), pin)
            stale = inputs / (fedora_guest.UPDATES_PREFIX + "0" * 64 + ".sqlite")
            atomic_file.write_bytes(stale, b"an older updates index")
            path, used = fedora_guest.updates_index()
            self.assertEqual((used, path.name), (pin, fedora_guest.UPDATES_PREFIX + pin.open_sha256 + ".sqlite"))
            fedora_guest.prune_updates_indexes(pin)
            self.assertFalse(stale.exists())
            self.assertTrue(path.exists())
            # Keys read the recorded pin and expanded index without fetching.
            fetched.clear()
            self.assertEqual(fedora_guest.updates_index(cached_only=True)[1], pin)
            self.assertEqual(fetched, [])

    def test_an_emptied_tree_passes_to_fedoras_archive_and_a_struggling_one_does_not(self):
        # Fedora empties releases/44 and updates/44 after Fedora 44's end of life and keeps the same files under
        # /pub/archive/; every gate reads the updates index, so without the archive every Fedora gate would fail.
        expanded = b"the archived updates index, expanded"
        compressed = b"compressed archived index"
        repomd = self.make_repomd(compressed, expanded)
        fetched = []
        primary_status = [404]

        def urlopen(url, timeout):
            fetched.append(url)
            if url.startswith(fedora_guest.ORIGINS.updates + "/"):
                raise urllib.error.HTTPError(url, primary_status[0], "gone", {}, None)
            self.assertTrue(url.startswith(fedora_guest.ORIGINS.updates_archive + "/"), url)
            return _BytesResponse(repomd if url.endswith("repomd.xml") else compressed)

        with self.updates_index_env(expanded, urlopen):
            pin = fedora_guest.refresh_updates_pin()
            self.assertEqual(fedora_guest.updates_index()[1], pin)
            self.assertEqual(fetched, [
                f"{fedora_guest.ORIGINS.updates}/repodata/repomd.xml",
                f"{fedora_guest.ORIGINS.updates_archive}/repodata/repomd.xml",
                f"{fedora_guest.ORIGINS.updates}/{pin.location}",
                f"{fedora_guest.ORIGINS.updates_archive}/{pin.location}"])
            # A server error is no sign the tree moved: it refuses instead of reading the archive.
            primary_status[0] = 503
            fetched.clear()
            with self.assertRaisesRegex(store.StoreError, "updates metadata is unavailable"):
                fedora_guest.refresh_updates_pin()
            self.assertEqual(fetched, [f"{fedora_guest.ORIGINS.updates}/repodata/repomd.xml"])

    def test_every_pin_on_fedoras_primary_tree_names_its_archive_address(self):
        archive = "https://dl.fedoraproject.org/pub/archive/fedora/linux/"
        primary = "https://dl.fedoraproject.org/pub/fedora/linux/"
        for pinned, archived in ((fedora_guest.IMAGE_URL, fedora_guest.IMAGE_ARCHIVE_URL),
                                 (fedora_guest.IMAGE_CHECKSUM_URL, fedora_guest.IMAGE_CHECKSUM_ARCHIVE_URL),
                                 (fedora_guest.ORIGINS.release, fedora_guest.ORIGINS.release_archive),
                                 (fedora_guest.ORIGINS.updates, fedora_guest.ORIGINS.updates_archive)):
            self.assertEqual(archived, pinned.replace(primary, archive, 1))
        self.assertEqual(fedora_guest.FedoraGuestRecipe().image_archive_urls, (fedora_guest.IMAGE_ARCHIVE_URL,))

    def test_the_provisioning_store_serves_the_repository_prepare_generated(self):
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch("vm_acceptance.configuration.CACHE", Path(directory)):
            config = self.recipe.store_config(Path(directory) / "store.log")
            self.assertEqual([value.nevra for value in config.config.resources], ["libsample-0:2.0-1.fc44.x86_64"])
            self.assertEqual(config.config.resources[0].header_sha256, "a" * 64)
            generated = store.Generated(fedora_guest.repository_prefix(self.plan) + "/repodata/repomd.xml", "1" * 64, 1)
            config.generated.append(generated)
            netdev = self.recipe.netdev(2222, config)
            self.assertIn("fedora_package_store_server.py", netdev)
            self.assertEqual(store.read_config(config.manifest).generated, (generated,))


#: Recipes whose sshd predates OpenSSH 9.8 (Ubuntu 24.04 noble stays on 9.6p1 for life) have no
#: per-source penalties, so skipping `guest_facts.sshd_harness_policy_command` avoids changing their
#: image identity unnecessarily.
SSHD_OLDER_THAN_PENALTIES = {"ubuntu-24.04": ("Suites: noble noble-updates noble-backports noble-security",
                                              "OpenSSH 9.6p1")}


class SshdHarnessPolicyTests(unittest.TestCase):
    """OpenSSH 9.8+ rejects a client IP after 15 s of unauthenticated-disconnect penalties (hitting
    all guest connections from one user-network IP), while older sshd aborts on unknown options;
    uses a stand-in sshd per kind.
    """

    STAND_IN = """#!/bin/sh
config=/etc/ssh/sshd_config mode=check option=
while test $# -gt 0; do
  case "$1" in
    -f) config=$2; shift ;;
    -t) mode=check ;;
    -T) mode=dump ;;
    -o) option=$2; shift ;;
  esac
  shift
done
if test "$SSHD_KIND" = broken; then echo "sshd: no hostkeys available -- exiting." >&2; exit 1; fi
if test -n "$option" && test "$SSHD_KIND" = old; then
  echo "command-line line 0: Bad configuration option: PerSourcePenalties" >&2; exit 255
fi
if test "$mode" = dump; then
  if test "$SSHD_KIND" != ignores && head -n 1 "$config" | grep -qix 'PerSourcePenalties no'; then
    echo 'persourcepenalties no'
  else
    echo 'persourcepenalties crash:90 authfail:5 noauth:1 grace-exceeded:10 max:600 min:15'
  fi
  # The rest of a real dump, and far more than a pipe holds, written by sshd's own process as sshd writes it.
  if test "$SSHD_KIND" = verbose; then exec seq 1 300000; fi
fi
exit 0
"""

    ORIGINAL = "# The distribution's own configuration.\nInclude /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n"

    def guest(self, kind):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        bin_directory = directory / "bin"
        bin_directory.mkdir()
        for name, text in (("sshd", self.STAND_IN), ("restorecon", "#!/bin/sh\nexit 0\n")):
            _write_executable(bin_directory / name, text)
        config = directory / "sshd_config"
        atomic_file.write_text(config, self.ORIGINAL)
        return config, {"PATH": f"{bin_directory}:/usr/bin:/bin", "SSHD_KIND": kind}

    def run_policy(self, config, environment, *, shell=("bash", "-euc")):
        from vm_acceptance.guest_facts import sshd_harness_policy_command

        return subprocess.run([*shell, sshd_harness_policy_command(str(config))],
                              env=environment, capture_output=True, text=True, check=False)

    def apply(self, kind):
        config, environment = self.guest(kind)
        return self.run_policy(config, environment), config.read_text()

    def test_an_sshd_that_does_not_know_the_option_keeps_its_configuration(self):
        completed, text = self.apply("old")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(text, self.ORIGINAL, "a line an old sshd cannot read would keep it from starting")

    def test_an_sshd_with_per_source_penalties_has_them_off_once_and_proved(self):
        config, environment = self.guest("new")
        first = self.run_policy(config, environment)
        self.assertEqual(first.returncode, 0, first.stderr)
        again = self.run_policy(config, environment)
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(config.read_text(), "PerSourcePenalties no\n" + self.ORIGINAL)

    def test_the_steps_hold_under_pipefail_with_an_sshd_that_writes_on_after_the_line(self):
        # The cache scripts' finalize steps run under `pipefail`: a reader that stops at the first match would
        # leave sshd writing into a closed pipe, and its SIGPIPE would fail the provisioning by timing.
        config, environment = self.guest("new")
        environment["SSHD_KIND"] = "verbose"
        completed = self.run_policy(config, environment, shell=("bash", "-euo", "pipefail", "-c"))
        self.assertEqual(completed.returncode, 0, completed.stderr[-2000:])
        self.assertEqual(config.read_text(), "PerSourcePenalties no\n" + self.ORIGINAL)

    def test_an_sshd_whose_effective_configuration_keeps_the_penalties_fails_the_provisioning(self):
        completed, _ = self.apply("ignores")
        self.assertNotEqual(completed.returncode, 0)

    def test_an_sshd_that_cannot_check_its_configuration_fails_the_provisioning(self):
        completed, text = self.apply("broken")
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(text, self.ORIGINAL)

    def test_the_fedora_and_arch_guests_turn_them_off_once_their_final_sshd_is_installed(self):
        # Fedora 44 ships OpenSSH 10.2p1 and Arch 10.5p1 (their bootstrap manifests); Ubuntu 24.04 ships 9.6p1,
        # which has no penalties, and its image identity stays as it is.
        from vm_acceptance.arch_guest import ARCH
        from vm_acceptance.guest_facts import sshd_harness_policy_command
        from vm_acceptance.ubuntu_guest import UBUNTU_24_04

        command = sshd_harness_policy_command()
        for recipe, installed in ((fedora_guest.FEDORA_44, "python3 /usr/local/libexec/seeddesk-verify-packages"),
                                  (ARCH, "python /usr/local/libexec/seeddesk-verify-packages")):
            with self.subTest(recipe=recipe.name):
                script = json.loads(recipe.cloud_config("ssh-ed25519 fixture", "CACHE_KEY")
                                    .removeprefix("#cloud-config\n"))["runcmd"][0]
                self.assertIn(command, script)
                self.assertLess(script.index(installed), script.index(command))
                self.assertLess(script.index(command), script.index("systemctl reboot"))
        self.assertNotIn("PerSourcePenalties", UBUNTU_24_04.cloud_config("ssh-ed25519 fixture", "CACHE_KEY"))

    def test_every_recipe_turns_the_penalties_off_or_is_named_with_the_release_whose_sshd_is_older(self):
        from vm_acceptance.guest_facts import sshd_harness_policy_command

        command = sshd_harness_policy_command()
        for recipe in guest_recipes.RECIPES:
            with self.subTest(recipe=recipe.name):
                text = recipe.cloud_config("ssh-ed25519 fixture", "CACHE_KEY")
                if recipe.name in SSHD_OLDER_THAN_PENALTIES:
                    suites, release = SSHD_OLDER_THAN_PENALTIES[recipe.name]
                    # The words alone, not the whole cloud configuration before them.
                    self.assertTrue(suites in text, (
                        f"the {recipe.name} guest no longer installs its sshd from {suites!r}, whose sshd is "
                        f"{release} and has no per-source penalties: if its new release's OpenSSH is 9.8 or later, "
                        "run guest_facts.sshd_harness_policy_command() in its provisioning once its packages are "
                        "installed and take it off SSHD_OLDER_THAN_PENALTIES, else name its new suite and OpenSSH "
                        "there"))
                    self.assertNotIn("PerSourcePenalties", text)
                else:
                    script = "\n".join(json.loads(text.removeprefix("#cloud-config\n"))["runcmd"])
                    self.assertTrue(command in script, (
                        f"the {recipe.name} guest neither turns sshd's per-source penalties off nor is named in "
                        "SSHD_OLDER_THAN_PENALTIES with the release whose sshd is older than OpenSSH 9.8: run "
                        "guest_facts.sshd_harness_policy_command() in its provisioning once its packages are "
                        "installed"))


class SshdLoginPolicyTests(unittest.TestCase):
    """Guest SSH forwards to host loopback with a repo-known sudo password, so each recipe writes a
    drop-in sorted before distro configs to disable password and keyboard-interactive login,
    verified via sshd's effective config.
    """

    #: Drop-ins the images or cloud-init write: Ubuntu's cloud image, cloud-init, Fedora, Arch.
    DISTRIBUTION_DROP_INS = ("60-cloudimg-settings.conf", "50-cloud-init.conf", "50-redhat.conf",
                             "40-redhat-crypto-policies.conf", "99-archlinux.conf")

    STAND_IN = """#!/bin/sh
test "$1" = -T || exit 2
if test "$SSHD_KIND" = broken; then echo "sshd: no hostkeys available -- exiting." >&2; exit 1; fi
echo 'port 22'
echo "passwordauthentication ${PASSWORDS:-no}"
echo 'pubkeyauthentication yes'
echo "kbdinteractiveauthentication ${KEYBOARD:-no}"
exec seq 1 300000
"""

    def facts(self, **environment):
        from vm_acceptance.guest_facts import sshd_login_fact_command

        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name, text in (("sshd", self.STAND_IN), ("sudo", '#!/bin/sh\nexec "$@"\n')):
            _write_executable(directory / name, text)
        completed = subprocess.run(["bash", "-c", sshd_login_fact_command()], capture_output=True, text=True,
                                   env={"PATH": f"{directory}:/usr/bin:/bin", **environment}, check=False)
        return [line.partition(" ")[2] for line in completed.stdout.splitlines() if line.startswith("sshd-login ")]

    def test_the_drop_in_refuses_both_and_sorts_before_every_distribution_file(self):
        from vm_acceptance.guest_facts import SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT

        directory, _, name = SSHD_LOGIN_DROP_IN.rpartition("/")
        self.assertEqual(directory, "/etc/ssh/sshd_config.d")
        self.assertTrue(name.endswith(".conf"), "sshd's own Include reads only *.conf there")
        self.assertEqual(sorted((name, *self.DISTRIBUTION_DROP_INS))[0], name)
        options = [line.split() for line in SSHD_LOGIN_DROP_IN_TEXT.splitlines() if not line.startswith("#")]
        self.assertEqual(sorted(options), [["KbdInteractiveAuthentication", "no"], ["PasswordAuthentication", "no"]])

    def test_every_recipe_writes_the_drop_in_and_proves_it_at_boot(self):
        from vm_acceptance.guest_facts import SSHD_LOGIN_DROP_IN, SSHD_LOGIN_DROP_IN_TEXT, sshd_login_fact_command

        self.assertTrue(guest_recipes.RECIPES)
        for recipe in guest_recipes.RECIPES:
            with self.subTest(recipe=recipe.name):
                text = recipe.cloud_config("ssh-ed25519 fixture", "CACHE_KEY")
                body = text.removeprefix("#cloud-config\n")
                if body.lstrip().startswith("{"):
                    files = {value["path"]: value for value in json.loads(body)["write_files"]}
                    self.assertEqual(files[SSHD_LOGIN_DROP_IN]["content"], SSHD_LOGIN_DROP_IN_TEXT)
                    self.assertEqual(files[SSHD_LOGIN_DROP_IN]["permissions"], "0644")
                else:
                    block = "".join("      " + line + "\n" for line in SSHD_LOGIN_DROP_IN_TEXT.splitlines())
                    self.assertIn(f"  - path: {SSHD_LOGIN_DROP_IN}\n    permissions: '0644'\n    content: |\n"
                                  + block + "  - path: ", text)
                self.assertIn(sshd_login_fact_command(), recipe.boot_fact_command())

    def test_the_boot_fact_reports_sshds_effective_settings(self):
        from vm_acceptance.guest_facts import require_sshd_refuses_passwords

        refused = self.facts()
        self.assertEqual(sorted(refused), ["kbdinteractiveauthentication no", "passwordauthentication no"])
        require_sshd_refuses_passwords(refused)
        for environment in ({"PASSWORDS": "yes"}, {"KEYBOARD": "yes"}, {"SSHD_KIND": "broken"}):
            with self.subTest(environment=environment), \
                    self.assertRaisesRegex(RuntimeError, "does not refuse password logins"):
                require_sshd_refuses_passwords(self.facts(**environment))
        with self.assertRaises(RuntimeError):
            require_sshd_refuses_passwords(refused + ["passwordauthentication no"])

    def test_the_ubuntu_guest_refuses_a_boot_whose_sshd_takes_passwords(self):
        from vm_acceptance.ubuntu_guest import UBUNTU_24_04

        facts = ["marker CACHE", "cloud-init-disabled 1", "package ii  fixture 1.0", "userns 0 1", "bwrap 1",
                 "snapshot-source 1", f"root-blocks {16 * 1024 * 1024}",
                 "sshd-login passwordauthentication no", "sshd-login kbdinteractiveauthentication no"]
        UBUNTU_24_04.verify_boot_facts(facts, "CACHE", Path("/cache/image.qcow2"))
        for removed in ("sshd-login passwordauthentication no", "sshd-login kbdinteractiveauthentication no"):
            with self.subTest(removed=removed), self.assertRaisesRegex(RuntimeError, "does not refuse password"):
                UBUNTU_24_04.verify_boot_facts([line for line in facts if line != removed], "CACHE",
                                               Path("/cache/image.qcow2"))
        with self.assertRaisesRegex(RuntimeError, "does not refuse password"):
            UBUNTU_24_04.verify_boot_facts([line.replace("passwordauthentication no", "passwordauthentication yes")
                                            for line in facts], "CACHE", Path("/cache/image.qcow2"))


if __name__ == "__main__":
    unittest.main()
