"""Shared session lifecycle for independently targetable Mutator fixtures; as shared harness
infrastructure outside scenario files, changes here require complete-route validation.
"""
from .configuration import HOST_DESKTOP_ACTIVE_COMMAND
from .launch import launch_command
from .visual_constants import TRUSTED_CONTROLLER_PATH


def launch_mutator_session(guest, *, project_root=None, fault: bool = False, retire_previous=None):
    """Stops any prior VT9 session, waits in the guest shell for the parallel graphical session to
    become active (required by the controller before launching), runs `retire_previous` before
    launch, and starts the bundle (`fault=True` selects the fault bundle without arming a fault).
    """
    if type(fault) is not bool:
        raise TypeError("the Mutator artifact-bundle selector must be a boolean")
    if retire_previous is not None and not callable(retire_previous):
        raise TypeError("previous-session retirement must be a callable observation")
    running = guest.ssh("/opt/seeddesk/account-session active", check=False)
    if running.returncode == 0:
        guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
        # Poll for the parallel graphical session's return with short guest
        # commands, pausing between them with a guest-side sleep rather than a
        # Python one so the wait stays on the guest and this module admits.
        returned = False
        for _ in range(360):
            if guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode == 0:
                returned = True
                break
            guest.ssh("sleep 0.25", check=False)
        if not returned:
            raise RuntimeError(
                "an earlier Mutator case's session did not return the guest to its "
                "selected parallel graphical session, so this case could not launch a "
                "session of its own; inspect the controller's stop path and its VT "
                "restoration: cat /sys/class/tty/tty0/active; journalctl -t seeddesk -o cat"
            )
    if retire_previous is not None:
        retire_previous()
    suffix = "-fault" if fault else ""
    launched = guest.ssh(
        launch_command(
            f"/opt/seeddesk/seeddeskctl{suffix}",
            f"/opt/seeddesk/seeddesk{suffix}",
            f"/opt/seeddesk/seeddesk-desktop{suffix}",
            guest.application_ids,
            **({"project_root": project_root} if project_root else {}),
        )
    )
    if "Account SeedDesk runs requested build" not in launched.stdout:
        raise RuntimeError(
            "the focused Mutator layer's launch did not report readiness; "
            "inspect the retained guest journal: journalctl -t seeddesk"
        )
    if guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() != "tty9":
        raise RuntimeError(
            "the focused Mutator layer's launch did not activate VT9; "
            "inspect service and VT logs: cat /sys/class/tty/tty0/active"
        )
