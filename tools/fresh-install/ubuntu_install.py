"""Subiquity answers for the pinned Ubuntu desktop ISO; no separate test flow.

JSON is a YAML subset, avoiding a host YAML dependency. NoCloud's user-data
header selects cloud-config; the ISO's installer consumes the autoinstall key.
"""

import base64
import hashlib
import json
import shlex

from guest_profiles import sshd_login_drop_in_command

ACCOUNT = "seedtest"
# Public disposable guest password, Test123, with a fixed SHA-512 crypt salt.
PASSWORD_HASH = "$6$seeddesk$.U3Co3oRJYImgCApztQ/mvKU6mPQ91i8JQXCh9Cn4Hm.aUkNQOQrO/j7ZRRzvh63.iBny0cr8oC6IxeU5CwcB0"
READY = "SEEDDESK_FRESH_INSTALL_READY installer-setup"
FAILED = "SEEDDESK_FRESH_INSTALL_FAILED "


def setup_script(target="/target", console="/dev/ttyS0"):
    return ("#!/bin/sh\ntarget_root=" + shlex.quote(target) + "\nconsole=" + shlex.quote(console) + "\n" + """
exec > "$console" 2>&1  # atomic-write: exempt serial device and live diagnostic stream
set -eux
stage='configuring the installed desktop'
trap 'status=$?; if [ "$status" -ne 0 ]; then echo "SEEDDESK_FRESH_INSTALL_FAILED installer-setup: $stage (exit $status)"; fi' EXIT
# Subiquity supplies the account through cloud-init on first boot. Its home
# directory does not exist during late commands; Guest waits for it via SSH.
test -f "$target_root/etc/gdm3/custom.conf"
sed -i '/^[[:space:]]*AutomaticLoginEnable[[:space:]]*=/d; /^[[:space:]]*AutomaticLogin[[:space:]]*=/d' "$target_root/etc/gdm3/custom.conf"
sed -i '/^\\[daemon\\]/a AutomaticLoginEnable=true\\nAutomaticLogin=seedtest' "$target_root/etc/gdm3/custom.conf"
mkdir -p "$target_root/etc/default/grub.d"
grub_config="$target_root/etc/default/grub.d/99-seeddesk-fresh-install.cfg"
echo 'GRUB_CMDLINE_LINUX_DEFAULT="console=tty0 console=ttyS0,115200"' > "$grub_config.new" && mv -- "$grub_config.new" "$grub_config"
curtin in-target --target="$target_root" -- update-grub
stage='refusing SSH passwords'
""" + sshd_login_drop_in_command('"$target_root"') + """
curtin in-target --target="$target_root" -- systemctl enable ssh.service
echo 'SEEDDESK_FRESH_INSTALL_READY installer-setup'
""")


def payloads(public_key, source):
    key = public_key.decode("ascii").strip()
    if not key.startswith("ssh-ed25519 ") or "\n" in key:
        raise ValueError("the Ubuntu installer needs one Ed25519 public key")
    script = setup_script().encode()
    encoded = base64.b64encode(script).decode()
    digest = hashlib.sha256(script).hexdigest()
    install = {
        "version": 1,
        "refresh-installer": {"update": False},
        # The desktop ISO's serial getty tries the separate server snap. Its
        # repeated errors obscure the desktop bootstrap installer's evidence.
        "early-commands": ["systemctl mask --now serial-getty@ttyS0.service"],
        "locale": "en_US.UTF-8", "keyboard": {"layout": "us"},
        "source": {"id": source, "search_drivers": False},
        "storage": {"layout": {"name": "direct", "match": {"path": "/dev/vda"}}},
        "identity": {"hostname": "seeddesk-fresh", "username": ACCOUNT,
                     "realname": "SeedDesk test", "password": PASSWORD_HASH},
        "ssh": {"install-server": True, "authorized-keys": [key], "allow-pw": False},
        "apt": {"geoip": False},
        "codecs": {"install": False}, "drivers": {"install": False},
        "oem": {"install": False},
        "shutdown": "poweroff",
        "late-commands": [
            "printf %s " + shlex.quote(encoded) + " | base64 -d > /tmp/seeddesk-ubuntu-setup.sh.new && mv -- /tmp/seeddesk-ubuntu-setup.sh.new /tmp/seeddesk-ubuntu-setup.sh",
            "test \"$(sha256sum /tmp/seeddesk-ubuntu-setup.sh | cut -d ' ' -f 1)\" = " + digest,
            "sh /tmp/seeddesk-ubuntu-setup.sh",
        ],
        "error-commands": [
            "tail -c 12000 /var/log/installer/subiquity-server-debug.log > /dev/ttyS0 || true",
            "journalctl -b --no-pager -n 120 -t subiquity_log.\"$(pgrep -f 'subiquity/cmd/server.py' | head -n 1)\" > /dev/ttyS0 || true",
            "echo '" + FAILED + "installer: Subiquity failed; see /var/log/installer' > /dev/ttyS0",
        ],
    }
    return {"user-data": ("#cloud-config\n" + json.dumps({"autoinstall": install}, indent=2) + "\n").encode(),
            "meta-data": b"instance-id: seeddesk-fresh-ubuntu\nlocal-hostname: seeddesk-fresh\n",
            "vendor-data": b"#cloud-config\n{}\n",
            "ubuntu-setup.sh": script}


def boot_arguments(port, catalog, source):
    # Verify the selected source against this exact ISO before booting. The
    # catalog is YAML, and source IDs are plain scalar fields in these pins.
    import re
    if source not in re.findall(r"^\s*(?:-\s*)?id:\s*([a-z0-9-]+)\s*$", catalog, re.MULTILINE):
        raise ValueError(f"the pinned ISO does not declare installation source {source}")
    return ["boot=casper", "autoinstall", f"ds=nocloud-net;s=http://10.0.2.2:{port}/",
            "console=tty0", "console=ttyS0,115200", "printk.devkmsg=on"]
