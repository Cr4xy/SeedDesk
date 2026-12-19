from __future__ import annotations

import argparse
import os

from .core import require

# Only `make measure-vm-performance` sets this for real host-exclusive benchmarks; without it,
# stress cases run functional-only and leave measurements inconclusive.
PERFORMANCE_MEASUREMENT_VARIABLE = "SEEDDESK_MEASURE_PERFORMANCE"


def measuring_performance() -> bool:
    return os.environ.get(PERFORMANCE_MEASUREMENT_VARIABLE) == "1"


# The modes that boot the graphics guest: pinned virtio-gpu devices, two by
# default. A case plan may require the qualified single-display fixture.
# The VKMS mode deliberately has no display device at all.
GRAPHICS_VM_MODES = ("full", "desktop", "mutator")

# Shared with `vm_substrate.py` so both guests match. Uses virtio-input instead of USB HID (whose
# polling drops fast presses on descheduled vCPUs or triggers stuck repeat) so queued down/up events
# survive immediate release.
KEYBOARD_DEVICE = "virtio-keyboard-pci,id=seeddesk-keyboard"

# Separate because `src/input_thread.rs` derives neither absolute nor relative pointer events from
# the other. Both use virtio-input to avoid USB HID polling intervals, single-byte delta clamping,
# and coalesced unread reports.
ABSOLUTE_POINTER_DEVICE = "virtio-tablet-pci,id=seeddesk-pointer"
RELATIVE_POINTER_DEVICE = "virtio-mouse-pci,id=seeddesk-relative-pointer"
POINTER_DEVICE_DISPLAY = "display0"
POINTER_DEVICE_HEAD = 0


def addressed_by_display(device: str) -> str:
    """
    Binding to `display0` isolates a device from unaddressed QEMU `input-send-event` calls; motion
    and buttons must share one device because the guest reads them independently without
    cross-ordering.
    Acceptance keeps the relative mouse unbound (works in displayless `vkms`) and binds the tablet
    to `display0`; the interactive guest does the reverse.
    """
    return f"{device},display={POINTER_DEVICE_DISPLAY},head={POINTER_DEVICE_HEAD}"


def graphics_arguments(mode: str, *, output_count: int = 2) -> list[str]:
    if type(output_count) is not int or output_count not in (1, 2):
        raise ValueError("a graphics fixture requires exactly one or two outputs")
    arguments = ["-vga", "none"]
    if mode in GRAPHICS_VM_MODES:
        for index in range(output_count):
            arguments += ["-device", f"virtio-gpu-pci,id=display{index}"]
        arguments += [
            "-device",
            "virtio-multitouch-pci,id=seeddesk-touchscreen,display=display0,head=0",
            # The absolute tablet, bound to the first display so unaddressed
            # QMP relative-motion and button events go exclusively to the
            # acceptance guest's unbound virtio relative mouse.
            "-device",
            addressed_by_display(ABSOLUTE_POINTER_DEVICE),
        ]
    return arguments


# Must stay "focused" so `scripts/diagnostic_lifetime.py` seals raw observations alongside the
# margins doc, matching `make test-vm`, `make job`, and gate VM runs; pass acceptance is tracked
# separately by the job runner.
VM_RUN_STANDING = "focused"


# Every booted generation reads its build identity from `app-catalog`; failing early on missing
# per-mode bundle artifacts prevents diagnosing an unbuilt app as a scenario launch failure.
REQUIRED_VM_APPLICATIONS: dict[str, tuple[str, ...]] = {
    "vkms": ("app-catalog",),
    "full": ("app-catalog",),
    "desktop": ("app-catalog",),
    "mutator": ("app-catalog", "app-file-explorer", "mutator"),
}

# The prefix a repository application's bundle artifact carries, mirrored from
# `scripts/app_catalog.py`.
BUNDLE_APP_PREFIX = "app-"
# The catalog helper is a root-workspace binary rather than a directory below
# `apps/`, even though it shares that prefix.
CATALOG_BUNDLE_ARTIFACT = "app-catalog"


def required_repository_applications(mode: str) -> tuple[str, ...]:
    """Returns `apps/` directories a mode requires beyond any focused case's closure (e.g. File
    Explorer for Mutator; desktop needs only the catalog), preventing `validate_vm_arguments` from
    failing after guest provisioning.
    """
    return tuple(
        sorted(
            artifact.removeprefix(BUNDLE_APP_PREFIX)
            for artifact in REQUIRED_VM_APPLICATIONS[mode]
            if artifact.startswith(BUNDLE_APP_PREFIX)
            and artifact != CATALOG_BUNDLE_ARTIFACT
        )
    )


def validate_vm_arguments(args: argparse.Namespace) -> None:

    application_ids = [identifier for identifier, _ in args.application]
    fault_application_ids = [identifier for identifier, _ in args.fault_application]
    require(
        len(application_ids) == len(set(application_ids)),
        "the VM harness received a duplicate generation application ID",
        "supply each built application artifact exactly once",
        "inspect the root gate's VM argument construction",
    )
    require(
        application_ids == fault_application_ids,
        "normal and fault VM application artifact sets differ",
        "build and supply the exact same ordered application IDs in both modes",
        "inspect the root gate's normal and fault release outputs",
    )
    for required in REQUIRED_VM_APPLICATIONS[args.mode]:
        require(
            required in application_ids,
            f"the VM harness received no {required} application artifact for its "
            f"{args.mode} layer",
            f"supply seeddesk-{required} with the generation this layer boots",
            "inspect the root gate's release outputs",
        )
    for path in [
        args.compositor,
        args.controller,
        args.desktop,
        args.renderer,
        args.xwayland,
        args.wayland_probe,
        args.shutdown_probe,
        *(
            [args.mutator_seed]
            if getattr(args, "mutator_seed", None) is not None
            else []
        ),
        args.fault_compositor,
        args.fault_controller,
        args.fault_desktop,
        args.fault_renderer,
        *(path for _, path in args.application),
        *(path for _, path in args.fault_application),
    ]:
        require(
            path.is_file(),
            f"required test artifact {path} is missing",
            "run the complete build stage",
            f"test -x {path}",
        )
