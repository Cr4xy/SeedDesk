"""The VT9 console login package's files, for host-package assembly."""

from __future__ import annotations

import json
from pathlib import Path

ENTRY_PATH = "usr/lib/seeddesk/console-login"

# fixture-dependency: root/package/console.json
# fixture-dependency: root/package/console
from host_python_package import HostPackageSources

SOURCES = HostPackageSources("root/package/console.json")


def files(root: Path, account) -> tuple[tuple[str, str], ...]:
    account.validate()
    return SOURCES.read(root, DESKTOP_ACCOUNT=json.dumps(account.user))
