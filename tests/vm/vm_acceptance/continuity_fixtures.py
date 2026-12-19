from dataclasses import dataclass
from enum import Enum
import re


class ContinuityKind(Enum):
    NATIVE = "native"
    TERMINAL = "terminal"


@dataclass(frozen=True)
class OwnedFixtureRef:
    """An issued allocation name; the value itself grants no ownership."""

    kind: ContinuityKind
    allocation: str

    def __post_init__(self):
        if type(self.kind) is not ContinuityKind or type(self.allocation) is not str:
            raise TypeError("continuity needs a declared resource kind and allocation")
        if re.fullmatch(r"[0-9a-f]{32}", self.allocation) is None:
            raise ValueError("continuity allocation is not a bounded creation identity")
