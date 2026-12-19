"""Read-only output completion observer: a changed frame counter, input reply, or Wayland callback
cannot prove semantic scene state or client input consumption, and a sampled consumed-input prefix
proves broker/generation ordering only.
"""
from __future__ import annotations

from dataclasses import dataclass
import math

from .input_receipts import ConsumedInputReceipt, InputWatermark
from .operation import Deadline, StaleObservation, operation_scope
from .scheduling import DelayLane, sleep_for


@dataclass(frozen=True)
class FrameBaseline:
    observer: object
    session: str
    incarnation: int
    submission: int


@dataclass(frozen=True)
class CompletedFrame:
    submission: int
    state_revision: int
    scene_revision: int
    pointer: tuple[float, float]
    dispatched_pointer: tuple[float, float]
    generation_motion_pending: bool
    kind: str
    consumed_input: InputWatermark | None = None
    # These are actual KMS identities, not a guessed mapping from display order.
    device: int | None = None
    connector: int | None = None
    crtc: int | None = None
    sequence: int | None = None
    raw_sequence: int | None = None


def _integer(value, *, positive=False):
    if type(value) is not int or value < int(positive) or value > (1 << 64) - 1:
        raise ValueError("frame observation has an invalid bounded counter")
    return value


def _point(value):
    if (type(value) is not dict or set(value) != {"x", "y"}
            or any(type(value[axis]) not in (int, float) or not math.isfinite(value[axis])
                   for axis in ("x", "y"))):
        raise ValueError("frame observation has no complete finite pointer position")
    return (float(value["x"]), float(value["y"]))


def _completed(value):
    if value is None:
        return None
    if type(value) is not dict or set(value) != {"submission", "composition", "completion"}:
        raise ValueError("frame observation has no complete submitted composition")
    composition, completion = value["composition"], value["completion"]
    required = {"state_revision", "scene_revision", "pointer", "dispatched_pointer",
                "generation_motion_pending"}
    if (type(composition) is not dict or not required <= set(composition)
            or set(composition) - required - {"consumed_input"}
            or type(composition["generation_motion_pending"]) is not bool):
        raise ValueError("frame observation has no complete composition provenance")
    consumed = composition.get("consumed_input")
    if consumed is not None:
        if type(consumed) is not dict or set(consumed) != {"source_epoch", "serial"}:
            raise ValueError("frame observation has an incomplete consumed-input prefix")
        consumed = InputWatermark(_integer(consumed["source_epoch"], positive=True),
                                  _integer(consumed["serial"], positive=True))
    if type(completion) is not dict:
        raise ValueError("frame observation has no completion source")
    kind = completion.get("kind")
    hardware = {}
    if kind == "scanout":
        if set(completion) != {"kind", "sequence", "device", "connector", "crtc", "raw_sequence"}:
            raise ValueError("scanout completion omitted its exact device identity")
        for field in ("sequence", "device", "connector", "crtc"):
            hardware[field] = _integer(completion[field], positive=field != "sequence")
        if any(hardware[field] >= (1 << 32) for field in ("connector", "crtc")):
            raise ValueError("scanout completion has an invalid kernel object handle")
        raw = completion["raw_sequence"]
        if raw is not None and (type(raw) is not int or not 0 <= raw < (1 << 32)):
            raise ValueError("scanout completion has an invalid raw DRM counter")
        hardware["raw_sequence"] = raw
    elif kind != "readback" or set(completion) != {"kind"}:
        raise ValueError("frame observation has an unknown completion source")
    return CompletedFrame(
        _integer(value["submission"], positive=True),
        _integer(composition["state_revision"]), _integer(composition["scene_revision"]),
        _point(composition["pointer"]), _point(composition["dispatched_pointer"]),
        composition["generation_motion_pending"], kind, consumed, **hardware)


class OutputFrameObserver:

    def __init__(self, guest, output: str):
        if type(output) is not str or not output or len(output.encode()) > 256:
            raise ValueError("frame observation requires one bounded output name")
        self.guest, self.output = guest, output
        self.token = guest.observation_authority.capture()
        self.session = None
        self.last = None

    def _read(self, deadline: Deadline):
        self.token.check()
        self.guest.observation_authority.validate(self.token)
        deadline.check("reading output completion")
        with operation_scope(deadline, guest=self.guest):
            value = self.guest.observe_desktop()
        self.token.check()
        deadline.check("receiving output completion")
        if (type(value) is not dict or type(value.get("schema")) is not int or value["schema"] != 1
                or type(value.get("session_id")) is not str or not value["session_id"]):
            raise ValueError("output completion has no supported broker session")
        if self.session is None:
            self.session = value["session_id"]
        elif value["session_id"] != self.session:
            raise StaleObservation("output completion belongs to another broker session")
        outputs = value.get("outputs")
        if type(outputs) is not list or len(outputs) > 64:
            raise ValueError("output completion has no bounded output set")
        matching = [output for output in outputs
                    if type(output) is dict and output.get("name") == self.output]
        if len(matching) != 1:
            raise StaleObservation("the exact observed output is absent or ambiguous")
        rendering = matching[0].get("rendering")
        if rendering is None:
            return None
        if type(rendering) is not dict or set(rendering) != {"incarnation", "completed"}:
            raise ValueError("output completion omitted its render lifetime")
        incarnation = _integer(rendering["incarnation"], positive=True)
        completed = _completed(rendering["completed"])
        if self.last is not None and incarnation == self.last[0]:
            previous = self.last[1]
            if previous is not None and (completed is None or completed.submission < previous.submission):
                raise StaleObservation("output completion regressed within its render lifetime")
            if (previous is not None and completed is not None
                    and completed.submission == previous.submission and completed != previous):
                raise StaleObservation("one submitted frame changed its completion provenance")
        self.last = (incarnation, completed)
        scene = value.get("scene_revision")
        if scene is not None:
            scene = _integer(scene)
        state = value.get("sequence")
        if state is not None:
            state = _integer(state)
        input_epoch = None
        observed_input = value.get("input")
        if observed_input is not None:
            if type(observed_input) is not dict:
                raise ValueError("frame observation has no bounded input source")
            input_epoch = _integer(observed_input.get("source_epoch"), positive=True)
        return incarnation, completed, scene, input_epoch, state

    def baseline(self, deadline: Deadline) -> FrameBaseline:
        reading = self._read(deadline)
        if reading is None:
            raise RuntimeError("this broker supplies no output completion evidence")
        incarnation, completed, _, _, _ = reading
        return FrameBaseline(self, self.session, incarnation,
                             completed.submission if completed is not None else 0)

    def _check_baseline(self, baseline):
        if (type(baseline) is not FrameBaseline or baseline.observer is not self
                or baseline.session != self.session):
            raise StaleObservation("frame baseline belongs to another observer")

    def await_current_scene(self, *, session: str, deadline: Deadline,
                            kind="scanout") -> CompletedFrame:
        """Wait for the scene adopted at the first read to complete on this output.

        The caller must first order a synchronous producer reply past the
        desired change. For example, a UI inventory round trip adopts the
        generation's scene before returning its inventory. A journal message
        alone can precede that adoption and cannot establish this ordering.
        Retain the target revision: later scene changes must not keep moving
        it ahead of a healthy output. This orders sampling after completion;
        the caller still judges its own pixels and semantic outcome.
        """
        return self._await_current_revision(session=session, deadline=deadline, kind=kind,
                                            revision_index=2, label="scene")

    def await_current_state(self, *, session: str, deadline: Deadline,
                            kind="scanout") -> CompletedFrame:
        """Await frame completion past the broker state_revision frozen on first read (used instead
        of scene_revision because color-only adoption may leave scene_revision unchanged).
        Synchronize the producer first; later state changes do not move the target, and this proves
        completion ordering only, not pixels.
        """
        return self._await_current_revision(session=session, deadline=deadline, kind=kind,
                                            revision_index=4, label="state")

    def _await_current_revision(self, *, session, deadline, kind, revision_index, label):
        if type(session) is not str or not session:
            raise ValueError(f"{label} completion requires the producer's broker session")
        if kind not in {"scanout", "readback"}:
            raise ValueError(f"{label} completion requires an explicit completion kind")
        with operation_scope(deadline, guest=self.guest):
            reading = self._read(deadline)
            if reading is None or reading[revision_index] is None:
                raise RuntimeError(f"this broker supplies no adopted {label} completion evidence")
            incarnation, target = reading[0], reading[revision_index]
            while True:
                if self.session != session:
                    raise StaleObservation(f"{label} completion belongs to another broker session")
                if reading is not None:
                    current_incarnation, frame = reading[:2]
                    if current_incarnation != incarnation:
                        raise StaleObservation(
                            f"the output render lifetime changed after {label} adoption")
                    revision = (getattr(frame, f"{label}_revision")
                                if frame is not None else None)
                    if frame is not None and frame.kind == kind and revision >= target:
                        return frame
                sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                          clock=deadline.clock, deadline=deadline)
                reading = self._read(deadline)

    def await_consumed_input(self, baseline: FrameBaseline, receipt: ConsumedInputReceipt, *,
                             deadline: Deadline, kind="scanout") -> CompletedFrame:
        """Await a frame rendered after the consumed-input contiguous prefix (cannot cross earlier
        pending/failed/missing events, sampled at render time so later input or unrelated scene
        changes don't certify/lose the target). Proves broker/generation ordering only—not semantic
        effect, client callbacks, pixels, or completed no-damage renders.
        """
        self._check_baseline(baseline)
        if type(receipt) is not ConsumedInputReceipt:
            raise ValueError("frame input target requires an exact consumed-input receipt")
        receipt.check()
        if receipt.device.token != self.token or receipt.device.session != baseline.session:
            raise StaleObservation("frame input target belongs to another guest or broker session")
        target = receipt.watermark
        _integer(target.source_epoch, positive=True)
        _integer(target.serial, positive=True)
        if kind not in {"scanout", "readback"}:
            raise ValueError("frame input target requires an explicit completion kind")
        with operation_scope(deadline, guest=self.guest):
            while True:
                reading = self._read(deadline)
                receipt.check()
                if reading is not None:
                    incarnation, frame, _scene, input_epoch, _state = reading
                    if incarnation != baseline.incarnation:
                        raise StaleObservation("the output render lifetime changed after the baseline")
                    if input_epoch is not None and input_epoch != target.source_epoch:
                        raise StaleObservation("frame input target belongs to a replaced source epoch")
                    sampled = frame.consumed_input if frame is not None else None
                    if (input_epoch is not None and frame is not None
                            and frame.submission > baseline.submission and frame.kind == kind
                            and sampled is not None and sampled.source_epoch == target.source_epoch
                            and sampled.serial >= target.serial):
                        return frame
                sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                          clock=deadline.clock, deadline=deadline)
