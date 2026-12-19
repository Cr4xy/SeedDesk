from dataclasses import dataclass
from .gpu_scene_fixtures import GpuSceneExperiment, GpuSceneStep

@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None

def bind_gpu_scene_experiments(guest, backend):
    return {kind: ExperimentBinding(GpuSceneStep,
        lambda _step, *, deadline, kind=kind: backend.check(kind, deadline=deadline))
        for kind in GpuSceneExperiment}
