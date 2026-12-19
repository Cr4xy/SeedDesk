from __future__ import annotations

from pathlib import Path
import shlex
import private_directories
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .configuration import X_SERVER_DECOYS, X_SERVER_DECOY_MARKER
from .core import require


def verify_a_render_device_decision_was_recorded(guest: Guest) -> None:
    """
    Advertising `zwp_linux_dmabuf_v1` is the only way Xwayland learns its render node (otherwise X11
    apps and browsers fall back to software rasterisation and show blank pages).
    Declining DMA-BUF is valid with no render node or unbridged multi-GPU, but the broker must
    always log the decision.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    decisions = [
        line
        for line in journal.splitlines()
        if "dmabuf_global_published" in line or "dmabuf_global_declined" in line
    ]
    require(
        bool(decisions),
        "the broker recorded no decision about which device clients may render on",
        "restore Runtime::reconcile_dmabuf_global and its call before the Wayland socket is exposed",
        "journalctl -t seeddesk | grep dmabuf_global_",
    )
    # Only the last one stands: a device arriving mid-session legitimately
    # revises the decision, and what clients are living with is where it ended.
    settled = decisions[-1]
    if "dmabuf_global_published" in settled:
        # An offer names the render node, never the primary node the broker is
        # holding as DRM master: a client handed that one can open nothing.
        require(
            "ty: Render" in settled,
            f"the advertised device is not a render node: {settled!r}",
            "inspect adopt_render_node, which resolves NodeType::Render and nothing else",
            "journalctl -t seeddesk | grep dmabuf_global_published",
        )


def plant_system_x_server_decoys(guest: Guest) -> None:
    """Plants `Xwayland` decoys (guest has no distro X server) that log and exit 71 so PATH-based
    fallback fails visibly instead of silently running an Xwayland 23.2.6 server that cannot report
    client draw completion.
    """
    program = (
        "#!/bin/sh\n"
        f'echo "$0" >> {X_SERVER_DECOY_MARKER}\n'  # atomic-write: exempt accumulating record of decoy runs; the check requires it absent or empty
        "exit 71\n"
    )
    for decoy in X_SERVER_DECOYS:
        guest.ssh(
            "sudo sh -c " + shlex.quote(private_directories.private_directory_command(shlex.quote(str(Path(decoy).parent)), mode=0o755)) + "; "
            f"printf %s {shlex.quote(program)} | sudo tee {shlex.quote(decoy)} >/dev/null; "
            f"sudo chmod 0755 {shlex.quote(decoy)}"
        )
    guest.ssh(f"sudo rm -f {X_SERVER_DECOY_MARKER}")


def require_no_system_x_server_ran(guest: Guest, occasion: str) -> None:
    ran = guest.ssh(f"cat {X_SERVER_DECOY_MARKER} 2>/dev/null || true").stdout.strip()
    require(
        ran == "",
        f"a machine-supplied X server was executed while {occasion}: {ran!r}",
        "start only the exact X server the privileged controller installed, by absolute "
        "path, and never resolve one through a search path",
        f"cat {X_SERVER_DECOY_MARKER}; journalctl -t seeddesk -o cat | grep xwayland",
    )
