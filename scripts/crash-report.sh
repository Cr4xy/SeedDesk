#!/bin/sh
set -eu

if [ "$(/usr/bin/id -u)" -eq 0 ]; then
    echo "Refusing to interpret this user-writable checkout as root." >&2
    echo "sudo /var/lib/seeddesk/maintenance/seeddeskctl crash-report" >&2
    exit 1
fi

case $0 in
    */*) location_directory=${0%/*} ;;
    *) location_directory=. ;;
esac
. "$location_directory/../src/locations.conf"
TRUSTED_CONTROLLER=$MAINTENANCE_CONTROLLER_PATH

if [ ! -x "$TRUSTED_CONTROLLER" ]; then
    echo "The permanent SeedDesk controller is not installed at $TRUSTED_CONTROLLER." >&2
    echo "Repair: run sudo make run-fast once from the canonical SeedDesk checkout. Verify: sudo namei -l $TRUSTED_CONTROLLER" >&2
    exit 1
fi

echo "SeedDesk crash reporting is a permanent root-owned operation." >&2
echo "Invoke exactly: sudo $TRUSTED_CONTROLLER crash-report" >&2
exit 1
