"""Assemble the fixed external-monitor access policy owned by the host package."""
from __future__ import annotations

# fixture-dependency: root/package/ddc.json
# fixture-dependency: root/package/ddc
import json
from pathlib import Path

from host_python_package import HostPackageSources

SOURCES = HostPackageSources("root/package/ddc.json")


def files(root: Path, account) -> tuple[tuple[str, str], ...]:
    account.validate()
    return SOURCES.read(root, DDC_USER=json.dumps(account.user), DDC_UID=str(account.uid))
