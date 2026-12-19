"""
Anaconda kickstart for the unmodified Fedora Everything netinstall ISO (no separate test flow),
fetched from host to install Workstation.
GNOME, GDM, Btrfs, and zram swap remain Fedora Workstation's stock choices.
"""

import base64
import hashlib
import re
import shlex

from guest_profiles import sshd_login_drop_in_command
from ubuntu_install import PASSWORD_HASH

ACCOUNT = "seedtest"
RELEASE = "44"
# Verified from the pinned ISO's volume descriptor; boot_arguments also checks
# it against the ISO's own boot menu.
ISO_LABEL = "Fedora-E-dvd-x86_64-44"
READY = "SEEDDESK_FRESH_INSTALL_READY installer-setup"
FAILED = "SEEDDESK_FRESH_INSTALL_FAILED "


# systemd 259 asks /dev/console for its size after switching root, and takes
# the reply itself. With a serial console, plymouth shows that question on the
# same terminal and reads from it too, blocking: when systemd is quicker,
# plymouth waits for a key, stops passing on systemd's console output, and
# the boot hangs (15 of 390 boots; none of 210 with this setting). Given the
# size (systemd(1), "systemd.tty.rows."), systemd does not ask. 160 by 50 is
# what the guest's 1280x800 screen shows. The installer's own system hangs the
# same way, so its kernel line carries this too. Both reports are open:
# https://bugzilla.redhat.com/show_bug.cgi?id=2439826
# https://github.com/systemd/systemd/issues/35499
# Remove it, rename the base image and drop the profile's differs_from_stock
# line once Fedora ships a systemd or plymouth that fixes this.
CONSOLE_SIZE = "systemd.tty.rows.console=50 systemd.tty.columns.console=160"


def setup_script(root="/mnt/sysroot", console="/dev/ttyS0"):
    # Runs in the installer after Anaconda created the account, its SSH key
    # and the bootloader, on the installed system's files below root.
    return ("#!/bin/bash\ntarget_root=" + shlex.quote(root) + "\nconsole=" + shlex.quote(console) + "\n" + """
exec > "$console" 2>&1  # atomic-write: exempt serial device and live diagnostic stream
set -euxo pipefail
stage='configuring the installed desktop'
trap 'status=$?; if [ "$status" -ne 0 ]; then echo "SEEDDESK_FRESH_INSTALL_FAILED installer-setup: $stage (exit $status)"; fi' EXIT
conf="$target_root/etc/gdm/custom.conf"
test -f "$conf"
sed -i '/^[[:space:]]*AutomaticLoginEnable[[:space:]]*=/d; /^[[:space:]]*AutomaticLogin[[:space:]]*=/d' "$conf"
sed -i '/^\\[daemon\\]/a AutomaticLoginEnable=True\\nAutomaticLogin=seedtest' "$conf"
grep -qx 'AutomaticLogin=seedtest' "$conf"
stage='refusing SSH passwords'
""" + sshd_login_drop_in_command('"$target_root"') + """
stage='checking the installed system'
test -s "$target_root/home/seedtest/.ssh/authorized_keys"
grep -q 'console=ttyS0,115200' "$target_root/etc/default/grub"
grep -qF '""" + CONSOLE_SIZE + """' "$target_root/etc/default/grub"
chroot "$target_root" systemctl is-enabled --quiet sshd.service
chroot "$target_root" id -nG seedtest | tr ' ' '\\n' | grep -qx wheel
echo 'SEEDDESK_FRESH_INSTALL_READY installer-setup'
""")


def kickstart(public_key: bytes) -> str:
    key = public_key.decode("ascii").strip()
    if not key.startswith("ssh-ed25519 ") or "\n" in key or '"' in key:
        raise ValueError("the Fedora installer needs one Ed25519 public key")
    script = setup_script()
    encoded = base64.b64encode(script.encode()).decode()
    digest = hashlib.sha256(script.encode()).hexdigest()
    return f"""# SeedDesk fresh-install diagnostic: Fedora Workstation {RELEASE}, unattended.
cmdline
url --metalink=https://mirrors.fedoraproject.org/metalink?repo=fedora-{RELEASE}&arch=x86_64
lang en_US.UTF-8
keyboard --vckeymap=us --xlayouts=us
timezone Etc/UTC --utc
network --bootproto=dhcp --device=link --activate --hostname=seeddesk-fresh
rootpw --lock
user --name={ACCOUNT} --gecos="SeedDesk test" --groups=wheel --iscrypted --password={PASSWORD_HASH}
sshkey --username={ACCOUNT} "{key}"
# Cmdline installs default to multi-user.target; Workstation boots to GDM.
xconfig --startxonboot
services --enabled=sshd
bootloader --append="console=tty0 console=ttyS0,115200 {CONSOLE_SIZE}"
ignoredisk --only-use=vda
zerombr
clearpart --all --initlabel --disklabel=gpt --drives=vda
autopart --type=btrfs --noswap
poweroff

%packages
@^workstation-product-environment
openssh-server
%end

%post --nochroot --erroronfail --interpreter=/bin/bash
set -euo pipefail
printf %s {shlex.quote(encoded)} | base64 -d > /tmp/seeddesk-fedora-setup.sh.new
mv -- /tmp/seeddesk-fedora-setup.sh.new /tmp/seeddesk-fedora-setup.sh
test "$(sha256sum /tmp/seeddesk-fedora-setup.sh | cut -d ' ' -f 1)" = {digest}
bash /tmp/seeddesk-fedora-setup.sh
%end

%onerror --interpreter=/bin/bash
tail -c 12000 /tmp/anaconda.log > /dev/ttyS0 || true
tail -c 12000 /tmp/packaging.log > /dev/ttyS0 || true
echo '{FAILED}installer: Anaconda failed; see /tmp/anaconda.log in the installer' > /dev/ttyS0
%end
"""


def payloads(public_key: bytes) -> dict[str, bytes]:
    return {"ks.cfg": kickstart(public_key).encode(), "fedora-setup.sh": setup_script().encode()}


def boot_arguments(port: int, grub: str) -> list[str]:
    stage2 = "inst.stage2=hd:LABEL=" + ISO_LABEL
    if not re.search(r"^\s*linux\s.*\s" + re.escape(stage2) + r"(?:\s|$)", grub, re.MULTILINE):
        raise ValueError(f"the pinned ISO's boot menu does not name {stage2}")
    return [stage2, f"inst.ks=http://10.0.2.2:{port}/ks.cfg", "ip=dhcp",
            "console=ttyS0,115200", "console=tty0", CONSOLE_SIZE, "printk.devkmsg=on"]
