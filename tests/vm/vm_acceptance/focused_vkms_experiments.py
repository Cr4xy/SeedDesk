"""Raw physical experiment steps for focused VKMS; kept outside the ordinary surface because an
emulated pointer nudge and snipping-tool modal keys have no owned-control outcome.
"""
from dataclasses import dataclass

from .core import require
from .focused_vkms_fixtures import CaptureScreen, NudgePointer, RenderingExperiment
from .journal import await_screen_captures
from .operation import operation_scope
from .pointer import send_pointer_motion
from .screenshots import snip


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_rendering_experiments(guest, backend):
    def nudge_pointer(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            baseline = backend.crc_baseline(parameters.session, bound)
            # Dispatch once. The checksum result excludes reader backlog but
            # does not identify which input or repaint produced that frame.
            send_pointer_motion(guest, 80, 50)
            backend.require_crc_advanced(parameters.session, baseline, bound)

    def capture_screen(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest):
            # Copying a screen renders it offscreen and reads the pixels back
            # through the very renderer that scans out, so it has to work on
            # this driver stack too — in a guest with no display device at all.
            snip(guest, "screen")
            capture = await_screen_captures(guest, 1)[0]
            require(
                int(capture["width"]) > 0
                and int(capture["height"]) > 0
                and int(capture["bytes"]) > 0,
                f"the snipping tool copied an empty screen on the VKMS path: {capture}",
                "inspect the broker's offscreen render, its readback, and its PNG encoder",
                "journalctl -t seeddesk -o cat",
            )

    return {
        RenderingExperiment.NUDGE_POINTER: ExperimentBinding(NudgePointer, nudge_pointer),
        RenderingExperiment.CAPTURE_SCREEN: ExperimentBinding(CaptureScreen, capture_screen),
    }
