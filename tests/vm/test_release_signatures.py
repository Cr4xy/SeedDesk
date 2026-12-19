#!/usr/bin/env python3

from __future__ import annotations

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import native_sources  # noqa: E402
import atomic_file  # noqa: E402
import release_signatures  # noqa: E402
from throwaway_gpg_keys import ThrowawayKeys  # noqa: E402


KEYS = ROOT / "scripts" / "release-signing-keys"
# Peter Hutterer's key, whose signing key is its primary key, and Alan
# Coopersmith's older key, which signs with a subkey.
PRIMARY = "3C2C43D9447D5938EF4551EBE23B7E70B467F0BF"
SUBKEY_OWNER = "4A193C06D35E7C670FA4EF0BA2FB9E081F2D130E"
SUBKEY = "2F7DBCAD5B30E668BBD516C1CFDF148828C642A7"


def status(*lines: str) -> bytes:
    return "".join(f"[GNUPG:] {line}\n" for line in lines).encode()


class FakeGpg:

    def __init__(self, verify: bytes, returncode: int = 0) -> None:
        self.verify = verify
        self.returncode = returncode
        self.calls: list[tuple[list[str], dict]] = []

    def __call__(self, arguments, **kwargs):
        self.calls.append((arguments, kwargs))
        if "--verify" in arguments:
            return subprocess.CompletedProcess(arguments, self.returncode, self.verify, b"")
        return subprocess.CompletedProcess(arguments, 0, b"", b"")


class PinnedKeyFiles(unittest.TestCase):
    """Every pinned key file holds exactly the key its name pins, and every key
    a source's policy names is one of them."""

    def test_each_file_holds_the_primary_key_its_name_states(self) -> None:
        files = sorted(KEYS.glob("*.asc"))
        self.assertTrue(files)
        for path in files:
            with self.subTest(key=path.name):
                primary, _ = release_signatures.key_fingerprints(path.read_bytes())
                self.assertEqual(primary, path.stem)
        primary, subkeys = release_signatures.key_fingerprints((KEYS / f"{SUBKEY_OWNER}.asc").read_bytes())
        self.assertIn(SUBKEY, subkeys)

    def test_every_key_a_policy_names_is_pinned_and_none_is_left_over(self) -> None:
        named = {key for source in native_sources.UPSTREAMS for key in source.signing_keys}
        self.assertEqual(named, {path.stem for path in KEYS.glob("*.asc")})
        for source in native_sources.UPSTREAMS:
            with self.subTest(source=source.name):
                self.assertEqual(bool(source.signing_keys), source.never_automatic is None)

    def test_an_armored_key_whose_checksum_fails_is_refused(self) -> None:
        text = (KEYS / f"{PRIMARY}.asc").read_text()
        lines = text.splitlines()
        checksum = next(index for index, line in enumerate(lines) if line.startswith("="))
        lines[checksum] = "=AAAA"
        with self.assertRaisesRegex(release_signatures.SignatureError, "checksum"):
            release_signatures.key_fingerprints("\n".join(lines).encode())
        with self.assertRaisesRegex(release_signatures.SignatureError, "not an armored"):
            release_signatures.key_fingerprints(b"plain text")


class PrivateKeyringTests(unittest.TestCase):
    def test_every_command_is_isolated_from_the_accounts_keyring_and_keyservers(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary) / "home"
            gpg = FakeGpg(status(f"VALIDSIG {SUBKEY} 2026-01-01 1 0 4 0 22 8 00 {SUBKEY_OWNER}"))
            keyring = release_signatures.PrivateKeyring(home, [b"one key", b"another"], run=gpg,
                                                        options=("--trust-model", "always"))
            verification = keyring.verify(Path(temporary) / "archive", b"signature")
            self.assertEqual(verification.signers, (release_signatures.Signer(SUBKEY, SUBKEY_OWNER),))
            self.assertFalse(verification.refused())
            self.assertEqual([kwargs.get("input") for _, kwargs in gpg.calls[:2]], [b"one key", b"another"])
            for arguments, kwargs in gpg.calls:
                for option in ("--no-options", "--batch", "--no-autostart", "--no-auto-key-retrieve",
                               "--status-fd=1", "--trust-model"):
                    self.assertIn(option, arguments)
                self.assertEqual(arguments[arguments.index("--homedir") + 1], str(home))
                self.assertEqual(kwargs["env"], {"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
            with self.assertRaisesRegex(release_signatures.SignatureError, "fresh private keyring"):
                release_signatures.PrivateKeyring(home, [], run=gpg)

    def test_a_reference_time_freezes_gpgs_clock_for_every_command_and_only_when_given(self) -> None:
        answer = status(f"VALIDSIG {PRIMARY} 2026-01-01 1 0 4 0 22 8 00 {PRIMARY}")
        with tempfile.TemporaryDirectory() as temporary:
            judged = FakeGpg(answer)
            keyring = release_signatures.PrivateKeyring(Path(temporary) / "judged", [b"key"], run=judged,
                                                        reference_time=1791244799)
            keyring.verify(Path(temporary) / "archive", b"signature")
            self.assertEqual(len(judged.calls), 2)
            for arguments, _ in judged.calls:
                self.assertEqual(arguments[arguments.index("--faked-system-time") + 1], "20261005T235959!")
            now = FakeGpg(answer)
            release_signatures.PrivateKeyring(Path(temporary) / "now", [b"key"], run=now).verify(
                Path(temporary) / "archive", b"signature")
            self.assertFalse(any("--faked-system-time" in arguments for arguments, _ in now.calls))
            for invalid in (0, -5, 1.5, "1791244799", True):
                with self.subTest(moment=invalid), \
                     self.assertRaisesRegex(release_signatures.SignatureError, "reference time"):
                    release_signatures.PrivateKeyring(Path(temporary) / f"invalid-{invalid!r}", [], run=now,
                                                      reference_time=invalid)

    def test_an_absent_or_oversized_signature_is_refused_before_gpg_runs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            gpg = FakeGpg(b"")
            keyring = release_signatures.PrivateKeyring(Path(temporary) / "home", [], run=gpg)
            for signature in (b"", b"x" * (release_signatures.MAX_SIGNATURE_BYTES + 1)):
                with self.assertRaisesRegex(release_signatures.SignatureError, "absent or too large"):
                    keyring.verify(Path(temporary) / "archive", signature)
            self.assertFalse(any("--verify" in arguments for arguments, _ in gpg.calls))


class PinnedKeysTests(unittest.TestCase):
    def verify(self, answer: bytes, returncode: int = 0, *, keys=(PRIMARY,), directory: Path = KEYS):
        gpg = FakeGpg(answer, returncode)
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "archive.tar.xz"
            atomic_file.write_bytes(archive, b"release")
            signer = release_signatures.PinnedKeys(keys, directory=directory, run=gpg).verify(archive, b"sig")
        imports = [kwargs["input"] for arguments, kwargs in gpg.calls if "--import" in arguments]
        return signer, imports

    def test_a_signature_by_a_pinned_key_or_its_subkey_is_accepted(self) -> None:
        signer, imports = self.verify(status(f"VALIDSIG {PRIMARY} 2026-01-01 1 0 4 0 22 8 00 {PRIMARY}"))
        self.assertEqual(signer.primary_key, PRIMARY)
        self.assertEqual(imports, [(KEYS / f"{PRIMARY}.asc").read_bytes()])
        signer, _ = self.verify(status(f"VALIDSIG {SUBKEY} 2026-01-01 1 0 4 0 22 8 00 {SUBKEY_OWNER}"),
                                keys=(SUBKEY_OWNER,))
        self.assertEqual(signer.signing_key, SUBKEY)

    def test_a_key_nobody_pinned_is_named_and_refused(self) -> None:
        with self.assertRaisesRegex(release_signatures.SignatureError,
                                    "made by key DEADBEEFDEADBEEF, which SeedDesk does not pin"):
            self.verify(status("ERRSIG DEADBEEFDEADBEEF 1 8 00 1 9", "NO_PUBKEY DEADBEEFDEADBEEF"), 2)
        other = "A" * 40
        with self.assertRaisesRegex(release_signatures.SignatureError, f"made by {other}"):
            self.verify(status(f"VALIDSIG {other} 2026-01-01 1 0 4 0 22 8 00 {other}"))

    def test_each_refusal_says_what_gpg_refused(self) -> None:
        good = f"VALIDSIG {PRIMARY} 2026-01-01 1 0 4 0 22 8 00 {PRIMARY}"
        for refused, reason in (
                (status("BADSIG 14706DBE1E4B4540 someone"), "does not match the downloaded file"),
                (status(good, "EXPKEYSIG 14706DBE1E4B4540 y"), "which has expired"),
                (status(good, "REVKEYSIG 14706DBE1E4B4540 y"), "which its owner has revoked"),
                (status(good, "EXPSIG 14706DBE1E4B4540 y"), "the signature itself has expired"),
                (status("ERRSIG 14706DBE1E4B4540 1 8 00 1 4"), "could not check the signature"),
                (b"", "found no valid signature")):
            with self.subTest(status=refused), self.assertRaisesRegex(release_signatures.SignatureError, reason):
                self.verify(refused)

    def test_a_refreshed_key_file_is_named_by_its_repository_path(self) -> None:
        self.assertEqual(release_signatures.PinnedKeys([PRIMARY]).shown_path(PRIMARY),
                         f"scripts/release-signing-keys/{PRIMARY}.asc")

    def test_a_key_file_that_holds_another_key_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            shutil.copy2(KEYS / f"{SUBKEY_OWNER}.asc", directory / f"{PRIMARY}.asc")
            with self.assertRaisesRegex(release_signatures.SignatureError, "does not hold the key its name pins"):
                self.verify(status(f"VALIDSIG {PRIMARY} 2026-01-01 1 0 4 0 22 8 00 {PRIMARY}"),
                            directory=directory)
        with self.assertRaisesRegex(release_signatures.SignatureError, "full fingerprint"):
            release_signatures.PinnedKeys(["14706DBE1E4B4540"])


class RefusalsWithThrowawayKeys(unittest.TestCase):
    """Real `gpg` refuses signatures by throwaway keys made here, never the
    pinned ones, and each refusal says what happened and which key it was."""

    EXPIRED_OWNER = "Expired Signer (release: test) <expired@example.invalid>"
    SUBKEY_OWNER = "Subkey Signer <subkey@example.invalid>"
    REVOKED_OWNER = "Revoked Signer <revoked@example.invalid>"
    GOOD_OWNER = "Good Signer <good@example.invalid>"
    UNPINNED_OWNER = "Unpinned Signer <unpinned@example.invalid>"

    @classmethod
    def setUpClass(cls) -> None:
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name)
        keys = ThrowawayKeys(root / "maker")
        cls.addClassCleanup(keys.close)
        cls.pins = root / "pins"
        cls.pins.mkdir()
        cls.archive = root / "release.tar.xz"
        atomic_file.write_bytes(cls.archive, b"a release archive\n")
        cls.other_archive = root / "other.tar.xz"
        atomic_file.write_bytes(cls.other_archive, b"another release archive\n")

        cls.expired = keys.make(cls.EXPIRED_OWNER, "1d")
        cls.subkey_primary = keys.make(cls.SUBKEY_OWNER)
        keys.add_signing_subkey(cls.subkey_primary, "1d")
        cls.subkey = keys.fingerprints(cls.SUBKEY_OWNER)[1]
        cls.revoked = keys.make(cls.REVOKED_OWNER)
        cls.good = keys.make(cls.GOOD_OWNER)
        cls.unpinned = keys.make(cls.UNPINNED_OWNER)
        cls.signatures = {fingerprint: keys.sign(fingerprint, cls.archive)
                          for fingerprint in (cls.expired, cls.subkey_primary, cls.revoked, cls.good,
                                              cls.unpinned)}
        keys.revoke(cls.revoked)
        for fingerprint in (cls.expired, cls.subkey_primary, cls.revoked, cls.good):
            keys.export(fingerprint, cls.pins)

    def verify(self, pinned: str, signed_by: str, path: Path | None = None) -> release_signatures.Signer:
        return release_signatures.PinnedKeys([pinned], directory=self.pins).verify(
            path or self.archive, self.signatures[signed_by])

    def refusal(self, pinned: str, signed_by: str, path: Path | None = None) -> str:
        with self.assertRaises(release_signatures.SignatureError) as refused:
            self.verify(pinned, signed_by, path)
        return str(refused.exception)

    def test_a_valid_signature_by_a_pinned_throwaway_key_is_accepted(self) -> None:
        self.assertEqual(self.verify(self.good, self.good).primary_key, self.good)

    def test_an_expired_key_is_named_with_its_owner_expiry_date_and_file_to_refresh(self) -> None:
        message = self.refusal(self.expired, self.expired)
        self.assertIn(f"key {self.expired} ({self.EXPIRED_OWNER}), which expired on 2020-01-02 "
                      f"according to {self.pins / f'{self.expired}.asc'}", message)
        self.assertIn(f"refresh {self.pins / f'{self.expired}.asc'} from the key its owner publishes now", message)
        self.assertIn("SeedDesk accepts no signature from an expired key", message)

    def test_an_expired_signing_subkey_names_the_subkey_and_its_pinned_key(self) -> None:
        message = self.refusal(self.subkey_primary, self.subkey_primary)
        self.assertIn(f"subkey {self.subkey} of key {self.subkey_primary} ({self.SUBKEY_OWNER}), "
                      "which expired on 2020-01-02", message)
        self.assertIn(f"refresh {self.pins / f'{self.subkey_primary}.asc'}", message)

    def test_a_revoked_key_is_named_and_not_called_expired(self) -> None:
        message = self.refusal(self.revoked, self.revoked)
        self.assertIn(f"key {self.revoked} ({self.REVOKED_OWNER}), which its owner has revoked", message)
        self.assertNotIn("expired", message)

    def test_a_signature_over_other_bytes_is_called_a_mismatch(self) -> None:
        message = self.refusal(self.good, self.good, self.other_archive)
        self.assertIn(f"does not match the downloaded file: key {self.good} ({self.GOOD_OWNER}) "
                      "did not sign these bytes", message)
        self.assertNotIn("expired", message)
        self.assertNotIn("revoked", message)

    def test_a_key_nobody_pinned_is_called_unpinned(self) -> None:
        message = self.refusal(self.good, self.unpinned)
        self.assertIn(f"made by key {self.unpinned[-16:]}, which SeedDesk does not pin", message)
        self.assertNotIn("expired", message)

