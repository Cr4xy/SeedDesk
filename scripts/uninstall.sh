#!/bin/sh
# fixture-dependency: scripts/host_requirements.py
# fixture-dependency: src/locations.conf
set -eu

if [ "$(/usr/bin/id -u)" -eq 0 ]; then
    echo "Refusing to interpret this user-writable checkout as root." >&2
    echo "sudo /var/lib/seeddesk/maintenance/seeddeskctl uninstall" >&2
    exit 1
fi

case $0 in
    */*) location_directory=${0%/*} ;;
    *) location_directory=. ;;
esac
. "$location_directory/../src/locations.conf"
TRUSTED_CONTROLLER=$MAINTENANCE_CONTROLLER_PATH


if [ -x "$TRUSTED_CONTROLLER" ]; then
    echo "Save your work and log out of SeedDesk."
    echo "From another desktop or text console, stop SeedDesk:"
    echo "sudo $TRUSTED_CONTROLLER stop"
    echo "Then uninstall SeedDesk:"
    echo "sudo $TRUSTED_CONTROLLER uninstall [--dry-run] [--disable | --purge] [--keep-packages] [--yes]"
    echo "  --dry-run        Show the plan without removing anything."
    echo "  --disable        Only stop offering SeedDesk at login."
    echo "  --purge          Also remove desktop state, crash reports and performance history."
    echo "  --keep-packages  Keep the seeddesk-host-* claim packages."
    echo "  --yes            Apply the plan without asking for confirmation."
    echo "The default keeps $STATE_DIRECTORY. --disable and --purge are alternatives."
    echo "Uninstall also removes dependencies it recorded installing once nothing else needs them; --keep-packages keeps both."
    echo "A controller installed before the uninstaller existed answers unsupported."
    echo "After root software changes, sudo make run-fast refreshes the maintenance controller."
else
    echo "No system installation was found at $TRUSTED_CONTROLLER."
    echo "Leftover seeddesk-host-* claims may still hold dependencies. Inspect them with the package manager that owns them."
    echo "Choose the matching native removal command after reviewing its plan:"
    if ! python3 - "$location_directory/.." <<'PY_HINTS'
from pathlib import Path
import sys
root = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root / "scripts"))
from host_requirements import BACKENDS
for backend in BACKENDS.values():
    print(backend.remove_command(["seeddesk-host-development", "seeddesk-host-install"]))
PY_HINTS
    then
        echo "Could not read the native package commands. Use your package manager to remove only seeddesk-host-development and seeddesk-host-install."
    fi
    echo "Review unused dependencies separately; do not remove them automatically."
    echo "If a claim is held, release its hold yourself or retain it. On pacman, review HoldPkg, IgnorePkg and IgnoreGroup in /etc/pacman.conf and included files. On dnf, review dnf versionlock list and excludepkgs in /etc/dnf/dnf.conf and its drop-ins."

fi
echo "For this account's files and repository storage, run: make uninstall-report"
