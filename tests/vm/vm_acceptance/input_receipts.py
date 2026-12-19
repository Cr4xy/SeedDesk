"""Bounded physical-input evidence reader keeping kernel delivery, broker routing, generation
adoption, client callbacks, and presentation distinct; waits on none and owns no resources.
"""
from dataclasses import dataclass
import re

from .operation import ObservationToken, StaleObservation
from .ui_outcomes import Observation


class InputEvidenceError(ValueError):
    pass


@dataclass(frozen=True)
class InputWatermark:
    source_epoch: int
    serial: int

    def __post_init__(self):
        if not _uint(self.source_epoch) or not _uint(self.serial):
            raise InputEvidenceError("input watermark needs a source epoch and serial")


@dataclass(frozen=True)
class InputDeviceRef:
    token: ObservationToken
    session: str
    source_epoch: int
    incarnation: int
    kernel_device: int
    arrival_serial: int | None
    kernel_input_id: int | None = None


@dataclass(frozen=True)
class ConsumedInputReceipt:
    device: InputDeviceRef
    serial: int
    source_micros: int | None
    kind: str
    device_serial: int | None = None

    def check(self):
        self.device.token.check()

    @property
    def watermark(self):
        self.check()
        return InputWatermark(self.device.source_epoch, self.serial)


_KINDS = {"device_added", "device_removed", "key", "pointer_motion",
          "pointer_button", "pointer_axis", "touch", "gesture"}
_GENERATION = {"pending", "applied", "failed", "not_required"}


def _uint(value, *, zero=False):
    return type(value) is int and (0 if zero else 1) <= value < 2**64


def _progress(progress, epoch):
    if (type(progress) is not dict or type(progress.get("broker_routed")) is not bool
            or progress.get("generation") not in _GENERATION):
        raise InputEvidenceError("input routing evidence is malformed")
    event = progress.get("event")
    if (type(event) is not dict or not _uint(event.get("source_epoch")) or event["source_epoch"] != epoch
            or not _uint(event.get("serial")) or not _uint(event.get("device_incarnation"))
            or not _uint(event.get("device_serial")) or event.get("kind") not in _KINDS
            or (event.get("kernel_device") is not None and not _uint(event["kernel_device"]))
            or (event.get("kernel_input_id") is not None and not _uint(event["kernel_input_id"], zero=True))
            or (event.get("source_micros") is not None and not _uint(event["source_micros"], zero=True))):
        raise InputEvidenceError("input source evidence is malformed")
    return event


def _read(observation):
    if type(observation) is not Observation:
        raise InputEvidenceError("input evidence requires an owned canonical observation")
    observation.token.check()
    desktop = observation.desktop
    if (type(desktop) is not dict or type(desktop.get("schema")) is not int or desktop["schema"] != 1
            or type(desktop.get("session_id")) is not str or not desktop["session_id"]):
        raise InputEvidenceError("input evidence has no broker session")
    value = desktop.get("input")
    if value is None:
        return desktop["session_id"], None
    if (type(value) is not dict or not _uint(value.get("source_epoch"))
            or type(value.get("ordered")) is not bool
            or type(value.get("history_truncated")) is not bool
            or type(value.get("events")) is not list or len(value["events"]) > 256):
        raise InputEvidenceError("input evidence is malformed or oversized")
    if not value["ordered"]:
        raise InputEvidenceError("input source lost ordered completion evidence")
    previous = 0
    for progress in value["events"]:
        event = _progress(progress, value["source_epoch"])
        if previous and event["serial"] != previous + 1:
            raise InputEvidenceError("input source evidence is reordered")
        previous = event["serial"]
    devices = value.get("devices", [])
    if type(devices) is not list or len(devices) > 128:
        raise InputEvidenceError("input device evidence is malformed or oversized")
    incarnations = set()
    for progress in devices:
        event = _progress(progress, value["source_epoch"])
        if event["device_incarnation"] in incarnations:
            raise InputEvidenceError("input device evidence repeats an incarnation")
        incarnations.add(event["device_incarnation"])
    settled = value.get("settled")
    if settled is not None:
        if (type(settled) is not dict or settled.get("source_epoch") != value["source_epoch"]
                or not _uint(settled.get("source_epoch")) or not _uint(settled.get("serial"))
                or not previous or settled["serial"] > previous):
            raise InputEvidenceError("input completion prefix is malformed")
    return desktop["session_id"], value


def _device_records(observation, device):
    if type(device) is not InputDeviceRef:
        raise InputEvidenceError("input evidence requires a retained device arrival")
    device.token.check()
    session, value = _read(observation)
    if observation.token != device.token or session != device.session:
        raise StaleObservation("input evidence belongs to another guest or broker session")
    if value is None:
        return ()
    if value["source_epoch"] != device.source_epoch:
        raise StaleObservation("input evidence belongs to a replaced source epoch")
    records = {}
    for record in [*value["events"], *value.get("devices", [])]:
        event = record["event"]
        if (event["device_incarnation"] != device.incarnation
                or event["kernel_device"] != device.kernel_device):
            continue
        if device.kernel_input_id is not None and event.get("kernel_input_id") != device.kernel_input_id:
            raise InputEvidenceError("input source changed its retained kernel allocation")
        prior = records.setdefault(event["serial"], record)
        if prior != record:
            raise InputEvidenceError("input source has contradictory completion records")
    return tuple(records[serial] for serial in sorted(records))


def _complete(progress):
    if progress["generation"] == "failed":
        raise InputEvidenceError("the input generation response failed")
    return progress["broker_routed"] and progress["generation"] in {"applied", "not_required"}


def consumed_input(observation, device, kernel_edge, *, kind):
    """
    Joins an exact monotonic kernel event only after its timestamp group closes (requiring a
    strictly later same-device event so equal-timestamp arrivals cannot make a join ambiguous).
    Refuses truncated history and realtime-to-monotonic estimates.
    """
    records = _device_records(observation, device)
    if (kind not in _KINDS - {"device_added", "device_removed"}
            or type(kernel_edge) is not dict
            or kernel_edge.get("kernel_device") != device.kernel_device
            or not _uint(kernel_edge.get("kernel_monotonic_ns"), zero=True)
            or kernel_edge["kernel_monotonic_ns"] % 1000):
        raise InputEvidenceError("input join needs exact monotonic kernel evidence for this device")
    micros = kernel_edge["kernel_monotonic_ns"] // 1000
    matches = [record for record in records if record["event"]["kind"] == kind
               and record["event"]["source_micros"] == micros]
    if len(matches) > 1:
        raise InputEvidenceError("kernel timestamp matches multiple source events")
    if not matches:
        return None
    event = matches[0]["event"]
    before = any(record["event"]["serial"] < event["serial"]
                 and (record["event"]["kind"] == "device_added"
                      or record["event"]["source_micros"] is not None
                      and record["event"]["source_micros"] < micros) for record in records)
    after = any(record["event"]["serial"] > event["serial"]
                and record["event"]["source_micros"] is not None
                and record["event"]["source_micros"] > micros for record in records)
    if not before or not after or not _complete(matches[0]):
        return None
    return ConsumedInputReceipt(device, event["serial"], micros, kind, event["device_serial"])


def consumed_device_removal(observation, device):
    matches = [record for record in _device_records(observation, device)
               if record["event"]["kind"] == "device_removed"]
    if len(matches) > 1:
        raise InputEvidenceError("input device has contradictory removal receipts")
    if not matches or not _complete(matches[0]):
        return None
    event = matches[0]["event"]
    return ConsumedInputReceipt(device, event["serial"], None, "device_removed", event["device_serial"])


class OwnedInputJoin:
    """Private producer adapter for one mapped report per consumed ACK.

    The retained producer owns the only writing descriptor, disabled repeat,
    its kernel witness and its single pending batch. The scenario input lane
    serializes its calls. This class owns no process or transport and must not
    be exposed as a caller-supplied uniqueness promise in a scenario body.
    """

    @classmethod
    def observe(cls, ready, observation):
        """Bind a freshly created producer only after actual source arrival."""
        if (type(ready) is not dict or type(ready.get("schema")) is not int or ready["schema"] != 1
                or type(ready.get("allocation")) is not str
                or re.fullmatch(r"[0-9a-f]{32}", ready["allocation"]) is None
                or not _uint(ready.get("kernel_device")) or ready.get("clock") != "monotonic"
                or not _uint(ready.get("kernel_input_id"), zero=True)
                or ready.get("repeat") != "disabled" or type(ready.get("produced_reports")) is not int
                or ready["produced_reports"] != 0 or ready.get("device_kind") not in {"keyboard", "relative"}):
            raise InputEvidenceError("owned input requires a fresh non-repeating monotonic producer")
        session, value = _read(observation)
        if value is None:
            return None
        matches = [progress for progress in value.get("devices", [])
                   if progress["event"]["kernel_device"] == ready["kernel_device"]
                   and progress["event"].get("kernel_input_id") == ready["kernel_input_id"]
                   and progress["event"]["kind"] != "device_removed"]
        if len(matches) > 1:
            raise InputEvidenceError("owned input has contradictory active incarnations")
        if not matches:
            if len([progress for progress in value.get("devices", [])
                    if progress["event"]["kind"] != "device_removed"]) >= 64:
                raise InputEvidenceError("input observation capacity cannot admit this device")
            return None
        progress = matches[0]
        event = progress["event"]
        if event["kind"] != "device_added" or event["device_serial"] != 1:
            raise InputEvidenceError("owned input arrived with unaccounted prior events")
        if not _complete(progress) or not cls._covered(value, event["serial"]):
            return None
        device = InputDeviceRef(observation.token, session, value["source_epoch"],
                                event["device_incarnation"], ready["kernel_device"], event["serial"],
                                ready["kernel_input_id"])
        return cls(ready, device)

    def __init__(self, ready, device):
        self.__device = device
        self.__allocation = ready["allocation"]
        self.__kind = ready["device_kind"]
        self.__ordinal = 1
        self.__batch = 0
        self.__pending = None
        self.__issued = None
        self.__failure = None
        self.__retired = False

    @staticmethod
    def _covered(value, serial):
        settled = value.get("settled")
        return settled is not None and settled["serial"] >= serial

    def _check(self):
        self.__device.token.check()
        if self.__retired:
            raise StaleObservation("owned input producer was retired")
        if self.__failure is not None:
            raise InputEvidenceError("owned input admission previously failed") from self.__failure

    @property
    def binding(self):
        self._check()
        return {"allocation": self.__allocation, "broker_session": self.__device.session,
                "source_epoch": self.__device.source_epoch,
                "device_incarnation": self.__device.incarnation,
                "arrival_serial": self.__device.arrival_serial,
                "arrival_device_serial": 1, "kernel_device": self.__device.kernel_device,
                "kernel_input_id": self.__device.kernel_input_id}

    def admit(self, batch_id, report):
        """Reserve before transport dispatch; an uncertain delivery is never replayed."""
        self._check()
        try:
            if self.__pending is not None or not _uint(batch_id) or batch_id != self.__batch + 1:
                raise InputEvidenceError("owned input requires the next unsubmitted batch")
            if (type(report) is not list or not 1 <= len(report) <= 2
                    or any(type(edge) is not list or len(edge) != 3
                           or any(type(part) is not int for part in edge) for edge in report)):
                raise InputEvidenceError("owned input requires one bounded declared report")
            if self.__kind == "keyboard":
                valid = (len(report) == 1 and report[0][0] == 1
                         and 1 <= report[0][1] <= 255 and report[0][2] in (0, 1))
                kind = "key"
            else:
                valid = (len({edge[1] for edge in report}) == len(report)
                         and all(edge[0] == 2 and edge[1] in (0, 1)
                                 and -32767 <= edge[2] <= 32767 and edge[2] != 0 for edge in report))
                kind = "pointer_motion"
            if not valid:
                raise InputEvidenceError("this report has no qualified one-event source mapping")
            self.__pending = (batch_id, tuple(tuple(edge) for edge in report), kind)
        except BaseException as error:
            self.__failure = error
            raise

    def consumed(self, observation, witness):
        """Join the exact pending report; source admission alone never succeeds."""
        self._check()
        try:
            if self.__pending is None:
                raise InputEvidenceError("owned input has no submitted report to consume")
            batch_id, report, kind = self.__pending
            if (type(witness) is not dict or type(witness.get("schema")) is not int or witness["schema"] != 1
                    or any(type(witness.get(key)) is not type(value) or witness[key] != value
                           for key, value in self.binding.items())
                    or type(witness.get("batch_id")) is not int or witness["batch_id"] != batch_id
                    or type(witness.get("produced_reports")) is not int or witness["produced_reports"] != batch_id
                    or witness.get("clock") != "monotonic"
                    or type(witness.get("reports")) is not list or len(witness["reports"]) != 1):
                raise InputEvidenceError("kernel witness belongs to another owned report")
            edges = witness["reports"][0]
            if (type(edges) is not list or len(edges) != len(report) + 1
                    or any(type(edge) is not list or len(edge) != 4
                           or not _uint(edge[0], zero=True)
                           or any(type(part) is not int for part in edge[1:]) for edge in edges)
                    or tuple(tuple(edge[1:]) for edge in edges[:-1]) != report
                    or edges[-1][1:] != [0, 0, 0]
                    or len({edge[0] for edge in edges}) != 1):
                raise InputEvidenceError("kernel witness does not close the exact submitted report")
            micros = edges[0][0]
            _device_records(observation, self.__device)
            _, value = _read(observation)
            if value is None:
                return None
            matches = [progress for progress in value.get("devices", [])
                       if progress["event"]["device_incarnation"] == self.__device.incarnation
                       and progress["event"]["kernel_device"] == self.__device.kernel_device
                       and progress["event"].get("kernel_input_id") == self.__device.kernel_input_id]
            if not matches:
                raise InputEvidenceError("the admitted device lost its retained receipt")
            progress = matches[0]
            event = progress["event"]
            if event["device_serial"] == self.__ordinal:
                return None
            if (event["device_serial"] != self.__ordinal + 1 or event["kind"] != kind
                    or event["source_micros"] != micros):
                raise InputEvidenceError("the owned report has an unexpected source event")
            if not _complete(progress) or not self._covered(value, event["serial"]):
                return None
            if self.__issued is None:
                self.__issued = ConsumedInputReceipt(self.__device, event["serial"], micros,
                                                     kind, event["device_serial"])
            return self.__issued
        except BaseException as error:
            self.__failure = error
            raise

    def acknowledgement(self, receipt):
        self._check()
        if receipt is not self.__issued or receipt is None or self.__pending is None:
            raise InputEvidenceError("input acknowledgement requires its issued consumption receipt")
        return {**self.binding, "batch_id": self.__pending[0], "serial": receipt.serial,
                "device_serial": receipt.device_serial}

    def acknowledged(self, receipt):
        self.acknowledgement(receipt)
        self.__ordinal = receipt.device_serial
        self.__batch = self.__pending[0]
        self.__pending = self.__issued = None

    def retire(self):
        self.__retired = True
