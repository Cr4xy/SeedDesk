"""Data-only shortcut experiment records that grant no transport access; only runner composition
binds them to a Guest and pending-operation ledger.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum

from .shortcut_fixtures import ShortcutClient


class ExperimentId(Enum):
    CHORD_DELIVERY = "shortcut-chord-delivery"
    KEYBOARD_LIFETIME = "shortcut-keyboard-lifetime"


class TestChord(Enum):
    CTRL_Z = "ctrl-z"
    CTRL_F10 = "ctrl-f10"


@dataclass(frozen=True)
class ClientExperiment:
    client: ShortcutClient


@dataclass(frozen=True)
class ChordDelivery:
    client: ShortcutClient
    chord: TestChord
    count: int


@dataclass(frozen=True)
class ExperimentResult:
    experiment: ExperimentId
    counts: tuple[int, ...]


