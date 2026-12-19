#!/usr/bin/env python3
"""
Verify detached OpenPGP release signatures in an isolated gpg home (no user keyring, keyserver, or
auto-retrieval), reading only --status-fd at current time (Arch package store passes a frozen
reference_time).
key_fingerprints parses armored keys without gpg so tests can verify pinned key files match their
filenames.
"""

from __future__ import annotations

import base64
import binascii
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass
import datetime
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import atomic_file


#: A detached signature is a few hundred bytes; anything far larger is not one.
MAX_SIGNATURE_BYTES = 64 * 1024
#: A pinned public key, armored, with its user IDs and self-signatures.
MAX_KEY_BYTES = 256 * 1024
GPG = "/usr/bin/gpg"
#: Status tags after which no signature counts, whatever else `gpg` said.
REFUSING_TAGS = frozenset({"BADSIG", "ERRSIG", "EXPKEYSIG", "EXPSIG", "REVKEYSIG"})
FINGERPRINT = re.compile(r"[0-9A-F]{40}\Z")
#: Where the release-signing keys SeedDesk pins are kept, one armored file
#: per primary key, named by that key's fingerprint.
PINNED_KEY_DIRECTORY = Path(__file__).resolve().with_name("release-signing-keys")


class SignatureError(ValueError):
    """A signature could not be verified, or did not satisfy the policy."""


@dataclass(frozen=True)
class Signer:

    #: The (sub)key whose signature `gpg` checked.
    signing_key: str
    #: The primary key that subkey belongs to; the key a person trusts.
    primary_key: str


@dataclass(frozen=True)
class Verification:
    tags: tuple[str, ...]
    signers: tuple[Signer, ...]
    unknown_keys: tuple[str, ...] = ()
    expired_keys: tuple[str, ...] = ()
    revoked_keys: tuple[str, ...] = ()
    bad_keys: tuple[str, ...] = ()

    def refused(self) -> bool:
        return "VALIDSIG" not in self.tags or bool(REFUSING_TAGS.intersection(self.tags)) \
            or not self.signers


def faked_system_time(moment: int) -> str:
    """`gpg`'s `--faked-system-time` value that freezes its clock at `moment`,
    in seconds since the epoch: every check, from importing keys to building
    the trust database and verifying, then happens at that one instant."""

    if type(moment) is not int or moment <= 0:
        raise ValueError("a signature reference time must be a positive whole number of seconds")
    return datetime.datetime.fromtimestamp(moment, datetime.timezone.utc).strftime("%Y%m%dT%H%M%S") + "!"


class PrivateKeyring:
    """
    Isolated gpg home holding only caller-supplied keys; subclasses set error and options passed to
    every command.
    With reference_time (epoch seconds), gpg's clock is frozen at that instant for all import,
    trustdb, expiry, and revocation checks.
    """

    error: type[ValueError] = SignatureError

    def __init__(self, home: Path, keys: Iterable[bytes], *, options: Sequence[str] = (),
                 executable: str = GPG, run: Callable = subprocess.run,
                 reference_time: int | None = None) -> None:
        self.home = home
        self.executable = executable
        self.run = run
        self.reference_time = reference_time
        try:
            clock = () if reference_time is None else ("--faked-system-time", faked_system_time(reference_time))
        except ValueError as error:
            raise self.error(str(error)) from error
        self.options = (*clock, *options)
        if home.exists():
            raise self.error("signature verification needs a fresh private keyring directory")
        home.mkdir(mode=0o700, parents=True)
        for key in keys:
            self.command(["--import"], input=key)

    def command(self, arguments: list[str], *, tolerate_failure: bool = False, **kwargs) -> bytes:
        try:
            result = self.run([self.executable, "--no-options", "--homedir", str(self.home),
                               "--batch", "--no-autostart", "--no-auto-key-retrieve",
                               *self.options, "--status-fd=1", *arguments],
                              capture_output=True, timeout=30, check=False,
                              env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, **kwargs)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise self.error("the signature verifier could not run") from error
        if result.returncode != 0 and not tolerate_failure:
            raise self.error("the signature verifier rejected the input")
        return result.stdout

    def verify(self, path: Path, signature: bytes, *, tolerate_failure: bool = False) -> Verification:
        """
        Check signature over path without enforcing caller trust policy (callers check
        Verification.refused and policy).
        With tolerate_failure, gpg refusals still return parsed status fields such as unknown_keys.
        """

        if not 0 < len(signature) <= MAX_SIGNATURE_BYTES:
            raise self.error("a required signature is absent or too large")
        with tempfile.TemporaryDirectory(dir=self.home, prefix="verify-") as directory:
            detached = Path(directory) / "signature"
            atomic_file.write_bytes(detached, signature)
            status = self.command(["--verify", str(detached), str(path)],
                                  tolerate_failure=tolerate_failure).decode("ascii", "replace")
        tags = []
        signers = []
        named: dict[str, list[str]] = {"NO_PUBKEY": [], "EXPKEYSIG": [], "REVKEYSIG": [], "BADSIG": []}
        for line in status.splitlines():
            if line.startswith("[GNUPG:] "):
                fields = line[len("[GNUPG:] "):].split()
                if not fields:
                    continue
                tags.append(fields[0])
                if fields[0] == "VALIDSIG" and len(fields) >= 11:
                    signers.append(Signer(fields[1], fields[10]))
                elif fields[0] in named and len(fields) >= 2:
                    named[fields[0]].append(fields[1].upper())
        return Verification(tuple(tags), tuple(signers), tuple(named["NO_PUBKEY"]),
                            expired_keys=tuple(named["EXPKEYSIG"]), revoked_keys=tuple(named["REVKEYSIG"]),
                            bad_keys=tuple(named["BADSIG"]))

    def describe_key(self, fingerprint: str) -> list["KeyRecord"]:

        listing = self.command(["--with-colons", "--fixed-list-mode", "--with-subkey-fingerprint",
                                "--list-keys", fingerprint]).decode("utf-8", "replace")
        return key_records(listing)


class PinnedKeys:
    """
    Accept signatures only from caller-named primary keys pinned as one armored file per
    fingerprint; never trusts keys on sight.
    Refuses unknown, expired, revoked, or unverifiable signatures naming the key, with owner, expiry
    date, and key file for expired keys.
    """

    def __init__(self, fingerprints: Iterable[str], *, directory: Path = PINNED_KEY_DIRECTORY,
                 executable: str = GPG, run: Callable = subprocess.run) -> None:
        self.fingerprints = frozenset(fingerprints)
        if not self.fingerprints or any(FINGERPRINT.fullmatch(value) is None for value in self.fingerprints):
            raise SignatureError("a pinned signing key must be named by its full fingerprint")
        self.directory = directory
        self.executable = executable
        self.run = run

    def keys(self) -> list[bytes]:
        found = []
        for fingerprint in sorted(self.fingerprints):
            path = self.key_path(fingerprint)
            try:
                raw = path.read_bytes()
            except OSError as error:
                raise SignatureError(f"the pinned signing key {fingerprint} is missing: {error}") from error
            if len(raw) > MAX_KEY_BYTES:
                raise SignatureError(f"the pinned signing key {fingerprint} is too large")
            primary, _ = key_fingerprints(raw)
            if primary != fingerprint:
                raise SignatureError(f"{path.name} does not hold the key its name pins")
            found.append(raw)
        return found

    def key_path(self, fingerprint: str) -> Path:
        return self.directory / f"{fingerprint}.asc"

    def shown_path(self, fingerprint: str) -> str:
        """The key file's path as someone refreshing it would type it."""

        path = self.key_path(fingerprint)
        try:
            return str(path.relative_to(PINNED_KEY_DIRECTORY.parents[1]))
        except ValueError:
            return str(path)

    def verify(self, path: Path, signature: bytes) -> Signer:

        if shutil.which(self.executable) is None and self.run is subprocess.run:
            raise SignatureError(f"this machine has no {self.executable} to check the signature with")
        with tempfile.TemporaryDirectory(prefix="seeddesk-release-signature-") as directory:
            keyring = PrivateKeyring(Path(directory) / "home", self.keys(),
                                     options=("--trust-model", "always"),
                                     executable=self.executable, run=self.run)
            verification = keyring.verify(path, signature, tolerate_failure=True)
            if verification.refused():
                raise SignatureError(self.refusal(verification, keyring))
        accepted = [signer for signer in verification.signers if signer.primary_key in self.fingerprints]
        if len(accepted) != len(verification.signers) or not accepted:
            unknown = ", ".join(sorted({signer.primary_key for signer in verification.signers}
                                       - self.fingerprints))
            raise SignatureError(f"the signature was made by {unknown}, which SeedDesk does not pin "
                                 "for this source")
        return accepted[0]

    def refusal(self, verification: Verification, keyring: PrivateKeyring) -> str:

        if verification.unknown_keys and not verification.signers:
            return (f"the signature was made by key {', '.join(verification.unknown_keys)}, "
                    "which SeedDesk does not pin for this source")
        if verification.bad_keys:
            signer = self.owned(verification.bad_keys[0], keyring)
            return (f"the signature does not match the downloaded file: {signer} did not sign these bytes, "
                    "so the file was changed or the signature belongs to another file")
        if verification.revoked_keys:
            signer = self.owned(verification.revoked_keys[0], keyring)
            return (f"the signature was made with {signer}, which its owner has revoked; "
                    "SeedDesk accepts no signature from a revoked key")
        if verification.expired_keys:
            return self.expired(verification.expired_keys[0], keyring)
        if "EXPSIG" in verification.tags:
            return "the signature itself has expired: its signer gave it an end date that has passed"
        if "ERRSIG" in verification.tags:
            return "gpg could not check the signature: it is damaged or uses an algorithm this gpg does not support"
        return "gpg found no valid signature in the signature file"

    def find(self, key_id: str, keyring: PrivateKeyring) -> tuple[str, KeyRecord, KeyRecord] | None:
        """The pinned key holding `key_id` as its primary key or a subkey:
        its fingerprint, its primary key and the (sub)key itself, as the key
        file the keyring was given states them."""

        for fingerprint in sorted(self.fingerprints):
            records = keyring.describe_key(fingerprint)
            for record in records:
                if record.fingerprint.endswith(key_id.upper()):
                    return fingerprint, records[0], record
        return None

    def owned(self, key_id: str, keyring: PrivateKeyring) -> str:
        return self.name(key_id, self.find(key_id, keyring))

    @staticmethod
    def name(key_id: str, found: tuple[str, KeyRecord, KeyRecord] | None) -> str:
        if found is None:
            return f"key {key_id}"
        fingerprint, primary, record = found
        named = f"key {fingerprint} ({primary.owner or 'no user ID'})"
        return named if record is primary else f"subkey {record.fingerprint} of {named}"

    def expired(self, key_id: str, keyring: PrivateKeyring) -> str:
        found = self.find(key_id, keyring)
        if found is None:
            return (f"the signature was made with key {key_id}, which has expired and is in no key file "
                    "SeedDesk pins for this source; SeedDesk accepts no signature from an expired key")
        fingerprint, _, record = found
        path = self.shown_path(fingerprint)
        when = (f"on {record.expires:%Y-%m-%d} according to {path}" if record.expires is not None
                else f"although {path} gives it no expiry date")
        return (f"the signature was made with {self.name(key_id, found)}, which expired {when}. "
                f"SeedDesk accepts no signature from an expired key: refresh {path} from the key its owner "
                "publishes now, which carries a later expiry date, and check the new file before committing "
                "it, as docs/agents/reference/TESTING.md describes under \"Following newer upstream releases\"")




@dataclass(frozen=True)
class KeyRecord:

    fingerprint: str
    expires: datetime.datetime | None
    #: Its first user ID that is not revoked, or else its first; only a
    #: primary key has one.
    owner: str | None = None


def _unescape(value: str) -> str:
    """A colon-listing field, whose `:` and control bytes `gpg` writes as `\\xHH`."""

    raw = re.sub(rb"\\x([0-9A-Fa-f]{2})", lambda match: bytes([int(match.group(1), 16)]),
                 value.encode("utf-8", "surrogateescape"))
    return raw.decode("utf-8", "replace")


def key_records(listing: str) -> list[KeyRecord]:
    """The primary key first, then its subkeys, from `gpg --with-colons
    --fixed-list-mode --with-subkey-fingerprint` output for one key."""

    records: list[dict] = []
    user_ids: list[tuple[str, str]] = []
    for line in listing.splitlines():
        fields = line.split(":")
        kind = fields[0]
        if kind in ("pub", "sub") and len(fields) > 6:
            if kind == "pub" and records:
                raise SignatureError("a pinned key file must hold exactly one primary key")
            if kind == "sub" and not records:
                raise SignatureError("a key listing names a subkey before its primary key")
            expires = None
            if fields[6].isdigit():
                expires = datetime.datetime.fromtimestamp(int(fields[6]), datetime.timezone.utc)
            records.append({"fingerprint": "", "expires": expires, "owner": None})
        elif kind == "fpr" and len(fields) > 9 and records and not records[-1]["fingerprint"]:
            records[-1]["fingerprint"] = fields[9].upper()
        elif kind == "uid" and len(fields) > 9 and len(records) == 1:
            user_ids.append((fields[1], _unescape(fields[9])))
    if records and user_ids:
        # A revoked key marks every user ID revoked; its first one still names its owner.
        records[0]["owner"] = next((name for validity, name in user_ids if validity != "r"), user_ids[0][1])
    return [KeyRecord(**record) for record in records]


def dearmor(armored: bytes) -> bytes:

    try:
        text = armored.decode("ascii")
    except UnicodeDecodeError as error:
        raise SignatureError("an armored key is not ASCII") from error
    lines = text.replace("\r\n", "\n").split("\n")
    try:
        start = lines.index("-----BEGIN PGP PUBLIC KEY BLOCK-----")
        end = lines.index("-----END PGP PUBLIC KEY BLOCK-----", start)
    except ValueError as error:
        raise SignatureError("not an armored public key block") from error
    body = lines[start + 1:end]
    # Armor headers end at the first empty line.
    if "" in body:
        body = body[body.index("") + 1:]
    payload = [line for line in body if line and not line.startswith("=")]
    checksum = [line for line in body if line.startswith("=")]
    try:
        data = base64.b64decode("".join(payload), validate=True)
    except binascii.Error as error:
        raise SignatureError("an armored key has an invalid body") from error
    if checksum:
        try:
            expected = base64.b64decode(checksum[-1][1:], validate=True)
        except binascii.Error as error:
            raise SignatureError("an armored key has an invalid checksum line") from error
        if _crc24(data).to_bytes(3, "big") != expected:
            raise SignatureError("an armored key fails its checksum")
    return data


def _crc24(data: bytes) -> int:
    crc = 0xB704CE
    for byte in data:
        crc ^= byte << 16
        for _ in range(8):
            crc <<= 1
            if crc & 0x1000000:
                crc ^= 0x1864CFB
    return crc & 0xFFFFFF


def _packets(data: bytes) -> Iterable[tuple[int, bytes]]:
    position = 0
    while position < len(data):
        header = data[position]
        if not header & 0x80:
            raise SignatureError("a key holds a malformed packet header")
        if header & 0x40:  # new format
            tag = header & 0x3F
            first = data[position + 1]
            if first < 192:
                length, position = first, position + 2
            elif first < 224:
                length = ((first - 192) << 8) + data[position + 2] + 192
                position += 3
            elif first == 255:
                length = int.from_bytes(data[position + 2:position + 6], "big")
                position += 6
            else:
                raise SignatureError("a key uses partial packet lengths")
        else:  # old format
            tag = (header >> 2) & 0x0F
            kind = header & 0x03
            if kind == 3:
                raise SignatureError("a key uses an indeterminate packet length")
            size = 1 << kind
            length = int.from_bytes(data[position + 1:position + 1 + size], "big")
            position += 1 + size
        if position + length > len(data):
            raise SignatureError("a key packet runs past its end")
        yield tag, data[position:position + length]
        position += length


def _fingerprint(body: bytes) -> str:
    if not body or body[0] != 4:
        raise SignatureError("only version 4 keys are pinned")
    return hashlib.sha1(b"\x99" + len(body).to_bytes(2, "big") + body).hexdigest().upper()


def key_fingerprints(armored: bytes) -> tuple[str, tuple[str, ...]]:
    """The primary key's fingerprint and its subkeys' in one armored block.

    Exactly one primary key is accepted: a pinned file names one person's key.
    """

    primaries: list[str] = []
    subkeys: list[str] = []
    for tag, body in _packets(dearmor(armored)):
        if tag == 6:
            primaries.append(_fingerprint(body))
        elif tag == 14:
            subkeys.append(_fingerprint(body))
    if len(primaries) != 1:
        raise SignatureError("a pinned key file must hold exactly one primary key")
    return primaries[0], tuple(subkeys)
