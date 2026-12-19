from dataclasses import dataclass
from enum import Enum
from typing import Protocol
from .operation import Deadline

class GpuSceneExperiment(Enum):
    ATLAS = "draw the static shaped-box atlas and client backdrop"
    WINDOW = "draw one canonical window through scale, translation and opacity"
    MAGNIFICATION = "magnify the static box, backdrop and transformed client composition"

@dataclass(frozen=True)
class GpuSceneStep:
    pass

class GpuSceneFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> None: ...
    def capture_failure(self, failure: BaseException, *, deadline: Deadline) -> None: ...
