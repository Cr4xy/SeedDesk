"""Enforces case transport boundaries on Guest: active-case tracking blocks threads spawned without
copied context, and copied contexts expire with lexical scope (prevents accidental misuse, not a
Python sandbox).
"""
from __future__ import annotations

from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from enum import Enum

from .operation_executor import case_ledger_scope


class TransportRefused(RuntimeError):
    """An ordinary case attempted transport outside a declared operation."""


class AccessPurpose(Enum):
    OBSERVATION = "observation"
    PREPARATION = "pointer preparation and point inspection"
    DISPATCH = "one completed-operation dispatch"
    FIXTURE = "finite fixture control"
    EXPERIMENT = "declared physical experiment"
    CLEANUP = "owned resource retirement"


@dataclass
class _Case:
    guest: object
    ledger: object
    token: object
    input_owner: tuple
    active: bool = True

    def check_cleanup_owner(self):
        process, incarnation, monitor = _input_owner(self.guest)
        if (process is not self.input_owner[0] or incarnation != self.input_owner[1]
                or monitor is not self.input_owner[2]):
            self.refuse("resource cleanup cannot reach a replacement guest input owner")

    def refuse(self, message):
        error = TransportRefused(message)
        current = getattr(self.guest, _ATTRIBUTE, None)
        if current is not None:
            current.ledger._reject(error)
        self.ledger._reject(error)
        raise error


@dataclass
class _Access:
    case: _Case
    purpose: AccessPurpose
    invocation: int | None
    active: bool = True


_ACCESS: ContextVar[_Access | None] = ContextVar("scenario_transport_access", default=None)
_ATTRIBUTE = "_scenario_transport_case"


def _input_owner(guest):
    return (getattr(guest, "process", None), getattr(guest, "_qemu_incarnation", None),
            getattr(guest, "qmp_session", None))


@contextmanager
def case_transport_scope(guest, ledger):
    if getattr(guest, _ATTRIBUTE, None) is not None:
        raise TransportRefused("a Guest already belongs to an ordinary scenario")
    case = _Case(guest, ledger, guest.observation_authority.capture(), _input_owner(guest))
    setattr(guest, _ATTRIBUTE, case)
    reset = _ACCESS.set(None)
    try:
        with case_ledger_scope(ledger):
            yield
    finally:
        case.active = False
        setattr(guest, _ATTRIBUTE, None)
        _ACCESS.reset(reset)


@contextmanager
def transport_access(guest, purpose: AccessPurpose, *, owner=None):
    if type(purpose) is not AccessPurpose:
        raise TypeError("transport access needs a declared runner purpose")
    case = getattr(guest, _ATTRIBUTE, None)
    if case is not None and owner is not None and owner is not case.ledger:
        case.refuse("the transport grant belongs to another ordinary case")
    if owner is not None:
        try:
            owner._admit()
        except BaseException as error:
            if case is not None:
                case.ledger._reject(error)
            raise
    if case is None:
        yield
        return
    if not case.active or case.guest is not guest:
        case.refuse("the transport owner has retired")
    if purpose is not AccessPurpose.CLEANUP:
        case.token.check()
    else:
        case.check_cleanup_owner()
    invocation = case.ledger._pending_invocation()
    access = _Access(case, purpose, invocation)
    reset = _ACCESS.set(access)
    try:
        yield
    finally:
        access.active = False
        _ACCESS.reset(reset)


def check_transport(guest) -> AccessPurpose | None:
    case = getattr(guest, _ATTRIBUTE, None)
    access = _ACCESS.get()
    # A copied context must not regain unrestricted Guest access after its case
    # has ended, even though the outer runner is again allowed to own the VM.
    if case is None:
        if access is not None and access.case.guest is guest:
            access.case.refuse("the retained transport access has retired")
        return None
    if (not case.active or access is None or not access.active
            or access.case is not case or case.guest is not guest):
        case.refuse("ordinary scenarios must use their declared operation or fixture interface")
    if access.purpose is not AccessPurpose.CLEANUP:
        case.token.check()
        if access.invocation is None:
            case.ledger.assert_accepted()
        else:
            case.ledger._require_pending(access.invocation)
    else:
        case.check_cleanup_owner()
    return access.purpose


def retain_cleanup(cleanup):
    """Keep only retirement authority when an input scope lends a resource."""
    access = _ACCESS.get()
    if access is None:
        return cleanup
    case = access.case

    def retire():
        if not case.active or getattr(case.guest, _ATTRIBUTE, None) is not case:
            case.refuse("resource retirement belongs to an ended scenario")
        with transport_access(case.guest, AccessPurpose.CLEANUP, owner=case.ledger):
            cleanup()

    return retire


def _input_allowed(purpose, *, release=False, preparation=False):
    return (purpose is None or purpose in {AccessPurpose.DISPATCH, AccessPurpose.EXPERIMENT}
            or release and purpose in {AccessPurpose.PREPARATION, AccessPurpose.CLEANUP}
            or preparation and purpose is AccessPurpose.PREPARATION)


def _refuse_input(guest):
    case = getattr(guest, _ATTRIBUTE, None)
    if case is not None:
        case.refuse("input transport requires its operation dispatch or declared physical experiment")
    raise TransportRefused("input transport has no live scenario owner")


def check_business_input(guest):
    if not _input_allowed(check_transport(guest)):
        _refuse_input(guest)


def check_hmp(guest, command: str):
    purpose = check_transport(guest)
    if purpose is None:
        return
    parts = command.split()
    if not parts or parts[0] not in {"screendump", "info", "mouse_set"}:
        getattr(guest, _ATTRIBUTE).refuse("the monitor command has no declared scenario transport capability")
    if parts[0] == "mouse_set":
        # Choosing which emulated mouse unaddressed buttons reach moves no
        # pointer and presses nothing; it is allowed wherever a release is,
        # because a release is what it precedes at the latest.
        if not _input_allowed(purpose, release=True):
            _refuse_input(guest)
        return


def check_qmp(guest, execute: str, arguments: dict | None, *, batched=False):
    purpose = check_transport(guest)
    if purpose is None:
        return
    from .emulator_devices import DEVICE_COMMANDS, consume_device_permit
    if execute in DEVICE_COMMANDS:
        try:
            consume_device_permit(guest, execute, arguments, batched=batched)
        except TransportRefused as error:
            getattr(guest, _ATTRIBUTE).refuse(str(error))
        return
    if execute == "human-monitor-command":
        check_hmp(guest, (arguments or {}).get("command-line", ""))
        return
    if execute in {"query-status", "query-mice", "screendump"}:
        return
    if execute != "input-send-event":
        getattr(guest, _ATTRIBUTE).refuse("the QMP command has no declared scenario transport capability")
    for event in (arguments or {}).get("events", ()):
        kind = event.get("type")
        data = event.get("data", {})
        release = (kind in {"key", "btn"} and data.get("down") is False
                   or kind == "mtt" and data.get("type") == "cancel"
                   and data.get("slot") == 0 and data.get("tracking-id") == -1
                   and data.get("axis") == "x" and data.get("value") == 0)
        preparation = kind in {"rel", "abs"} or (
            kind == "key" and data.get("key", {}).get("type") == "qcode"
            and data["key"].get("data") in {"ret", "esc"})
        if not _input_allowed(purpose, release=release, preparation=preparation):
            _refuse_input(guest)
