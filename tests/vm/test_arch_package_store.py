from __future__ import annotations

import base64
from dataclasses import replace
import email.message
import io
import http.client
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock
import urllib.error

from vm_acceptance.arch_packages import resolver, store
from vm_acceptance import builder_status, package_store as transport
import atomic_file
from throwaway_gpg_keys import ThrowawayKeys

DATE = "2026/10/05"
ORIGIN = "https://archive.fixture"
KEYRING = store.KeyringPin(*([store.digest(b"fixture keyring")] * 4))
REFERENCE = store.snapshot_reference_time(DATE)


def package(name="library", version="1.0-1", *, body=None, depends=(), provides=(), conflicts=(), architecture="x86_64"):
    body = body if body is not None else f"authored archive: {name} {version}\n".encode()
    signature = b"authored detached signature: " + store.digest(body).encode()
    return store.PackageRecord(name, version, architecture,
                               f"{name}-{version.split(':')[-1]}-{architecture}.pkg.tar.zst",
                               store.digest(body), len(body), base64.b64encode(signature).decode(),
                               tuple(depends), tuple(provides), tuple(conflicts)), body, signature


def database(records, *, date=DATE, repository="core"):
    pin = store.DatabasePin(repository, "0" * 64, date)
    data = resolver.repository_bytes(resolver.ResolvedPackage(record, pin) for record in records)
    pin = replace(pin, sha256=store.digest(data))
    return store.authenticate_database(data, pin), data


class Response:
    def __init__(self, body, *, length=None, status=200, content_range=None, fail_after=None):
        self.status = status
        self.headers = email.message.Message()
        self.headers["Content-Length"] = str(len(body) if length is None else length)
        if content_range is not None:
            self.headers["Content-Range"] = content_range
        self.body = io.BytesIO(body)
        self.fail_after = fail_after
        self.served = 0
        self.closed = False

    def read(self, count):
        if self.fail_after is not None:
            if self.served >= self.fail_after:
                raise OSError("injected interrupted transfer")
            count = min(count, self.fail_after - self.served)
        chunk = self.body.read(count)
        self.served += len(chunk)
        return chunk

    def close(self):
        self.closed = True


class Clock:
    def __init__(self):
        self.now = 1000.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class Origins:
    def __init__(self):
        self.routes = {}
        self.calls = []

    def __call__(self, url, timeout, headers):
        self.calls.append((url, dict(headers), timeout))
        value = self.routes.get(url, 404)
        if callable(value):
            return value(headers)
        if isinstance(value, int):
            raise urllib.error.HTTPError(url, value, "fixture refusal", email.message.Message(), io.BytesIO())
        return Response(value)


def verify(path, signature):
    expected = b"authored detached signature: " + store.digest(path.read_bytes()).encode()
    if signature != expected:
        raise store.StoreError("injected bad package signature")


class DatabaseTests(unittest.TestCase):
    def test_curated_database_preserves_remaining_authenticated_metadata(self):
        record, _, _ = package()
        record = replace(record, metadata=(("BASE", ("library",)), ("ISIZE", ("100",)),
                                          ("REPLACES", ("old-library",))))
        self.assertEqual(database([record])[0].records, (record,))

    def test_percent_sections_preserve_epochs_dependencies_and_sonames(self):
        record, _, _ = package(version="2:1.0-3", depends=("dependency>=1:2.0",), provides=("libsample.so=1-64",))
        parsed, data = database([record])
        self.assertEqual(parsed.records, (record,))
        self.assertEqual(store.parse_database(data), (record,))
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            self.assertEqual(archive.getnames(), ["library-2:1.0-3/desc"])
        full = replace(record, filename="library-2:1.0-3-x86_64.pkg.tar.zst")
        self.assertEqual(database([full])[0].records, (full,))
        resource = store.Resource("/arch/fixture/seeddesk/" + full.filename,
                                  store.archive_urls(full, ORIGIN, DATE, "core"),
                                  full.sha256, full.size, full)
        self.assertIn("2:1.0-3", resource.target)

    def test_database_digest_is_required_when_signature_is_explicitly_absent(self):
        record, _, _ = package()
        parsed, data = database([record])
        self.assertIsNone(parsed.pin.signature_sha256)
        with self.assertRaisesRegex(store.StoreError, "digest disagrees"):
            store.authenticate_database(data + b"bad", parsed.pin)
        with self.assertRaisesRegex(store.StoreError, "own pinned input"):
            store.authenticate_database(data, parsed.pin, signature=b"unexpected signature")
        with self.assertRaisesRegex(store.StoreError, "exact SHA256"):
            store.DatabasePin("core", "")

    def test_signed_database_rejects_missing_and_bad_signatures(self):
        record, _, _ = package()
        parsed, data = database([record])
        signature = b"authored detached signature: " + store.digest(data).encode()
        pin = replace(parsed.pin, signature_sha256=store.digest(signature))
        for supplied in (None, b"bad"):
            with self.subTest(signature=supplied), self.assertRaisesRegex(store.StoreError, "required database signature"):
                store.authenticate_database(data, pin, signature=supplied, verify=verify)
        self.assertEqual(store.authenticate_database(data, pin, signature=signature, verify=verify).records, (record,))
        with self.assertRaisesRegex(store.StoreError, "injected bad"):
            store.authenticate_database(data, pin, signature=signature,
                                        verify=lambda *_: (_ for _ in ()).throw(store.StoreError("injected bad")))

    def test_wrong_versions_duplicate_sections_and_duplicate_packages_are_refused(self):
        record, _, _ = package()
        with self.assertRaisesRegex(store.StoreError, "filename disagrees"):
            replace(record, version="2.0-1")
        with self.assertRaisesRegex(store.StoreError, "duplicate.*NAME"):
            store.parse_sections("%NAME%\na\n\n%NAME%\nb\n")
        data = resolver.repository_bytes([resolver.ResolvedPackage(record, store.DatabasePin("core", "0" * 64))] * 2)
        with self.assertRaisesRegex(store.StoreError, "duplicate"):
            store.parse_database(data)

    def test_truncated_oversized_and_unsafe_databases_are_refused(self):
        record, _, _ = package()
        _, data = database([record])
        with self.assertRaises(store.StoreError):
            store.parse_database(data[:len(data) // 2])
        with mock.patch.object(store, "MAX_DATABASE_BYTES", 10), self.assertRaisesRegex(store.StoreError, "compressed bound"):
            store.parse_database(data)
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w") as archive:  # atomic-write: exempt in-memory fixture archive
            member = tarfile.TarInfo("../escape/desc")
            member.size = 1
            archive.addfile(member, io.BytesIO(b"x"))
        with self.assertRaisesRegex(store.StoreError, "unsafe member"):
            store.parse_database(raw.getvalue())


class SignatureTrustTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.signer = "A" * 40
        self.files = {"archlinux.gpg": b"authored public key fixture",
                      "archlinux-trusted": (self.signer + ":6:\n").encode(), "archlinux-revoked": b""}
        self.pin = store.KeyringPin("1" * 64, *(store.digest(self.files[name]) for name in self.files))
        self.status = f"[GNUPG:] VALIDSIG {self.signer} 2026-01-01 1 0 4 0 22 8 00 {self.signer}\n[GNUPG:] TRUST_FULLY 0 pgp\n".encode()
        self.calls = []
        self.certifications = b""
        self.inactive_masters = set()

    def run_gpg(self, args, **kwargs):
        self.calls.append((args, kwargs))
        output = self.status if "--verify" in args else b""
        if "--check-sigs" in args:
            primary = args[-1]
            masters = self.files["archlinux-trusted"].decode().splitlines()
            if any(line.startswith(primary + ":") for line in masters):
                validity = "r" if primary in self.inactive_masters else "u"
                output = f"pub:{validity}:::1:::::\nfpr:::::::::{primary}:\n".encode()
            else:
                output = self.certifications
        return subprocess.CompletedProcess(args, 0, output, b"")

    def verifier(self):
        return store.GpgVerifier(self.root / "home", self.pin, self.files, reference_time=REFERENCE,
                                 run=self.run_gpg)

    def assert_verify_fails(self, verifier, pattern, signature=b"signature"):
        with self.assertRaisesRegex(store.StoreError, pattern):
            verifier(self.root / "package", signature)

    def test_every_gpg_command_and_expiry_check_judges_at_the_snapshot_not_the_machine_clock(self):
        with mock.patch("time.time", side_effect=AssertionError("the machine clock was read")):
            verifier = self.verifier()
            self.inactive_masters.clear()
            signer = "D" * 40
            self.status = self.status.replace(self.signer.encode(), signer.encode())
            def listing(expires):
                return (f"uid:u:::::::::\nsig:!:::{self.signer[-16:]}:1:{expires}::::13x::{self.signer}:\n").encode()
            # A certification still valid at the reference time counts, however
            # long ago it lapsed by today's clock; one lapsed by then does not.
            self.certifications = listing(REFERENCE + 1)
            verifier(self.root / "package", b"signature")
            verifier.certified.clear()
            self.certifications = listing(REFERENCE)
            self.assert_verify_fails(verifier, "sufficient pinned Arch master")
        moment = "20261005T235959!"
        self.assertEqual(REFERENCE, 1791244799)
        self.assertTrue(self.calls)
        for args, _ in self.calls:
            self.assertEqual(args[args.index("--faked-system-time") + 1], moment)

    def test_a_master_is_judged_active_by_its_expiry_at_the_reference_time(self):
        verifier = self.verifier()
        for expires, active in ((REFERENCE + 1, True), (REFERENCE, False)):
            def run(args, **kwargs):
                if "--check-sigs" in args:
                    return subprocess.CompletedProcess(
                        args, 0, f"pub:u:::1::{expires}:::::\nfpr:::::::::{self.signer}:\n".encode(), b"")
                return self.run_gpg(args, **kwargs)
            verifier.run = run
            verifier.certified.clear()
            with self.subTest(expires=expires), mock.patch("time.time", side_effect=AssertionError("clock read")):
                if active:
                    verifier(self.root / "package", b"signature")
                else:
                    self.assert_verify_fails(verifier, "master is revoked or expired")

    def test_the_reference_time_follows_the_pinned_snapshot_day(self):
        self.assertEqual(store.snapshot_reference_time("2026/10/05"), 1791244799)  # `2026-10-05T23:59:59Z`
        self.assertEqual(store.snapshot_reference_time("2026/10/06") - store.snapshot_reference_time("2026/10/05"),
                         24 * 60 * 60)
        for invalid in ("2026-10-05", "2026/13/01", None):
            with self.subTest(date=invalid), self.assertRaisesRegex(store.StoreError, "YYYY/MM/DD"):
                store.snapshot_reference_time(invalid)
        for invalid in (0, -1, 1.5, "1791244799", None, True):
            with self.subTest(moment=invalid), self.assertRaisesRegex(store.StoreError, "reference time"):
                store.GpgVerifier(self.root / f"home-{invalid!r}", self.pin, self.files,
                                  reference_time=invalid, run=self.run_gpg)
            with self.subTest(config=invalid), self.assertRaisesRegex(store.StoreError, "reference time"):
                store.StoreConfig(self.root / "store", (), KEYRING, reference_time=invalid)
        with self.assertRaises(TypeError):
            store.StoreConfig(self.root / "store", (), KEYRING)

    def test_pinned_private_keyring_accepts_only_fully_trusted_valid_signatures(self):
        verifier = self.verifier()
        verifier(self.root / "package", b"signature")
        self.assertTrue(all("--no-options" in args and "--no-auto-key-retrieve" in args and "--no-autostart" in args
                            for args, _ in self.calls))
        self.assertEqual(self.calls[0][1]["input"], self.files["archlinux.gpg"])
        self.assertEqual(self.calls[1][1]["input"], self.files["archlinux-trusted"])
        self.assertTrue(all(str(self.root / "home") in args for args, _ in self.calls))

    def test_packager_needs_three_distinct_marginal_master_certifications_on_one_uid(self):
        masters = [letter * 40 for letter in "ABC"]
        self.files["archlinux-trusted"] = "".join(value + ":4:\n" for value in masters).encode()
        self.pin = replace(self.pin, trusted_sha256=store.digest(self.files["archlinux-trusted"]))
        signer = "D" * 40
        self.status = self.status.replace(self.signer.encode(), signer.encode())
        verifier = self.verifier()
        def certification(master, *, tag="sig", valid="!", expires=""):
            fields = [tag, valid, "", "", master[-16:], "1", expires, "", "", "", "13x", "", master]
            return ":".join(fields) + ":\n"
        good = "uid:u:::::::::\n" + "".join(certification(value) for value in masters)
        for listing in ("uid:u:::::::::\n" + certification(masters[0]),
                        "uid:u:::::::::\n" + certification(masters[0]) * 3,
                        good + certification(masters[1], tag="rev"),
                        "uid:r:::::::::\n" + "".join(certification(value) for value in masters),
                        "".join("uid:u:::::::::\n" + certification(value) for value in masters),
                        "uid:u:::::::::\n" + "".join(certification(value, expires="1") for value in masters),
                        "uid:u:::::::::\n" + "".join(certification(value, valid="-") for value in masters)):
            self.certifications = listing.encode()
            with self.subTest(listing=listing):
                self.assert_verify_fails(verifier, "sufficient pinned Arch master")
        self.certifications = good.encode()
        verifier(self.root / "package", b"signature")
        self.assertTrue(all("--trusted-key" in args for args, _ in self.calls))
        self.assertTrue(all("--no-sig-cache" in args for args, _ in self.calls if "--check-sigs" in args))

    def test_self_revoked_master_and_forged_issuer_fingerprint_cannot_certify(self):
        verifier = self.verifier()
        self.inactive_masters.add(self.signer)
        self.assert_verify_fails(verifier, "master is revoked")

        self.inactive_masters.clear()
        signer = "D" * 40
        self.status = self.status.replace(self.signer.encode(), signer.encode())
        self.inactive_masters.add(self.signer)
        self.certifications = f"uid:u:::::::::\nsig:!:::{self.signer[-16:]}:1:::::13x::{self.signer}:\n".encode()
        self.assert_verify_fails(verifier, "sufficient pinned Arch master")
        self.inactive_masters.clear()
        self.certifications = f"uid:u:::::::::\nsig:!:::BBBBBBBBBBBBBBBB:1:::::13x::{self.signer}:\n".encode()
        self.assert_verify_fails(verifier, "sufficient pinned Arch master")

    def test_absent_bad_expired_revoked_and_marginal_signatures_fail(self):
        verifier = self.verifier()
        self.assert_verify_fails(verifier, "absent", b"")
        good = self.status
        for status in (b"[GNUPG:] BADSIG test\n", good.replace(b"TRUST_FULLY", b"TRUST_MARGINAL"),
                       good + b"[GNUPG:] EXPSIG test\n", good + b"[GNUPG:] REVKEYSIG test\n"):
            with self.subTest(status=status):
                self.status = status
                self.assert_verify_fails(verifier, "invalid, expired, revoked")
        self.status = good
        verifier.revoked = frozenset({self.signer})
        self.assert_verify_fails(verifier, "revoked")

    def test_unpinned_bootstrap_and_failed_gpg_cannot_establish_trust(self):
        self.files["archlinux.gpg"] += b"bad"
        with self.assertRaisesRegex(store.StoreError, "bootstrap disagrees"):
            self.verifier()
        self.files["archlinux.gpg"] = b"authored public key fixture"
        def failure(args, **kwargs):
            return subprocess.CompletedProcess(args, 1, b"", b"bad signature")
        with self.assertRaisesRegex(store.StoreError, "rejected"):
            store.GpgVerifier(self.root / "failure", self.pin, self.files, reference_time=REFERENCE, run=failure)

    def test_missing_guest_package_tools_name_the_development_need_and_install_hint(self):
        def absent(*args, **kwargs):
            raise FileNotFoundError("fixture missing tool")
        with self.assertRaises(store.StoreError) as missing:
            store.GpgVerifier(self.root / "missing-gpg", self.pin, self.files, reference_time=REFERENCE, run=absent)
        self.assertIn("virtual-machine-package-signatures", str(missing.exception))
        self.assertIn("sudo pacman -Syu --needed gnupg", str(missing.exception))
        self.assertIn("sudo make run-fast;", str(missing.exception))
        verifier = self.verifier()
        verifier.run = absent
        self.assert_verify_fails(verifier, "virtual-machine-package-signatures")
        path = self.root / "keyring.pkg.tar.zst"
        atomic_file.write_bytes(path, b"authored compressed fixture")
        pin = replace(self.pin, package_sha256=store.digest(path.read_bytes()))
        with mock.patch.object(store.subprocess, "Popen", side_effect=absent) as native:
            with self.assertRaises(store.StoreError) as missing:
                store.bootstrap_files(path, pin)
        self.assertEqual(native.call_args.args[0][0], "/usr/bin/zstd")
        self.assertIn("virtual-machine-package-compression", str(missing.exception))
        self.assertIn("sudo pacman -Syu --needed zstd", str(missing.exception))
        self.assertIn("sudo make run-fast;", str(missing.exception))

    def test_bootstrap_archive_reads_only_pinned_policy_files(self):
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w:gz") as archive:  # atomic-write: exempt in-memory fixture archive
            for name, data in self.files.items():
                member = tarfile.TarInfo("usr/share/pacman/keyrings/" + name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        data = raw.getvalue()
        path = self.root / "keyring.pkg.tar.gz"
        atomic_file.write_bytes(path, data)
        pin = replace(self.pin, package_sha256=store.digest(data))
        self.assertEqual(store.bootstrap_files(path, pin), self.files)
        with self.assertRaisesRegex(store.StoreError, "archive disagrees"):
            store.bootstrap_files(path, self.pin)


class SnapshotJudgementWithRealGpg(unittest.TestCase):
    """
    Tests real gpg with Arch's trust shape (three marginal masters per packager) and 2020-expiring
    keys.
    Signatures valid at the pinned snapshot stay accepted despite today's clock; keys already
    expired or revoked at the snapshot are refused.
    """

    SNAPSHOT = "2020/06/01"  # Between the keys' making and the packager's expiry.
    AFTER_EXPIRY = "2021/06/01"

    @classmethod
    def setUpClass(cls):
        cls.root = Path(cls.enterClassContext(tempfile.TemporaryDirectory()))
        keys = ThrowawayKeys(cls.root / "maker")
        cls.addClassCleanup(keys.close)
        masters = [keys.make(f"Master {index} <master{index}@example.invalid>") for index in range(3)]
        cls.packager = keys.make("Packager <packager@example.invalid>", "1y")
        cls.expired = keys.make("Expired Packager <expired@example.invalid>", "1d")
        cls.revoked = keys.make("Revoked Packager <revoked@example.invalid>")
        signers = (cls.packager, cls.expired, cls.revoked)
        for master in masters:
            for signer in signers:
                keys.certify(master, signer)
        cls.package = cls.root / "library-1.0-1-x86_64.pkg.tar.zst"
        atomic_file.write_bytes(cls.package, b"authored package archive\n")
        cls.signatures = {signer: keys.sign(signer, cls.package) for signer in signers}
        keys.revoke(cls.revoked)  # Its revocation was made with the key, before the snapshot.
        cls.files = {"archlinux.gpg": keys.exported(*masters, *signers),
                     "archlinux-trusted": "".join(f"{master}:4:\n" for master in masters).encode(),
                     "archlinux-revoked": b""}
        cls.pin = store.KeyringPin("1" * 64, *(store.digest(cls.files[name]) for name in cls.files))
        cls.homes = 0

    def verifier(self, snapshot):
        type(self).homes += 1
        return store.GpgVerifier(self.root / f"verify-{self.homes}", self.pin, self.files,
                                 reference_time=store.snapshot_reference_time(snapshot))

    def test_the_snapshot_signature_is_accepted_whatever_the_machine_clock_says(self):
        far_future = store.snapshot_reference_time("2077/01/01")
        with mock.patch("time.time", return_value=far_future):
            self.verifier(self.SNAPSHOT)(self.package, self.signatures[self.packager])

    def test_the_same_signature_is_refused_when_judged_after_its_key_expired(self):
        with self.assertRaisesRegex(store.StoreError, "invalid, expired, revoked"):
            self.verifier(self.AFTER_EXPIRY)(self.package, self.signatures[self.packager])

    def test_keys_expired_or_revoked_by_the_snapshot_stay_refused(self):
        verifier = self.verifier(self.SNAPSHOT)
        for signer in (self.expired, self.revoked):
            with self.subTest(signer=signer), \
                 self.assertRaisesRegex(store.StoreError, "invalid, expired, revoked"):
                verifier(self.package, self.signatures[signer])


class TransferTests(unittest.TestCase):
    def connection(self):
        conn = store.Connection(self.backend)
        self.addCleanup(conn.log.close)
        return conn

    def write_partial_signature(self, resource, data):
        partial = self.config.store / ".partial" / resource.key[:2] / resource.key
        partial.mkdir(parents=True)
        atomic_file.write_bytes(partial / "signature", data)

    def assert_entry_lock(self, lock_path, *, acquired):
        with open(lock_path, "a+b") as contender:  # atomic-write: exempt fixed lock inode; no data publication
            with store.held_flock(contender, store.LockMode.EXCLUSIVE,
                                  purpose=store.LockPurpose.VM_CACHE_PROVISION,
                                  blocking=False) as got:
                self.assertIs(got, acquired)

    def test_prefetch_authenticates_a_package_and_signature_and_reuses_them_offline(self):
        connection = self.connection()
        connection.prefetch((self.resource.target, self.resource.target))
        calls = tuple(self.origins.calls)
        self.assertTrue(calls)
        self.origins.routes.clear()
        connection.prefetch((self.resource.target,))
        self.assertEqual(tuple(self.origins.calls), calls)
        with self.assertRaises(ValueError):
            connection.prefetch(("/arch/fixture/seeddesk/unknown.pkg.tar.zst",))

    def test_prefetch_never_claims_an_archive_with_a_wrong_signature(self):
        self.origins.routes[self.urls[0] + ".sig"] = b"wrong signature"
        connection = self.connection()
        with self.assertRaises(store.StoreError):
            connection.prefetch((self.resource.target,))

    def test_complete_partial_signature_survives_an_archive_retry(self):
        self.write_partial_signature(self.resource, self.signature)
        self.origins.routes[self.urls[0] + ".sig"] = lambda headers: (
            Response(self.signature) if not headers else
            (_ for _ in ()).throw(urllib.error.HTTPError(self.urls[0], 416, "past EOF", {}, None)))
        path, signature = self.backend.get(self.resource)
        self.assertEqual(path.read_bytes(), self.body)
        self.assertEqual(signature.read_bytes(), self.signature)
        self.assertFalse(any(headers for url, headers, _ in self.origins.calls if url.endswith('.sig')))

    def test_unknown_size_signature_is_refetched_whole_after_an_interruption(self):
        record = replace(self.record, signature="")
        resource = replace(self.resource, package=record)
        self.write_partial_signature(resource, self.signature[:8])
        self.backend.get(resource)
        self.assertEqual([headers for url, headers, _ in self.origins.calls if url.endswith('.sig')], [{}])

    def test_generated_database_is_published_whole_without_an_origin(self):
        record, _, _ = package()
        _, data = database([record])
        resource = store.Resource("/arch/fixture/seeddesk/seeddesk.db", (), store.digest(data), len(data))
        config = store.StoreConfig(self.root / "store", (resource,), KEYRING, reference_time=REFERENCE)
        instance = self.backend_for(config)
        lock_path = config.store / ".locks" / resource.key[:2]

        real_replace = os.replace
        def publish(source, destination):
            if Path(destination).name == resource.key:
                self.assert_entry_lock(lock_path, acquired=False)
            return real_replace(source, destination)

        real_digest = store.file_digest
        def validate(path, limit):
            self.assert_entry_lock(lock_path, acquired=False)
            return real_digest(path, limit)

        with self.assertRaises(store.StoreError):
            instance.get(resource)
        with mock.patch.object(store.os, "replace", side_effect=publish):
            instance.seed_database(resource, data)
        path, signature = instance.get(resource)
        self.assertEqual(path.read_bytes(), data)
        self.assertIsNone(signature)
        marker = path.parent / transport.USED_MARKER_NAME
        before = (path.parent.stat().st_ino, path.stat().st_ino, marker.stat())
        other = self.backend_for(config)
        with mock.patch.object(store, "file_digest", side_effect=validate):
            other.seed_database(resource, data)
        self.assertEqual((path.parent.stat().st_ino, path.stat().st_ino, marker.stat()), before)
        self.assertEqual(path.read_bytes(), data)
        self.assert_entry_lock(lock_path, acquired=True)
        path.chmod(0o644)
        atomic_file.write_bytes(path, b"corrupt")
        other.seed_database(resource, data)
        self.assertEqual(path.read_bytes(), data)
        self.assertFalse(self.origins.calls)
        with self.assertRaisesRegex(store.StoreError, "disagrees"):
            instance.seed_database(resource, data + b"wrong")
        malformed = b"not a database"
        invalid = replace(resource, sha256=store.digest(malformed), size=len(malformed))
        with self.assertRaises(store.StoreError):
            instance.seed_database(invalid, malformed)

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.record, self.body, self.signature = package()
        self.urls = store.archive_urls(self.record, ORIGIN, DATE, "core")
        self.resource = store.Resource("/arch/fixture/seeddesk/" + self.record.filename, self.urls,
                                       self.record.sha256, self.record.size, self.record)
        self.origins = Origins()
        self.origins.routes[self.urls[0]] = self.body
        self.origins.routes[self.urls[0] + ".sig"] = self.signature
        self.clock = Clock()
        self.log = self.root / "events.jsonl"
        self.config = store.StoreConfig(self.root / "store", (self.resource,), KEYRING, self.log,
                                        reference_time=REFERENCE)
        self.backend = self.backend_for(self.config)

    def backend_for(self, config):
        backend = store.Store(config, verify, opener=self.origins,
                              clock=transport.Clock(self.clock.monotonic, self.clock.sleep))
        self.addCleanup(backend.log.close)
        return backend

    def answer(self, target=None, headers="", method="GET"):
        request = f"{method} {target or self.resource.target} HTTP/1.1\r\nConnection: close\r\n{headers}\r\n".encode()
        output = bytearray()
        store.Connection(self.backend).serve(io.BytesIO(request), output.extend)
        head, _, body = bytes(output).partition(b"\r\n\r\n")
        return int(head.split()[1]), head, body

    def test_publication_reuse_and_different_image_targets_keep_exact_bytes(self):
        path, detached = self.backend.get(self.resource)
        self.assertEqual(path.read_bytes(), self.body)
        self.assertEqual(detached.read_bytes(), self.signature)
        self.assertEqual(path.stat().st_mode & 0o777, 0o444)
        calls = len(self.origins.calls)
        next_resource = replace(self.resource, target=self.resource.target.replace("fixture", "other-image"),
                                origins=(self.urls[1],))
        self.assertEqual(self.backend.get(next_resource)[0], path)
        self.assertEqual(len(self.origins.calls), calls)
        self.assertEqual(self.resource.key, next_resource.key)

    def test_package_and_signature_requests_and_ranges_use_bounded_transport(self):
        status, head, body = self.answer(headers="Range: bytes=2-7\r\n")
        self.assertEqual((status, body), (206, self.body[2:8]))
        self.assertIn(b"Content-Range: bytes 2-7/", head)
        self.assertEqual(self.answer(self.resource.target + ".sig")[2], self.signature)
        self.assertEqual(self.answer(method="HEAD")[2], b"")
        self.assertEqual(self.answer(headers="Range: bytes=999-\r\n")[0], 416)
        self.assertEqual(self.answer(method="POST")[0], 405)

    def test_only_frozen_names_are_served(self):
        for target in ("/arch/fixture/seeddesk/unknown.pkg.tar.zst", self.resource.target + "?query",
                       "/arch/fixture/../seeddesk/" + self.record.filename, self.resource.target.replace("library", "%6cibrary")):
            with self.subTest(target=target):
                self.assertEqual(self.answer(target)[0], 404)
        self.assertEqual(self.origins.calls, [])

    def test_absent_bad_and_cryptographically_rejected_signatures_deliver_no_archive(self):
        signature_url = self.urls[0] + ".sig"
        for supplied in (404, b"bad detached signature"):
            self.origins.routes[signature_url] = supplied
            with self.subTest(signature=supplied):
                status, _, body = self.answer()
                self.assertEqual(status, 502)
                self.assertNotIn(self.body, body)
                self.assertFalse((self.config.store / "objects").exists())
        self.origins.routes[signature_url] = self.signature
        self.backend.verify = lambda *_: (_ for _ in ()).throw(store.StoreError("bad crypto signature"))
        self.assertEqual(self.answer()[0], 502)
        self.assertFalse((self.config.store / "objects").exists())

    def test_wrong_version_bytes_and_truncated_transfers_are_never_published(self):
        self.origins.routes[self.urls[0]] = b"x" * len(self.body)
        self.assertEqual(self.answer()[0], 502)
        self.origins.routes[self.urls[0]] = lambda _: Response(self.body[:-5], length=len(self.body))
        self.assertEqual(self.answer()[0], 502)
        self.assertFalse((self.config.store / "objects").exists())

    def test_http_incomplete_read_is_bounded_and_never_published(self):
        class Truncated(Response):
            def read(self, count):
                raise http.client.IncompleteRead(b"", len(self.body.getvalue()))
        self.origins.routes[self.urls[0]] = lambda _: Truncated(self.body)
        self.assertEqual(self.answer()[0], 502)
        self.assertFalse((self.config.store / "objects").exists())

    def test_interrupted_exact_transfer_resumes_at_the_verified_prefix(self):
        attempts = []
        def interrupted(headers):
            attempts.append(dict(headers))
            if not headers:
                return Response(self.body, fail_after=7)
            self.assertEqual(headers, {"Range": "bytes=7-"})
            return Response(self.body[7:], status=206, content_range=f"bytes 7-{len(self.body)-1}/{len(self.body)}")
        self.origins.routes[self.urls[0]] = interrupted
        self.assertEqual(self.backend.get(self.resource)[0].read_bytes(), self.body)
        self.assertEqual(attempts, [{}, {"Range": "bytes=7-"}])

    def test_range_ignoring_origin_restarts_and_identical_archive_fallback_works(self):
        attempts = []
        def ignored(headers):
            attempts.append(dict(headers))
            return Response(self.body, fail_after=7) if not headers else Response(self.body)
        self.origins.routes[self.urls[0]] = ignored
        self.assertEqual(self.backend.get(self.resource)[0].read_bytes(), self.body)
        self.assertEqual(attempts, [{}, {"Range": "bytes=7-"}])
        resource = replace(self.resource, target="/arch/second/seeddesk/" + self.record.filename)
        self.origins.routes[self.urls[0]] = 404
        self.origins.routes[self.urls[0] + ".sig"] = 404
        self.origins.routes[self.urls[1]] = self.body
        self.origins.routes[self.urls[1] + ".sig"] = self.signature
        fresh = self.backend_for(replace(self.config, store=self.root / "fallback"))
        self.assertEqual(fresh.get(resource)[0].read_bytes(), self.body)

    def test_corrupt_cached_payload_and_signature_are_revalidated(self):
        path, detached = self.backend.get(self.resource)
        os.chmod(path, 0o644)
        atomic_file.write_bytes(path, b"corrupt cache")
        self.assertEqual(self.backend.get(self.resource)[0].read_bytes(), self.body)
        os.chmod(detached, 0o644)
        atomic_file.write_bytes(detached, b"bad signature")
        self.assertEqual(self.backend.get(self.resource)[1].read_bytes(), self.signature)

    def test_config_round_trip_and_guest_forward_command_keep_one_exact_allowlist(self):
        self.config = replace(self.config, external=((store.digest(b'authored external'), 'https://external.fixture/browser.zip'),))
        manifest = self.root / "manifest.json"
        bootstrap = self.root / "bootstrap.pkg.tar.zst"
        command = store.serve_command(config=self.config, manifest=manifest, bootstrap=bootstrap)
        restored, restored_bootstrap = store.read_config(manifest)
        self.assertEqual((restored, restored_bootstrap), (self.config, bootstrap))
        self.assertEqual(Path(command[1]).name, "arch_package_store_server.py")
        self.assertTrue(Path(command[1]).is_file())
        self.assertIn(f"guestfwd=tcp:{store.GUEST_ADDRESS}:{store.GUEST_PORT}-cmd:", store.guestfwd_rule(command))

    def test_external_resources_use_the_shared_digest_checked_allowlist(self):
        body = b'authored browser fixture'
        sha256 = store.digest(body)
        self.backend.config = replace(self.config, external=((sha256, 'https://external.fixture/browser.zip'),))
        path = self.config.store / 'external' / sha256 / 'browser.zip'
        path.parent.mkdir(parents=True)
        atomic_file.write_bytes(path, body)
        status, _, delivered = self.answer('/external/' + sha256 + '/browser.zip')
        self.assertEqual((status, delivered), (200, body))
        self.assertEqual(self.answer('/external/' + sha256 + '/other.zip')[0], 404)
        self.assertEqual(self.answer('/external/' + '0' * 64 + '/browser.zip')[0], 404)
        self.assertEqual(self.answer('/ubuntu/external-only/pool/other.pkg')[0], 404)
        self.assertFalse(self.origins.calls)

    def test_builder_counters_use_the_existing_content_free_vocabulary(self):
        self.backend.get(self.resource)
        counters = builder_status.StoreCounters(self.log)
        self.assertTrue(counters.refresh())
        self.assertEqual((counters.resources, counters.bytes, counters.origin_failures), (1, len(self.body), 0))
        self.origins.routes[self.urls[0] + ".sig"] = 404
        other = self.backend_for(replace(self.config, store=self.root / "missing"))
        with self.assertRaises(store.StoreError):
            other.get(self.resource)
        counters.refresh()
        self.assertGreater(counters.origin_failures, 0)
        self.assertGreater(counters.origin_attempts, 0)

    def test_entry_lock_is_held_during_transfer_and_explicitly_unlocked(self):
        lock_path = self.config.store / ".locks" / self.resource.key[:2]
        original = self.origins
        def check_lock(url, timeout, headers):
            self.assert_entry_lock(lock_path, acquired=False)
            return original(url, timeout, headers)
        self.backend.opener = check_lock
        self.backend.get(self.resource)
        self.assert_entry_lock(lock_path, acquired=True)

    def test_cleanup_is_bounded_preserves_active_objects_and_advances_buckets(self):
        path, _ = self.backend.get(self.resource)
        stale = self.config.store / "objects" / "00" / ("0" * 64)
        stale.mkdir(parents=True)
        atomic_file.write_bytes(stale / "data", b"old")
        os.utime(stale, (0, 0))
        self.assertTrue(store.prepare_store(self.config))
        self.assertFalse(stale.exists())
        self.assertTrue(path.exists())
        self.assertEqual((self.config.store / ".cleanup-cursor").read_text(), "16")
        self.assertTrue(store.prepare_store(self.config))
        self.assertEqual((self.config.store / ".cleanup-cursor").read_text(), "32")
