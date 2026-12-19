"""Account client for host claims; assembly stays in the root source tree."""
from pathlib import Path
import subprocess
import sys
from root_package_client import Claim, InstalledClaim, call
import host_privileged_service
import host_spawner
CLAIMS = {"install": "seeddesk-host-install", "development": "seeddesk-host-development"}
PULSE_PATHS = tuple(f"usr/lib/systemd/user/{unit}.d/60-seeddesk-host-development.conf" for unit in ("pulseaudio.service", "pulseaudio.socket"))
PULSE_DROP_IN = (
    "# Owned by seeddesk-host-development; removing the package removes this policy.\n"
    "# Test servers are launched directly and do not use these user units.\n"
    "# Test the installed provider, not its socket: both sockets may start at login.\n"
    "[Unit]\n"
    "ConditionPathExists=!/usr/bin/pipewire-pulse\n"
)
def claims(requirements, tier, **kwargs):
    return call("host_dependency_packages", "claims", requirements.profile_id, tier, **kwargs)
def build(*args, **kwargs):
    return call("host_dependency_packages", "build", *args, **kwargs)
def payload(*args, **kwargs):
    return call("host_dependency_packages", "payload", *args, **kwargs)
def apparmor_enabled(*args, **kwargs):
    return call("host_dependency_packages", "apparmor_enabled", *args, **kwargs)
def installed_claims(*args, **kwargs):
    return call("host_dependency_packages", "installed_claims", *args, **kwargs)
def main(argv=None):
    return subprocess.run(["/usr/bin/python3", "-I", "-B", str(Path(__file__).resolve().parents[1] / "root/scripts/host_dependency_packages.py"), *(sys.argv[1:] if argv is None else argv)], check=False).returncode
if __name__ == "__main__":
    raise SystemExit(main())
