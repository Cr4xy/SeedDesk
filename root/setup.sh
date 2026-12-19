#!/bin/sh
set -eu
SEEDDESK_CHECKOUT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ ! -x /usr/bin/python3 ]; then
    echo "SeedDesk's setup needs Python 3, which is not installed. Install it (on Arch Linux: sudo pacman -S python), then run this command again." >&2
    exit 1
fi
exec /usr/bin/python3 -I -B "$SEEDDESK_CHECKOUT/root/setup/entry.py" --root "$SEEDDESK_CHECKOUT" "$@"
