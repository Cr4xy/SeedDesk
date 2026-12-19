from __future__ import annotations

from . import account_locations as locations

import json
import re
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require


def verify_clients_can_say_when_a_buffer_is_drawn(guest: Guest) -> None:
    """Verifies the broker's linux-drm-syncobj-v1 decision is explicit and X servers use it when
    offered; implicit fences are often unattached and unsynchronized buffers show frames from
    earlier repaints (typed text blinking out and back), a race no screenshot reproduces reliably.
    Kernels that cannot wake the broker for a timeline point must withhold the offer rather than
    strand clients.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    offers = [
        line
        for line in journal.splitlines()
        if "dmabuf_global_published" in line or "dmabuf_global_declined" in line
    ]
    # A session that names no device for clients to draw on has none to import
    # their timelines on either, so there is nothing here to have decided.
    if not offers or "dmabuf_global_published" not in offers[-1]:
        return
    require(
        any(
            "explicit_sync_global_published" in line
            or "explicit_sync_global_declined" in line
            for line in journal.splitlines()
        ),
        "the broker named a device for clients to draw on and then recorded no "
        "decision about how they say they have finished drawing",
        "restore Runtime::publish_explicit_sync_global and its call from "
        "reconcile_dmabuf_global, which decides both against the same device",
        "journalctl -t seeddesk | grep explicit_sync_global_",
    )


def verify_x_servers_take_the_explicit_synchronisation_path(guest: Guest) -> None:
    """This session's own X servers said when their drawing finished.

    The aggregate implicit counter is not the question and must not be read as
    one: an ordinary Wayland client is free to rely on implicit fences, and a
    session with several such clients has a perfectly correct nonzero implicit
    count. The X servers are the exception, because SeedDesk installs the exact
    one it starts and that release names its acquire points — so while the
    broker offers `linux-drm-syncobj-v1`, an X server committing a buffer
    without one is the whole fault coming back, and the per-server counters and
    the per-server journal record are where it becomes visible.

    On a machine whose graphics stack cannot run glamor at all — this guest's
    software rasteriser is one, and the X server refuses glamor on it outright
    — the X servers hand over shared-memory buffers and commit no DMA-BUF, so
    the invariant holds because there is nothing to synchronise rather than
    because it was synchronised. That is exactly what the counter says, and it
    is why this reads the counter rather than asserting a nonzero one: the same
    check on a device with a real render node is not vacuous, and it fails the
    moment the server falls back to finishing its drawing by hand.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    snapshot = json.loads(
        guest.ssh(locations.expand("cat @PERFORMANCE_DIRECTORY@/current.json")).stdout
    )
    counters = snapshot["session"]["counters"]
    require(
        "implicit_acquire_already_ready" not in counters,
        "the performance record still publishes implicit_acquire_already_ready, which "
        "claims a fence had completed when polling proves only that nothing could be "
        "waited on",
        "publish implicit_acquire_poll_ready, which says what poll establishes",
        locations.expand("jq .session.counters @PERFORMANCE_DIRECTORY@/current.json"),
    )
    offers = [
        line
        for line in journal.splitlines()
        if "explicit_sync_global_published" in line
        or "explicit_sync_global_declined" in line
        or "explicit_sync_global_withdrawn" in line
    ]
    require(
        bool(
            re.search(
                r'"event":"xwayland_started"[^\n]*"explicit_sync_offered":(true|false)',
                journal,
            )
        ),
        "no X server start recorded whether the broker was offering explicit "
        "synchronisation to it",
        "record the offer alongside every X server start, so a server that took the "
        "implicit path can be told from one that was never offered the other",
        "journalctl -t seeddesk -o cat | grep xwayland_started",
    )
    implicit = counters.get("xwayland_dmabuf_commits_implicit", 0)
    if not offers or "explicit_sync_global_published" not in offers[-1]:
        # Nothing was offered, so an X server taking the implicit path took the
        # only path there was.
        return
    require(
        implicit == 0,
        f"the broker offered linux-drm-syncobj-v1 and its own X servers still committed "
        f"{implicit} DMA-BUFs without an acquire point",
        "install an X server that supports the protocol and let it reach a device it can "
        "import timelines on; a server falling back to finishing its drawing by hand "
        "leaves the compositor nothing to wait for",
        locations.expand("jq .session.counters @PERFORMANCE_DIRECTORY@/current.json; "
        "journalctl -t seeddesk -o cat | grep xwayland_explicit_sync"),
    )
    require(
        "xwayland_explicit_sync_absent" not in journal,
        "an X server was recorded handing over a buffer with no acquire point while the "
        "broker was offering the protocol",
        "inspect the X server's own glamor and DRI3 syncobj support on this device",
        "journalctl -t seeddesk -o cat | grep xwayland_explicit_sync_absent",
    )
