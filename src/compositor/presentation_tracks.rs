//! The moments the desktop's transitions started at, and where each stands at
//! the moment a frame is presented.
//!
//! The generation hands a transition over once, as a track of samples
//! (`PresentationTrack`), on a window's transform or on a run of shell art it
//! presents apart. The broker starts the track's clock when it first adopts a
//! state naming it and keeps that moment while later states go on naming it,
//! so a transition handed from one presentation to another — a launch's frame
//! to the window it was waiting for — goes on from where it stood. Every frame
//! then draws each track at the moment that frame reaches the display, at the
//! display's own refresh rate, however long the generation takes to answer.
//!
//! A particle emitter runs on the same clocks: started when a state first
//! names its identity, and simulated afresh for the moment each frame is
//! presented ([`PresentationTracks::particles_at`]).
use super::*;
use crate::desktop_protocol::{Deformation, GpuScene, Particle, PresentationTrack};
use std::borrow::Cow;

/// Inflate a display for a pure bend. Bilinear interpolation stays
/// between its samples. Catmull-Rom has absolute weight sum at most
/// 1.25 per axis, so twice the largest offset covers both axes and
/// overshoot. Keep a further two logical pixels for raster rounding.
pub(super) fn bend_region(deform: &Deformation, output: Rect) -> Rect {
    let units = deform
        .frames
        .iter()
        .flat_map(|frame| &frame.offsets)
        .flatten()
        .map(|v| v.saturating_abs())
        .max()
        .unwrap_or(0);
    let pad = units / (crate::desktop_protocol::SCENE_UNITS_PER_PIXEL / 2) + 3;
    Rect {
        x: output.x.saturating_sub(pad),
        y: output.y.saturating_sub(pad),
        width: output.width.saturating_add(2 * pad),
        height: output.height.saturating_add(2 * pad),
    }
}

/// When each track the adopted desktop names started, on the broker's clock.
#[derive(Debug, Default)]
pub(super) struct PresentationTracks {
    started: BTreeMap<u64, Instant>,
}

impl PresentationTracks {
    /// Starts every track `scene` names that was not running at `now`, and
    /// forgets every one it no longer names.
    pub(super) fn adopt(&mut self, scene: &GpuScene, now: Instant) {
        let named = tracks(scene)
            .map(|track| track.id)
            .chain(scene.particles.iter().map(|emitter| emitter.id))
            .collect::<BTreeSet<_>>();
        self.started.retain(|id, _| named.contains(id));
        for id in named {
            self.started.entry(id).or_insert(now);
        }
    }

    fn elapsed(&self, track: &PresentationTrack, at: Instant) -> u64 {
        self.since(track.id, at)
    }

    fn since(&self, id: u64, at: Instant) -> u64 {
        self.started.get(&id).map_or(0, |started| {
            u64::try_from(at.saturating_duration_since(*started).as_micros()).unwrap_or(u64::MAX)
        })
    }

    /// Whether a track `scene` names still moves at `at`, a bend riding one,
    /// or an emitter it names still has particles to draw: a display showing
    /// the desktop then owes it the next frame.
    pub(super) fn moving(&self, scene: &GpuScene, at: Instant) -> bool {
        tracks(scene).any(|track| !track.finished(self.elapsed(track, at)))
            || bends(scene).any(|(track, deform)| !deform.finished(self.elapsed(track, at)))
            || scene
                .particles
                .iter()
                .any(|emitter| !emitter.finished(self.since(emitter.id, at)))
    }

    /// Whether any visible shell art run in `scene` is faded, scaled, moved, bent, or effected at
    /// `at` (e.g. a title bar opening, closing, or flying after a throw).
    pub(super) fn shell_art_presented(
        &self,
        scene: &GpuScene,
        at: Instant,
        view: Option<(&[crate::desktop_protocol::SolidSceneElement], Rect)>,
    ) -> bool {
        scene.scene_presentations.iter().any(|presentation| {
            let sampled;
            let run = if let Some(track) = &presentation.track {
                sampled = presentation.at(self.elapsed(track, at));
                &sampled
            } else {
                presentation
            };
            if run.stands_as_drawn() {
                return false;
            }
            if let (Some((solids, output)), Some(bend)) = (view, &run.deform) {
                if bend.keeps_input
                    && run.effect.is_none()
                    && run.translation == [0, 0]
                    && run.scale == [1000, 1000]
                    && run.opacity == 1000
                {
                    let region = bend_region(bend, output);
                    let [start, end] = run.solid_elements.map(|v| v as usize);
                    return solids.get(start..end).is_none_or(|elements| {
                        elements.iter().any(|e| e.rectangle.intersects(region))
                    });
                }
            }
            if let Some((solids, output)) = view {
                if run.deform.is_none() && run.effect.is_none() {
                    let [start, end] = run.solid_elements.map(|v| v as usize);
                    let Some(elements) = solids.get(start..end) else {
                        return true;
                    };
                    if elements.is_empty() {
                        return true;
                    }
                    let padded = Rect {
                        x: output.x.saturating_sub(4),
                        y: output.y.saturating_sub(4),
                        width: output.width.saturating_add(8),
                        height: output.height.saturating_add(8),
                    };
                    let reaches_output = |rect: crate::desktop_protocol::SceneRect| {
                        rect.intersects(padded)
                            || transformed_scene_rect_intersects(rect, run, padded)
                    };
                    if elements.iter().any(|e| reaches_output(e.rectangle)) {
                        return true;
                    }
                    if scene.scene_boxes.iter().any(|b| {
                        let before = b.solid_elements_before as usize;
                        before >= start && before <= end && reaches_output(b.value.drawn_extent())
                    }) {
                        return true;
                    }
                    if scene.scene_backdrops.iter().any(|b| {
                        let before = b.solid_elements_before as usize;
                        before >= start && before <= end && reaches_output(b.value.shape.rectangle)
                    }) {
                        return true;
                    }
                    return false;
                }
            }
            true
        })
    }

    /// Every particle `scene`'s emitters have alive at `at`, front to back.
    pub(super) fn particles_at(&self, scene: &GpuScene, at: Instant) -> Vec<Particle> {
        scene
            .particles
            .iter()
            .rev()
            .flat_map(|emitter| emitter.particles_at(self.since(emitter.id, at)))
            .collect()
    }

    /// Only built-in user-enabled desktop particles (such as typing sparks)
    /// alive at `at`, front to back, omitting theme-declared emitters.
    pub(super) fn built_in_particles_at(&self, scene: &GpuScene, at: Instant) -> Vec<Particle> {
        scene
            .particles
            .iter()
            .rev()
            .filter(|emitter| emitter.built_in)
            .flat_map(|emitter| emitter.particles_at(self.since(emitter.id, at)))
            .collect()
    }

    pub(super) fn window_at(
        &self,
        visual: &WindowVisualTransform,
        at: Instant,
    ) -> WindowVisualTransform {
        match &visual.track {
            Some(track) => visual.at(self.elapsed(track, at)),
            None => visual.clone(),
        }
    }

    pub(super) fn windows_at(&self, windows: &mut [WindowSnapshot], at: Instant) {
        for window in windows {
            if let Some(visual) = window
                .visual
                .as_mut()
                .filter(|visual| visual.track.is_some())
            {
                *visual = self.window_at(visual, at);
            }
        }
    }

    pub(super) fn scene_at<'a>(&self, scene: &'a GpuScene, at: Instant) -> Cow<'a, GpuScene> {
        if tracks(scene).next().is_none() {
            return Cow::Borrowed(scene);
        }
        let mut resolved = scene.clone();
        for window in &mut resolved.windows {
            *window = self.window_at(window, at);
        }
        for presentation in resolved
            .scene_presentations
            .iter_mut()
            .chain(&mut resolved.capture_presentations)
        {
            if let Some(track) = &presentation.track {
                *presentation = presentation.at(self.elapsed(track, at));
            }
        }
        Cow::Owned(resolved)
    }
}

fn transformed_scene_rect_intersects(
    rect: crate::desktop_protocol::SceneRect,
    run: &crate::desktop_protocol::ScenePresentation,
    output: Rect,
) -> bool {
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    let factor = [
        f64::from(run.scale[0]) / 1000.0,
        f64::from(run.scale[1]) / 1000.0,
    ];
    let pivot = [f64::from(run.pivot[0]), f64::from(run.pivot[1])];
    let shift = [f64::from(run.translation[0]), f64::from(run.translation[1])];
    let map =
        |axis: usize, value: f64| pivot[axis] + (value - pivot[axis]) * factor[axis] + shift[axis];
    let x0 = map(0, f64::from(rect.x));
    let x1 = map(0, f64::from(rect.x) + f64::from(rect.width));
    let y0 = map(1, f64::from(rect.y));
    let y1 = map(1, f64::from(rect.y) + f64::from(rect.height));
    let left = x0.min(x1);
    let right = x0.max(x1);
    let top = y0.min(y1);
    let bottom = y0.max(y1);
    let out_left = f64::from(output.x) * unit;
    let out_right = f64::from(output.right()) * unit;
    let out_top = f64::from(output.y) * unit;
    let out_bottom = f64::from(output.bottom()) * unit;
    right > out_left && left < out_right && bottom > out_top && top < out_bottom
}

fn bends(scene: &GpuScene) -> impl Iterator<Item = (&PresentationTrack, &Deformation)> {
    scene
        .windows
        .iter()
        .filter_map(|window| Some((window.track.as_ref()?, window.deform.as_ref()?)))
        .chain(
            scene
                .scene_presentations
                .iter()
                .chain(&scene.capture_presentations)
                .filter_map(|run| Some((run.track.as_ref()?, run.deform.as_ref()?))),
        )
}

fn tracks(scene: &GpuScene) -> impl Iterator<Item = &PresentationTrack> {
    scene
        .windows
        .iter()
        .filter_map(|window| window.track.as_ref())
        .chain(
            scene
                .scene_presentations
                .iter()
                .chain(&scene.capture_presentations)
                .filter_map(|presentation| presentation.track.as_ref()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{PresentationSample, ScenePresentation};

    fn track(id: u64) -> PresentationTrack {
        PresentationTrack {
            id,
            step_micros: 10_000,
            samples: [0, 500, 1000]
                .map(|opacity| PresentationSample {
                    opacity,
                    scale: [1000, 1000],
                    translation: [0, 0],
                    progress: 0,
                })
                .to_vec(),
        }
    }

    fn scene(window: Option<u64>, run: Option<u64>) -> GpuScene {
        let mut scene = GpuScene::default();
        if let Some(id) = window {
            let mut transform = crate::generation_primitives::builders::window_transform(9);
            transform.opacity = 0;
            transform.track = Some(track(id));
            scene.windows.push(transform);
        }
        if let Some(id) = run {
            scene.scene_presentations.push(ScenePresentation {
                solid_elements: [0, 1],
                opacity: 0,
                scale: [1000, 1000],
                pivot: [0, 0],
                translation: [0, 0],
                effect: None,
                track: Some(track(id)),
                deform: None,
            });
        }
        scene
    }

    /// A track starts when a state first names it and keeps that moment
    /// while states go on naming it — a window taking over its frame's track
    /// included — and is forgotten once one does not.
    #[test]
    fn a_track_runs_from_the_state_that_first_named_it() {
        let start = crate::clock::behaviour();
        let at = |micros: u64| start + Duration::from_micros(micros);
        let mut tracks = PresentationTracks::default();
        tracks.adopt(&scene(None, Some(1)), at(0));
        assert!(tracks.moving(&scene(None, Some(1)), at(19_999)));
        assert!(!tracks.moving(&scene(None, Some(1)), at(20_000)));
        // The window that replaced the run goes on along its track.
        let handed = scene(Some(1), None);
        tracks.adopt(&handed, at(5_000));
        let resolved = tracks.scene_at(&handed, at(5_000));
        assert_eq!(resolved.windows[0].opacity, 250);
        assert_eq!(resolved.windows[0].track, None);
        assert_eq!(
            tracks.window_at(&handed.windows[0], at(15_000)).opacity,
            750
        );
        tracks.adopt(&GpuScene::default(), at(6_000));
        tracks.adopt(&handed, at(30_000));
        assert_eq!(tracks.window_at(&handed.windows[0], at(30_000)).opacity, 0);
        let standing = GpuScene::default();
        assert!(matches!(
            tracks.scene_at(&standing, at(0)),
            Cow::Borrowed(_)
        ));
        assert!(!tracks.moving(&standing, at(0)));
    }

    /// Guards that animated or displaced shell art (like a thrown window's title bar) prevents
    /// delegating the display to the render daemon, which draws art only at its composed position.
    #[test]
    fn shell_art_on_its_way_is_presented_until_its_track_arrives() {
        let start = crate::clock::behaviour();
        let at = |micros: u64| start + Duration::from_micros(micros);
        let mut tracks = PresentationTracks::default();
        let fading = scene(None, Some(1));
        tracks.adopt(&fading, at(0));
        assert!(tracks.shell_art_presented(&fading, at(0), None));
        assert!(tracks.shell_art_presented(&fading, at(15_000), None));
        assert!(!tracks.shell_art_presented(&fading, at(20_000), None));
        // Flying: unfaded, but carried away from where it was composed.
        let mut flying = scene(None, Some(2));
        let run = &mut flying.scene_presentations[0];
        run.opacity = 1000;
        run.track = None;
        run.translation = [40, -12];
        assert!(tracks.shell_art_presented(&flying, at(0), None));
        // A window's own presentation is not shell art, and nothing at all
        // stands apart on a desktop at rest.
        assert!(!tracks.shell_art_presented(&scene(Some(3), None), at(0), None));
        assert!(!tracks.shell_art_presented(&GpuScene::default(), at(0), None));
    }

    #[test]
    fn an_emitter_owes_frames_while_its_particles_live() {
        let start = crate::clock::behaviour();
        let at = |micros: u64| start + Duration::from_micros(micros);
        let emitter = crate::desktop_protocol::ParticleEmitter {
            id: 3,
            seed: 1,
            layer: Default::default(),
            sprite: crate::desktop_protocol::ParticleSprite::Dot,
            spawn: crate::desktop_protocol::ParticleSpawn::Point { at: [0, 0] },
            carrier: None,
            delay_micros: 0,
            burst: 5,
            interval_micros: 0,
            emit_micros: 0,
            looping: false,
            life_micros: [100_000, 100_000],
            speed: [0, 0],
            direction: 0,
            spread: 0,
            outward: false,
            gravity: [0, 0],
            drag: 0,
            turbulence: 0,
            turbulence_millihertz: 0,
            target: None,
            size: [4096, 4096],
            size_spread: 0,
            stretch_ms: 0,
            spin: [0, 0],
            align: false,
            flutter_millihertz: 0,
            colours: vec![[255; 4]],
            colouring: Default::default(),
            fade: [0, 0],
            glow: 0,
            built_in: false,
        };
        let scene = GpuScene {
            particles: vec![emitter.clone()],
            ..GpuScene::default()
        };
        let mut tracks = PresentationTracks::default();
        tracks.adopt(&scene, at(1_000));
        assert_eq!(tracks.particles_at(&scene, at(50_000)).len(), 5);
        assert!(tracks.moving(&scene, at(100_999)));
        assert!(!tracks.moving(&scene, at(101_000)));
        assert!(tracks.particles_at(&scene, at(101_000)).is_empty());
        // Named again it keeps its clock; forgotten, it starts over.
        tracks.adopt(&scene, at(60_000));
        assert!(!tracks.moving(&scene, at(101_000)));
        tracks.adopt(&GpuScene::default(), at(120_000));
        tracks.adopt(&scene, at(130_000));
        assert!(tracks.moving(&scene, at(131_000)));

        // Built-in particle filtering omits theme-declared emitters while
        // keeping built-in ones (such as typing sparks).
        let built_in = crate::desktop_protocol::ParticleEmitter {
            id: 4,
            built_in: true,
            ..emitter.clone()
        };
        let mixed = GpuScene {
            particles: vec![emitter, built_in],
            ..GpuScene::default()
        };
        tracks.adopt(&GpuScene::default(), at(190_000));
        tracks.adopt(&mixed, at(200_000));
        assert_eq!(tracks.particles_at(&mixed, at(250_000)).len(), 10);
        assert_eq!(tracks.built_in_particles_at(&mixed, at(250_000)).len(), 5);
    }
}
