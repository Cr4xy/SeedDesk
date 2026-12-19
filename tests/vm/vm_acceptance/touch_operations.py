"""QMP replies prove transport dispatch only; the executor must independently observe the UI
outcome, and this adapter never retries a business gesture.
"""
from dataclasses import dataclass

from .input_receipts import _read
from .operation import ObservationToken, StaleObservation, cleanup_on_failure
from .semantic_operations import PreparedPress
from .ui_outcomes import ControlRef, UnsupportedOutcome


@dataclass(frozen=True)
class TouchPress:
    target: ControlRef


@dataclass(frozen=True)
class InputSourceFence:
    token: ObservationToken
    session: str
    epoch: int

    @classmethod
    def capture(cls, observation):
        session, source = _read(observation)
        if source is None:
            raise UnsupportedOutcome("touch dispatch requires its canonical input source")
        return cls(observation.token, session, source["source_epoch"])

    def check(self, observation):
        self.token.check()
        session, source = _read(observation)
        if (observation.token != self.token or session != self.session or source is None
                or source["source_epoch"] != self.epoch):
            raise StaleObservation("touch observation changed its guest, session or input source")


@dataclass(frozen=True)
class TouchOwner:
    process: object
    incarnation: int
    monitor: object

    @classmethod
    def capture(cls, guest):
        return cls(guest.process, guest._qemu_incarnation, guest.qmp_session)

    def check(self, guest):
        if (guest.process is not self.process or guest._qemu_incarnation != self.incarnation
                or guest.qmp_session is not self.monitor):
            raise StaleObservation("the touchscreen's QEMU owner was replaced")


@dataclass(frozen=True)
class PreparedTouch:
    press: PreparedPress
    source: InputSourceFence
    bounds: tuple[int, int, int, int]
    owner: TouchOwner


def touch_bounds(guest):
    """Uses display0's touchscreen on a single-output fixture; multi-output and rotation mapping are
    deliberately not inferred from the mouse union.
    """
    from .pointer import guest_pointer_space

    outputs, bounds = guest_pointer_space(guest)
    if set(outputs) != {0}:
        raise UnsupportedOutcome("semantic touch currently requires the single display0 output")
    return bounds


@dataclass(frozen=True)
class TouchDispatchReceipt:
    """Two matched QMP replies, never a downstream consumption receipt."""
    source: InputSourceFence
    tracking: int
    request_ids: tuple[int, int]
    target: ControlRef


def _replies(responses, count):
    if (type(responses) is not list or len(responses) != count
            or any(type(reply) is not dict or set(reply) != {"id", "return"}
                   or type(reply["id"]) is not int or reply["id"] <= 0
                   or type(reply["return"]) is not dict or reply["return"] != {}
                   for reply in responses)):
        raise RuntimeError("touch dispatch lacks every complete matched QMP reply")
    identities = tuple(reply["id"] for reply in responses)
    if any(right <= left for left, right in zip(identities, identities[1:])):
        raise RuntimeError("touch dispatch repeats or reorders a QMP request identity")
    return identities


def dispatch_touch(guest, prepared, tracking, deadline, ledger):
    from .scenario_transport import AccessPurpose, transport_access
    from .pointer import absolute_axis
    from .touch_input import qmp_multitouch_event

    if type(prepared) is not PreparedTouch or type(tracking) is not int or not 1 <= tracking <= 65535:
        raise TypeError("touch dispatch requires its prepared target and owned contact identity")
    prepared.source.token.check()
    prepared.owner.check(guest)
    left, top, width, height = prepared.bounds
    x, y = prepared.press.point.x // 1024 - left, prepared.press.point.y // 1024 - top
    if not (width > 0 and height > 0 and 0 <= x < width and 0 <= y < height):
        raise UnsupportedOutcome("the confirmed touch point lies outside its output")
    x, y = absolute_axis(x, width), absolute_axis(y, height)

    def packet(events):
        return ("input-send-event", {"device": "display0", "head": 0, "events": events})

    def release():
        # A lost reply can follow an applied begin. Cleanup bypasses the ended
        # business observation/deadline and releases only this owned slot.
        prepared.owner.check(guest)
        with transport_access(guest, AccessPurpose.CLEANUP, owner=ledger):
            _replies([guest.qmp(*packet([qmp_multitouch_event("cancel", 0, -1, "x", 0)]))], 1)

    deadline.check("dispatching one owned touch")
    with cleanup_on_failure(release):
        with transport_access(guest, AccessPurpose.DISPATCH, owner=ledger):
            replies = guest.qmp_many([
                packet([qmp_multitouch_event("begin", 0, tracking, "x", x),
                        qmp_multitouch_event("data", 0, tracking, "x", x),
                        qmp_multitouch_event("data", 0, tracking, "y", y)]),
                packet([qmp_multitouch_event("end", 0, -1, "x", x)]),
            ])
        ids = _replies(replies, 2)
        prepared.source.token.check()
        deadline.check("accepting the complete touch dispatch")
    return TouchDispatchReceipt(prepared.source, tracking, ids, ControlRef(prepared.press.selector))
