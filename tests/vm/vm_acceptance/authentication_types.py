"""Private, content-free authentication records for trusted driver composition (not
ordinary-scenario exports); credentials are opaque single-use dispatch leases, never action strings
or observation values.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum

from .operation import ObservationToken, StaleObservation


class AuthenticationPhase(Enum):
    INACTIVE = "inactive"
    IDLE = "idle"
    WAITING = "waiting"
    PROMPT = "prompt"


class AuthenticationResult(Enum):
    ACCEPTED = "accepted"
    REJECTED = "rejected"
    CANCELLED = "cancelled"
    FAULTED = "faulted"


@dataclass(frozen=True)
class AuthenticationRef:
    token: ObservationToken
    session: str
    build: str
    scope: str


@dataclass(frozen=True)
class AuthenticationCondition:
    target: AuthenticationRef
    phase: AuthenticationPhase
    reset_sequence: int | None = None
    attempt: int | None = None
    prompt: int | None = None
    masked: bool | None = None
    result: AuthenticationResult | None = None


@dataclass(frozen=True)
class AuthenticationSnapshot:
    target: AuthenticationRef
    phase: AuthenticationPhase
    reset_sequence: int
    attempt: int | None
    prompt: int | None
    masked: bool | None
    input_ready: bool
    can_begin: bool
    completion: tuple[int, int | None, AuthenticationResult] | None

    def check(self):
        self.target.token.check()


def _number(value, *, positive=False):
    return type(value) is int and (1 if positive else 0) <= value < 2**64


def decode_authentication(reference, wire):
    """Decode one complete producer snapshot, never a join across reads."""
    if type(wire) is not dict or set(wire) != {
            "scope", "phase", "reset_sequence", "attempt", "prompt",
            "input_ready", "can_begin", "completion"}:
        raise ValueError("authentication observation has no exact bounded schema")
    if (type(wire["scope"]) is not str or len(wire["scope"]) != 32
            or any(c not in "0123456789abcdef" for c in wire["scope"])):
        raise ValueError("authentication observation has an invalid producer scope")
    if wire["scope"] != reference.scope:
        raise StaleObservation("the authentication curtain or generation was replaced")
    phase = AuthenticationPhase(wire["phase"])
    if (not _number(wire["reset_sequence"])
            or (wire["attempt"] is not None and not _number(wire["attempt"]))
            or type(wire["input_ready"]) is not bool or type(wire["can_begin"]) is not bool):
        raise ValueError("authentication observation has invalid ownership or readiness")
    prompt = wire["prompt"]
    if prompt is not None and (type(prompt) is not dict or set(prompt) != {"serial", "masked"}
            or not _number(prompt["serial"], positive=True) or type(prompt["masked"]) is not bool):
        raise ValueError("authentication prompt identity is invalid")
    completion = wire["completion"]
    if completion is not None:
        if (type(completion) is not dict or set(completion) != {"attempt", "prompt", "result"}
                or not _number(completion["attempt"])
                or (completion["prompt"] is not None and not _number(completion["prompt"], positive=True))):
            raise ValueError("authentication completion identity is invalid")
        completion = (completion["attempt"], completion["prompt"],
                      AuthenticationResult(completion["result"]))
    attempt, ready, begin = wire["attempt"], wire["input_ready"], wire["can_begin"]
    valid = {
        AuthenticationPhase.INACTIVE: attempt is None and prompt is None and not ready and not begin,
        AuthenticationPhase.IDLE: attempt is None and prompt is None and (not begin or ready),
        AuthenticationPhase.WAITING: attempt is not None and prompt is None and not begin,
        AuthenticationPhase.PROMPT: attempt is not None and prompt is not None and not begin,
    }[phase]
    if not valid:
        raise ValueError("authentication observation contradicts its conversation phase")
    return AuthenticationSnapshot(reference, phase, wire["reset_sequence"], attempt,
        None if prompt is None else prompt["serial"], None if prompt is None else prompt["masked"],
        ready, begin, completion)


class AuthenticationStep(Enum):
    RESET = "authentication_reset"
    BEGIN = "authentication_begin"
    SUBMIT = "authentication_submit"


class _CredentialLease:
    __slots__ = ("__target", "__owner", "__secret")

    def __init__(self, target, owner, secret):
        if (type(target) is not AuthenticationRef or type(secret) is not str
                or not secret or not secret.isascii() or not secret.isprintable()
                or len(secret.encode()) > 256):
            raise ValueError("credential dispatch requires its owned bounded fixture credential")
        self.__target, self.__owner, self.__secret = target, owner, secret

    def __repr__(self):
        return "<owned credential lease>"

    def _consume(self, target, owner):
        target.token.check()
        owner._admit()
        if target != self.__target or owner is not self.__owner or self.__secret is None:
            raise RuntimeError("credential dispatch lease is foreign or retired")
        value, self.__secret = self.__secret, None
        return value

    def _retire(self):
        self.__secret = None


@dataclass(frozen=True)
class AuthenticationInput:
    target: AuthenticationRef
    step: AuthenticationStep
    credential: _CredentialLease | None = field(default=None, repr=False)

    def family(self):
        if type(self.target) is not AuthenticationRef or type(self.step) is not AuthenticationStep:
            raise TypeError("authentication input requires its exact owned destination and step")
        if ((self.step is AuthenticationStep.SUBMIT and type(self.credential) is not _CredentialLease)
                or (self.step is not AuthenticationStep.SUBMIT and self.credential is not None)):
            raise TypeError("only a credential submission can carry its private dispatch lease")
        return self.step.value
