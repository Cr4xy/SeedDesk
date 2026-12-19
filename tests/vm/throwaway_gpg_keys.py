"""
Throwaway OpenPGP keys for real `gpg` signature tests.
Keys are created, certified, and signed at fixed past timestamps so expiry never depends on today's
clock unless asked.
"""

from __future__ import annotations

import os
from pathlib import Path
import select
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import process_scope  # noqa: E402
import release_signatures  # noqa: E402


GPGCONF = "/usr/bin/gpgconf"
GPG_CONNECT_AGENT = "/usr/bin/gpg-connect-agent"
TOOL_ENVIRONMENT = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
MADE_AT = "20200101T000000"
SIGNED_AT = "20200101T010000"


class ThrowawayKeys:
    """
    Creates OpenPGP keys in a private `gpg` homedir; pins the detached `gpg-agent` on start
    so `close` can wait for actual exit (`gpgconf --kill` only asks it to go).
    """

    def __init__(self, home: Path) -> None:
        self.home = home
        home.mkdir(mode=0o700)
        self.tool(GPGCONF, "--homedir", str(home), "--launch", "gpg-agent")
        answer = self.tool(GPG_CONNECT_AGENT, "--homedir", str(home), "--no-autostart", "getinfo pid", "/bye")
        pid = next(int(line[2:]) for line in answer.decode().splitlines() if line.startswith("D "))
        self.agent: int | None = process_scope.pin_process(pid)

    @staticmethod
    def tool(*command: str) -> bytes:
        result = subprocess.run(command, capture_output=True, timeout=60, check=False, env=TOOL_ENVIRONMENT)
        if result.returncode != 0:
            raise AssertionError(f"{' '.join(command)} failed: {result.stderr.decode(errors='replace')}")
        return result.stdout

    def gpg(self, *arguments: str, at: str | None = None, input: bytes | None = None) -> bytes:
        clock = ["--faked-system-time", f"{at}!"] if at else []
        result = subprocess.run([release_signatures.GPG, "--no-options", "--homedir", str(self.home), "--batch",
                                 "--no-autostart", "--pinentry-mode", "loopback", "--passphrase", "", *clock,
                                 *arguments],
                                input=input, capture_output=True, timeout=60, check=False, env=TOOL_ENVIRONMENT)
        if result.returncode != 0:
            raise AssertionError(f"gpg {' '.join(arguments)} failed: {result.stderr.decode(errors='replace')}")
        return result.stdout

    def fingerprints(self, user_id: str) -> list[str]:
        listing = self.gpg("--with-colons", "--fixed-list-mode", "--with-subkey-fingerprint",
                           "--list-keys", f"={user_id}").decode()
        return [line.split(":")[9] for line in listing.splitlines() if line.startswith("fpr:")]

    def make(self, user_id: str, expires: str = "never") -> str:
        self.gpg("--quick-gen-key", user_id, "ed25519", "sign", expires, at=MADE_AT)
        return self.fingerprints(user_id)[0]

    def add_signing_subkey(self, fingerprint: str, expires: str) -> None:
        self.gpg("--quick-add-key", fingerprint, "ed25519", "sign", expires, at=MADE_AT)

    def revoke(self, fingerprint: str) -> None:
        # gpg writes a revocation certificate beside every key it makes, its
        # armor header escaped so that it is not imported by accident.
        certificate = (self.home / "openpgp-revocs.d" / f"{fingerprint}.rev").read_text()
        self.gpg("--import", input=certificate.replace(":-----BEGIN", "-----BEGIN").encode())

    def certify(self, certifier: str, fingerprint: str) -> None:
        """Have `certifier` certify every user ID of `fingerprint`, exportably."""
        self.gpg("--default-key", certifier, "--quick-sign-key", fingerprint, at=MADE_AT)

    def sign(self, fingerprint: str, path: Path) -> bytes:
        return self.gpg("--local-user", fingerprint, "--detach-sign", "--output", "-", str(path), at=SIGNED_AT)

    def export(self, fingerprint: str, directory: Path) -> None:
        atomic_file.write_bytes(directory / f"{fingerprint}.asc", self.gpg("--armor", "--export", fingerprint))

    def exported(self, *fingerprints: str) -> bytes:
        return self.gpg("--export", *fingerprints)

    def close(self) -> None:
        if self.agent is None:
            return
        try:
            self.tool(GPGCONF, "--homedir", str(self.home), "--kill", "gpg-agent")
            # The pinned agent's descriptor turns readable once it has exited.
            exited = select.poll()
            exited.register(self.agent, select.POLLIN)
            exited.poll()
        finally:
            os.close(self.agent)
            self.agent = None
