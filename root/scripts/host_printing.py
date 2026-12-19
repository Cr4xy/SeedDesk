"""Declare the fixed versioned printer helper and its administrator action."""
from pathlib import Path

from host_python_package import HostPackageSources

# fixture-dependency: root/package/printing.json
# fixture-dependency: root/package/printing
# fixture-dependency: root/printing/admin_v1.py
SOURCES = HostPackageSources("root/package/printing.json")


def files(root: Path) -> tuple[tuple[str, str], ...]:
    return SOURCES.read(root)
