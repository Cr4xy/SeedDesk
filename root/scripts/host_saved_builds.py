"""Declare the fixed saved-build root activator, Polkit policy, and user recovery CLI."""
from pathlib import Path

from host_python_package import HostPackageSources

# fixture-dependency: root/package/saved-builds.json
# fixture-dependency: root/package/saved-builds
# fixture-dependency: root/saved_builds/activate_v1.py
# fixture-dependency: root/saved_builds/cli.py
SOURCES = HostPackageSources("root/package/saved-builds.json")
ACTIVATE_PATH = "usr/lib/seeddesk/root-state-activate"
POLICY_PATH = "usr/share/polkit-1/actions/org.seeddesk.root-state-activate-v1.policy"
CLI_PATH = "usr/lib/seeddesk/seeddesk-saved-build"


def files(root: Path) -> tuple[tuple[str, str], ...]:
    return SOURCES.read(root)
