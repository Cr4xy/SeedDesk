"""Assemble the fixed power payload and name its desktop account."""
from __future__ import annotations
# fixture-dependency: root/package/power.json
# fixture-dependency: root/package/power
from dataclasses import dataclass
import json
import os
from pathlib import Path
import pwd
from host_python_package import HostPackageSources

SOURCES = HostPackageSources("root/package/power.json")


@dataclass(frozen=True)
class Account:
    user: str
    uid: int

    def validate(self) -> None:
        if (type(self.uid) is not int or not 0 < self.uid < 2**32 - 1
                or not isinstance(self.user, str)
                or not 0 < len(self.user) <= 256 or "\0" in self.user):
            raise ValueError("power access requires a supported non-root desktop account")


def invoking_account() -> Account:
    if os.geteuid() == 0 and os.environ.get("SUDO_USER"):
        entry = pwd.getpwnam(os.environ["SUDO_USER"])
    else:
        entry = pwd.getpwuid(os.geteuid())
    account = Account(entry.pw_name, entry.pw_uid)
    account.validate()
    return account


def files(root: Path, account: Account) -> tuple[tuple[str, str], ...]:
    account.validate()
    return SOURCES.read(root, DESKTOP_ACCOUNT=json.dumps(account.user), DESKTOP_UID=str(account.uid))
