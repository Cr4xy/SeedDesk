"""Fixed managed-client policy payload; package removal owns its retirement."""
from pathlib import Path
from host_python_package import HostPackageSources
# fixture-dependency: root/package/media-access.json
# fixture-dependency: root/package/media-access
SOURCES = HostPackageSources("root/package/media-access.json")


def files(root: Path) -> tuple[tuple[str, str], ...]:
    return SOURCES.read(root)
