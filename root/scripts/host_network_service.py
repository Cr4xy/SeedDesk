"""Package assembly for the independent fixed cgroup/network component."""
# fixture-dependency: root/privileged_service/network/entry.py
from pathlib import Path
from host_python_package import PythonPackageSources, HostPackageSources

SOURCES = PythonPackageSources("root/privileged_service/network/entry.py")

HELPER = "usr/lib/seeddesk/network-service.py"
# fixture-dependency: root/package/network.json
# fixture-dependency: root/package/network
POLICY = HostPackageSources("root/package/network.json")


def files(root: Path, account):
    # The existing privileged-service assembler installs nested Python modules.
    # This entry alone launches their independent server, with its own socket,
    # which only the desktop account (and root) can reach.
    account.validate()
    return ((HELPER, SOURCES.read(root)[0][1]), *POLICY.read(root, DESKTOP_UID=str(account.uid)))
