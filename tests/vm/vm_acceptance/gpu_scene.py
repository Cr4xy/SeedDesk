"""Static pixel checks on real GLES scanout; timing is never an assertion."""
from .gpu_scene_fixtures import GpuSceneExperiment, GpuSceneStep

def gpu_scene_phase(context):
    context.fixtures.prepare(deadline=context.deadline(90))
    for check in (GpuSceneExperiment.ATLAS, GpuSceneExperiment.WINDOW,
                  GpuSceneExperiment.MAGNIFICATION):
        context.experiments.run(check, GpuSceneStep(), deadline=context.deadline(180))
