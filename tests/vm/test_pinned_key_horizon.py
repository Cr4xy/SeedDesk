"""
All in-tree pinned keys (X.Org/Mesa, guest OpenPGP) and TLS fixture certs must stay valid past
committed HORIZON (never wall clock), or be checked at a pinned snapshot date (Arch keyring).
Prevents sudden universal build/package failures on expiry (Ubuntu apt trust is outside scope; see
docs/agents/reference/VM_GUEST_RECIPES.md).
"""

from __future__ import annotations

import dataclasses
import datetime
import inspect
import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
for path in (ROOT / "scripts", ROOT / "tests/vm"):
    if os.fspath(path) not in sys.path:
        sys.path.insert(0, os.fspath(path))
import release_signatures  # noqa: E402
from vm_acceptance import arch_guest  # noqa: E402
from vm_acceptance.arch_packages import store as arch_store  # noqa: E402

UTC = datetime.timezone.utc
#: Until when every pinned key and certificate must stay valid: a committed date, never the clock.
HORIZON = datetime.datetime(2031, 11, 30, tzinfo=UTC)
#: Pinned keys that expire before the horizon, by primary fingerprint, with the day their earliest key or subkey
#: expires. Their owners have published no later expiry yet. The list may only shrink: refresh a key's file from the
#: key its owner publishes once it carries a later date, and remove its entry; any other key expiring early fails.
EXPIRING_BEFORE_HORIZON = {
    # Alan Coopersmith's X.Org release-signing keys.
    "4A193C06D35E7C670FA4EF0BA2FB9E081F2D130E": "2028-04-19",
    "3AB285232C46AE43D8E192F4DAB0F78EA6E7E2D2": "2028-10-24",
}
KEY_FILES = ("scripts/release-signing-keys/*.asc", "tests/vm/vm_acceptance/**/*.asc")
#: Certificates test fixtures serve over TLS, which a client judges against its clock.
CERTIFICATES = ("apps/settings/fixtures/proxy-https-cert.der",)


def pinned_keys() -> list[Path]:
    return sorted({path for pattern in KEY_FILES for path in ROOT.glob(pattern)})


def earliest_expiry(path: Path) -> tuple[str, datetime.datetime | None]:
    """The key file's primary fingerprint and the earliest day its primary key or any subkey expires."""

    armored = path.read_bytes()
    fingerprint, _subkeys = release_signatures.key_fingerprints(armored)
    with tempfile.TemporaryDirectory(prefix="seeddesk-key-horizon-") as directory:
        keyring = release_signatures.PrivateKeyring(Path(directory) / "home", (armored,))
        records = keyring.describe_key(fingerprint)
    dates = [record.expires for record in records if record.expires is not None]
    return fingerprint, min(dates) if dates else None


def _length(data: bytes, at: int) -> tuple[int, int]:
    first = data[at]
    if first < 0x80:
        return first, at + 1
    count = first & 0x7F
    return int.from_bytes(data[at + 1:at + 1 + count], "big"), at + 1 + count


def _children(data: bytes, start: int, end: int) -> list[tuple[int, int, int]]:
    """(tag, content start, content end) of each DER element between `start` and `end`."""

    found = []
    while start < end:
        tag = data[start]
        length, content = _length(data, start + 1)
        found.append((tag, content, content + length))
        start = content + length
    return found


def certificate_not_after(der: bytes) -> datetime.datetime:
    """The end of an X.509 certificate's validity: tbsCertificate's validity, after the optional version, the
    serial number, the signature algorithm and the issuer."""

    [(_, start, end)] = _children(der, 0, len(der))[:1]
    tbs_tag, tbs_start, tbs_end = _children(der, start, end)[0]
    fields = _children(der, tbs_start, tbs_end)
    if fields[0][0] == 0xA0:
        fields = fields[1:]
    validity = fields[3]
    _not_before, (tag, value_start, value_end) = _children(der, validity[1], validity[2])
    text = der[value_start:value_end].decode("ascii")
    form = "%y%m%d%H%M%SZ" if tag == 0x17 else "%Y%m%d%H%M%SZ"
    return datetime.datetime.strptime(text, form).replace(tzinfo=UTC)


class PinnedKeysOutliveTheHorizon(unittest.TestCase):
    def test_every_pinned_key_is_valid_at_the_horizon_unless_listed_with_its_date(self):
        keys = pinned_keys()
        self.assertGreaterEqual(len(keys), 6, "the release-signing keys and the Fedora key were not found")
        early = {}
        for path in keys:
            fingerprint, expires = earliest_expiry(path)
            if expires is not None and expires <= HORIZON:
                early[fingerprint] = f"{expires:%Y-%m-%d}"
        self.assertEqual(early, EXPIRING_BEFORE_HORIZON,
                         "a pinned key expires before the horizon, or a listed one no longer does: refresh the key "
                         "file from the key its owner publishes now, or remove its entry once it outlives the "
                         "horizon")

    def test_every_listed_key_is_still_pinned(self):
        names = {path.stem for path in pinned_keys()}
        self.assertLessEqual(set(EXPIRING_BEFORE_HORIZON), names)

    def test_the_arch_keyring_is_judged_as_of_its_snapshot_not_the_clock(self):
        reference = arch_guest.SIGNATURE_REFERENCE_TIME
        self.assertEqual(reference, arch_store.snapshot_reference_time(arch_guest.SNAPSHOT))
        self.assertLess(datetime.datetime.fromtimestamp(reference, UTC), HORIZON)
        # Neither the verifier nor the store's configuration can be made without that moment.
        parameter = inspect.signature(arch_store.GpgVerifier).parameters["reference_time"]
        self.assertIs(parameter.default, inspect.Parameter.empty)
        field = {value.name: value for value in dataclasses.fields(arch_store.StoreConfig)}["reference_time"]
        self.assertIs(field.default, dataclasses.MISSING)

    def test_every_fixture_certificate_is_valid_at_the_horizon(self):
        served = {path.relative_to(ROOT).as_posix() for path in ROOT.glob("apps/*/fixtures/*cert*")}
        self.assertEqual(served, set(CERTIFICATES), "list every fixture certificate in CERTIFICATES")
        for name in CERTIFICATES:
            with self.subTest(certificate=name):
                self.assertGreater(certificate_not_after((ROOT / name).read_bytes()), HORIZON)


class TheCertificateReaderReadsValidity(unittest.TestCase):
    def test_both_time_forms_are_read(self):
        def element(tag: int, content: bytes) -> bytes:
            return bytes([tag, len(content)]) + content

        def certificate(not_after: bytes, tag: int, version: bool) -> bytes:
            validity = element(0x30, element(0x17, b"200101000000Z") + element(tag, not_after))
            fields = (element(0xA0, element(0x02, b"\x02")) if version else b"") + element(0x02, b"\x01") \
                + element(0x30, b"") + element(0x30, b"") + validity
            return element(0x30, element(0x30, fields) + element(0x30, b"") + element(0x03, b"\x00"))

        self.assertEqual(certificate_not_after(certificate(b"300102030405Z", 0x17, True)),
                         datetime.datetime(2030, 1, 2, 3, 4, 5, tzinfo=UTC))
        self.assertEqual(certificate_not_after(certificate(b"21260920191857Z", 0x18, False)),
                         datetime.datetime(2126, 9, 20, 19, 18, 57, tzinfo=UTC))


if __name__ == "__main__":
    unittest.main()
