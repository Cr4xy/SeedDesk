"""Epoch-owned host evidence which cannot survive a restored guest world."""
from __future__ import annotations

from enum import Enum
import hashlib

from .operation import ObservationAuthority, StaleObservation


class EvidenceSlot(Enum):
    OUTPUT_SPACE = "output_space"
    MUTATOR_LIVE_RECTANGLE = "mutator_live_rectangle"


def _copy(value):
    if type(value) in (str, int, bool, float, type(None)):
        return value
    if type(value) is tuple:
        return tuple(_copy(item) for item in value)
    if type(value) is dict:
        return {_copy(key): _copy(item) for key, item in value.items()}
    raise TypeError("observation caches accept only value evidence, never resources")


class ObservationEpoch:
    def __init__(self, authority: ObservationAuthority):
        self.token = authority.capture()
        self._ready = False
        self._values = {}
        self._history_size = 0
        self._history_digest = hashlib.sha256(b"").digest()
        self._history_generation = 0

    def publish(self):
        self.token.check()
        self._ready = True

    def retire(self):
        self._ready = False
        self._values.clear()

    def _check(self):
        self.token.check()
        if not self._ready:
            raise StaleObservation("the guest observation epoch is not ready")

    def lookup(self, slot: EvidenceSlot, generation):
        self._check()
        entry = self._values.get(slot)
        if entry is None or entry[0] != generation:
            return None
        return _copy(entry[1])

    def history_generation(self, journal: str):
        """Namespace counters by one append-only source history, without storing text."""
        self._check()
        encoded = journal.encode()
        if (len(encoded) < self._history_size
                or hashlib.sha256(encoded[:self._history_size]).digest() != self._history_digest):
            self._history_generation += 1
            self._values.clear()
        self._history_size = len(encoded)
        self._history_digest = hashlib.sha256(encoded).digest()
        return self._history_generation

    def contains(self, slot: EvidenceSlot):
        self._check()
        return slot in self._values

    def remember(self, slot: EvidenceSlot, generation, value):
        self._check()
        if not isinstance(slot, EvidenceSlot):
            raise TypeError("an observation cache needs a declared slot")
        self._values[slot] = (_copy(generation), _copy(value))

    def forget(self, slot: EvidenceSlot):
        self._check()
        self._values.pop(slot, None)
