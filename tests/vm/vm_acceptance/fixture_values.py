"""Closed codecs for case handoffs, including values snapshots cannot restore."""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
import hashlib
import json
import os
from pathlib import Path
import stat

from .continuity_fixtures import ContinuityKind, OwnedFixtureRef
import atomic_file


class FixtureCodec(Enum):
    TEXT = "text"
    COUNT = "count"
    BOOLEAN = "boolean"
    GUEST_PID = "guest_pid"
    FRAME = "frame"
    OUTPUTS = "outputs"
    RECTANGLE = "rectangle"
    HOST_DEADLINE = "host_deadline"
    OWNED_NATIVE = "owned_native"
    OWNED_TERMINAL = "owned_terminal"
    CONVERSATION_EVIDENCE = "conversation_evidence"


@dataclass(frozen=True)
class FixtureSpec:
    codec: FixtureCodec

    @property
    def host_time_bound(self):
        return self.codec is FixtureCodec.HOST_DEADLINE

    @property
    def live_evidence(self):
        return self.codec is FixtureCodec.CONVERSATION_EVIDENCE

    @property
    def resource_kind(self):
        return {FixtureCodec.OWNED_NATIVE: ContinuityKind.NATIVE,
                FixtureCodec.OWNED_TERMINAL: ContinuityKind.TERMINAL}.get(self.codec)


MAX_FIXTURE_BYTES = 64 * 1024 * 1024


def _rectangle(value):
    if type(value) is not tuple or len(value) != 4 or any(type(item) is not int for item in value):
        raise TypeError("expected a four-integer rectangle tuple")
    return value


def validate(codec: FixtureCodec, value):
    if codec in (FixtureCodec.OWNED_NATIVE, FixtureCodec.OWNED_TERMINAL):
        expected = FixtureSpec(codec).resource_kind
        if type(value) is not OwnedFixtureRef or value.kind is not expected:
            raise TypeError("expected the declared runner-issued resource reference")
    elif codec is FixtureCodec.CONVERSATION_EVIDENCE:
        # This closed schema lends observations, never process ownership.
        from .mutator_conversations_fixture_backend import validate_conversation_evidence_value
        try:
            validate_conversation_evidence_value(value)
        except (TypeError, ValueError) as error:
            raise TypeError("expected complete immutable conversation evidence") from error
    elif codec is FixtureCodec.TEXT:
        if type(value) is not str or len(value.encode()) > MAX_FIXTURE_BYTES:
            raise TypeError("expected bounded fixture text")
    elif codec in (FixtureCodec.COUNT, FixtureCodec.GUEST_PID):
        if type(value) is not int or value < 0:
            raise TypeError("expected a nonnegative fixture integer")
    elif codec is FixtureCodec.BOOLEAN:
        if type(value) is not bool:
            raise TypeError("expected an established fixture boolean")
    elif codec is FixtureCodec.FRAME:
        if not isinstance(value, Path):
            raise TypeError("expected a host artifact Path")
    elif codec is FixtureCodec.RECTANGLE:
        _rectangle(value)
    elif codec is FixtureCodec.OUTPUTS:
        if type(value) is not dict or not value or any(type(key) is not int for key in value):
            raise TypeError("expected declared output-space values")
        for entry in value.values():
            if type(entry) is not dict or set(entry) != {"guest_rectangle", "snapshot"}:
                raise TypeError("output spaces contain only declared rectangles")
            for rectangle in entry.values():
                _rectangle(rectangle)
    elif codec is FixtureCodec.HOST_DEADLINE:
        import math
        if type(value) not in (float, int) or not math.isfinite(value):
            raise TypeError("expected a finite host deadline")
    else:
        raise TypeError("fixture has no declared value codec")


def _freeze(codec, value):
    if FixtureSpec(codec).live_evidence:
        raise TypeError("live observation evidence cannot be captured or restored with a guest snapshot")
    validate(codec, value)
    if FixtureSpec(codec).resource_kind is not None:
        raise TypeError("continuity resources require the unimplemented snapshot ownership transaction")
    if codec is FixtureCodec.HOST_DEADLINE:
        raise TypeError("host-time-bound fixtures cannot be restored")
    if codec is FixtureCodec.FRAME:
        descriptor = os.open(value, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as stream:
            before = os.fstat(stream.fileno())
            if not stat.S_ISREG(before.st_mode):
                raise TypeError("fixture artifact must be a regular file")
            data = stream.read(MAX_FIXTURE_BYTES + 1)
            after = os.fstat(stream.fileno())
        identity = lambda info: (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
        if len(data) > MAX_FIXTURE_BYTES or identity(before) != identity(after):
            raise TypeError("fixture artifact changed while being frozen or exceeded its bound")
        return data
    if codec is FixtureCodec.OUTPUTS:
        return tuple((key, entry["guest_rectangle"], entry["snapshot"]) for key, entry in sorted(value.items()))
    return value


@dataclass(frozen=True)
class FrozenFixtures:
    entries: tuple

    @classmethod
    def capture(cls, values, specs):
        frozen = []
        for fixture, value in values.items():
            try:
                codec = specs[fixture].codec
                frozen.append((fixture, codec, _freeze(codec, value)))
            except (TypeError, OSError, KeyError) as error:
                raise TypeError(f"fixture {fixture.value} cannot be repeated: {error}") from error
        return cls(tuple(frozen))

    def digest(self):
        return hashlib.sha256(json.dumps([
            (fixture.value, codec.value, hashlib.sha256(value).hexdigest() if type(value) is bytes else value)
            for fixture, codec, value in self.entries
        ], sort_keys=True).encode()).hexdigest()

    def realize(self, directory: Path):
        for _fixture, codec, _value in self.entries:
            if FixtureSpec(codec).live_evidence:
                raise TypeError("live observation evidence cannot be restored with a guest snapshot")
        directory.mkdir(parents=True, exist_ok=False)
        values = {}
        for fixture, codec, value in self.entries:
            if codec is FixtureCodec.FRAME:
                path = directory / (fixture.value + ".ppm")
                atomic_file.write_bytes(path, value)
                values[fixture] = path
            elif codec is FixtureCodec.OUTPUTS:
                values[fixture] = {key: {"guest_rectangle": rectangle, "snapshot": snapshot}
                                   for key, rectangle, snapshot in value}
            else:
                values[fixture] = value
        return values
