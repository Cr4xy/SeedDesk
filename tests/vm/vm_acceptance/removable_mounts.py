"""udisks2 mounts removable filesystems under a build-chosen per-user root (/media/<user> on Ubuntu,
/run/media/<user> on Fedora) named by the guest recipe; guest scripts are authored against
SCRIPT_ROOT and rewritten before dispatch.
"""

from .guest_recipes import selected_guest_recipe

SCRIPT_ROOT = "/media/seedtest"


def mount_root() -> str:
    return selected_guest_recipe().removable_mount_root


def usb_mount() -> str:
    return mount_root() + "/SEEDUSB"


def image_mount() -> str:
    return mount_root() + "/SEEDISO"


def for_guest(script: str) -> str:
    root = mount_root()
    if root == SCRIPT_ROOT:
        return script
    return script.replace("'" + SCRIPT_ROOT + "/", "'" + root + "/")
