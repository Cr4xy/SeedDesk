//! Explicit, test-owned production GLES composition without a display device.
//!
//! Submit and complete are separate operations. Neither dispatches a loop turn
//! nor advances behaviour time. Only completion waits for renderer work, reads
//! the actual target, and publishes client presentation. Targets, shell textures,
//! raster imports and damage history survive between frames.

use super::background_daemon::BackgroundDaemon;
use super::*;
use crate::compositor::hardware_outputs::{
    drawn_only_by_broker, refitted_reason, render_daemon_frame_request, window_drawn_only_by_broker,
};
use crate::compositor::rendering::daemon_background::{stands_behind, BackgroundFrame};
use crate::desktop_observation::{
    ObservedComposition, ObservedFrameCompletionKind, ObservedInputWatermark,
};
use smithay::backend::{egl::EGLDevice, renderer::sync::SyncPoint};

const TARGETS: usize = 3;

/// One exact committed buffer, not a claim that a client consumed input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct SurfaceCommit {
    pub(in crate::compositor) surface: WlSurface,
    pub(in crate::compositor) commit: CommitCounter,
}

/// The composition and physical output configuration sampled at submission.
/// `sequence` is session-local and never reused, including across outputs.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct SoftwareFrameIdentity {
    pub(in crate::compositor) renderer: Uuid,
    pub(in crate::compositor) output_instance: Output,
    pub(in crate::compositor) output: String,
    pub(in crate::compositor) output_incarnation: u64,
    pub(in crate::compositor) output_submission: u64,
    pub(in crate::compositor) rendered_pointer: crate::model::Point,
    pub(in crate::compositor) broker_pointer: crate::model::Point,
    pub(in crate::compositor) generation_motion_pending: bool,
    pub(in crate::compositor) consumed_input: Option<ObservedInputWatermark>,
    pub(in crate::compositor) sequence: u64,
    pub(in crate::compositor) state_revision: u64,
    pub(in crate::compositor) scene_revision: u64,
    pub(in crate::compositor) rectangle: Rect,
    pub(in crate::compositor) scale_percent: u32,
    pub(in crate::compositor) orientation: DisplayOrientation,
    pub(in crate::compositor) mirror_of: Option<String>,
    pub(in crate::compositor) width: u32,
    pub(in crate::compositor) height: u32,
}

/// A completed native-size output image, top-down RGBA, including its scanout
/// transform and fitted mirror letterboxes. Captures use their ordinary upright
/// source grids through the broker's production capture methods.
#[derive(Clone, Debug)]
pub(in crate::compositor) struct SoftwareFrame {
    pub(in crate::compositor) identity: SoftwareFrameIdentity,
    pub(in crate::compositor) buffer_age: usize,
    pub(in crate::compositor) damage: Vec<SmithayRectangle<i32, Physical>>,
    pub(in crate::compositor) surfaces: Vec<SurfaceCommit>,
    pub(in crate::compositor) pixels: Vec<u8>,
}

impl SoftwareFrame {
    pub(in crate::compositor) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(x < self.identity.width && y < self.identity.height);
        let index = ((y * self.identity.width + x) * 4) as usize;
        self.pixels[index..index + 4]
            .try_into()
            .expect("one RGBA pixel")
    }
}

/// Only the session that submitted this token may complete it. There is at most
/// one outstanding renderer operation, so a held submission cannot be overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct SubmittedSoftwareFrame {
    renderer: Uuid,
    sequence: u64,
}

pub(super) struct CanonicalSoftwareFrame {
    pub(super) state_revision: u64,
    pub(super) scene_revision: u64,
    pub(super) target: Option<crate::desktop_protocol::PhysicalOutputTarget>,
    pub(super) grid: scene::OutputGrid,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<u8>,
}

enum SoftwareDraw {
    Submitted(SubmittedSoftwareFrame),
    Canonical(CanonicalSoftwareFrame),
}

struct PendingFrame {
    token: SubmittedSoftwareFrame,
    output: u32,
    target: GlesTexture,
    sync: SyncPoint,
    submission: FrameSubmission,
    frame: SoftwareFrame,
}

struct Target {
    texture: GlesTexture,
    last_frame: Option<u64>,
}

struct RetainedOutput {
    output: Output,
    incarnation: u64,
    targets: Vec<Target>,
    tracker: OutputDamageTracker,
    size: (i32, i32),
    scale_percent: u32,
    transform: Transform,
    frames: u64,
    completed: Option<SoftwareFrameIdentity>,
}

impl RetainedOutput {
    fn new(renderer: &mut GlesRenderer, surface: &SurfaceRuntime) -> Result<Self> {
        let mode = surface.mode.size();
        let size = (i32::from(mode.0), i32::from(mode.1));
        let scale_percent = surface.grid().scale_percent;
        let transform = surface.orientation.transform();
        let targets = (0..TARGETS)
            .map(|_| {
                renderer
                    .create_buffer(SUPPORTED_CAPTURE_FORMAT, size.into())
                    .map(|texture| Target {
                        texture,
                        last_frame: None,
                    })
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Self {
            output: surface.output.clone(),
            incarnation: surface.frame_observation.observe().incarnation,
            targets,
            tracker: OutputDamageTracker::new(size, f64::from(scale_percent) / 100.0, transform),
            size,
            scale_percent,
            transform,
            frames: 0,
            completed: None,
        })
    }

    fn matches(&self, surface: &SurfaceRuntime) -> bool {
        let mode = surface.mode.size();
        self.output == surface.output
            && self.incarnation == surface.frame_observation.observe().incarnation
            && self.size == (i32::from(mode.0), i32::from(mode.1))
            && self.scale_percent == surface.grid().scale_percent
            && self.transform == surface.orientation.transform()
    }
}

pub(in crate::compositor) struct SoftwareRendering {
    // Drop retained GL resources before their renderer.
    outputs: BTreeMap<u32, RetainedOutput>,
    pending: Option<PendingFrame>,
    pub(in crate::compositor) raster_textures: RasterTextureCache,
    pub(in crate::compositor) renderer: GlesRenderer,
    backend: String,
    pub(in crate::compositor) force_direct_shell: bool,
    /// Compose frames without the pointer, as footage recorded with the
    /// pointer hidden is; where it is still moves and is reported.
    hide_pointer: bool,
    /// A daemon drawing the desktop's background behind the broker's frames.
    pub(in crate::compositor) background_daemon: Option<BackgroundDaemon>,
    instance: Uuid,
    sequence: u64,
}

impl SoftwareRendering {
    pub(in crate::compositor) fn new() -> Result<Self> {
        let _guard =
            seeddesk_test_seal::hang_guard::StallGuard::start("software rendering", HANG_GUARD);
        ensure!(
            !Path::new("/dev/dri").exists(),
            "the rendering seal must withhold DRM devices"
        );
        let device = EGLDevice::enumerate().context("enumerate test-owned software EGL")?
            .find(EGLDevice::is_software)
            .context("Mesa exposes no EGL_MESA_device_software device; install libegl-mesa0 and libgl1-mesa-dri")?;
        // SAFETY: Smithay alone creates and owns this display. The selected
        // EGL device explicitly renders in client memory and has no DRM node.
        let display = unsafe { EGLDisplay::new(device) }.context("open software EGL display")?;
        let context = EGLContext::new(&display).context("create software EGL context")?;
        // SAFETY: the new context has no other owner or active renderer.
        let mut renderer = unsafe { GlesRenderer::new(context) }
            .context("create production software GLES renderer")?;
        let backend = renderer
            .with_context(|gl| {
                // SAFETY: Smithay made this live GL context current. GL owns the
                // terminated renderer string for the lifetime of the context.
                let value =
                    unsafe { gl.GetString(smithay::backend::renderer::gles::ffi::RENDERER) };
                (!value.is_null()).then(|| {
                    unsafe { CStr::from_ptr(value.cast()) }
                        .to_string_lossy()
                        .into_owned()
                })
            })?
            .context("software GL returned no renderer identity")?;
        ensure!(
            backend.contains("llvmpipe") || backend.contains("softpipe"),
            "the test requires Mesa's software renderer, got {backend:?}"
        );
        let mut raster_textures = RasterTextureCache::default();
        raster_textures.prepare_source_management(&mut renderer, &GpuScene::default())?;
        Ok(Self {
            outputs: BTreeMap::new(),
            pending: None,
            raster_textures,
            renderer,
            backend,
            force_direct_shell: false,
            hide_pointer: false,
            background_daemon: None,
            instance: Uuid::new_v4(),
            sequence: 0,
        })
    }
}

fn committed_surface(
    surface: &WlSurface,
    states: &compositor::SurfaceData,
) -> Option<SurfaceCommit> {
    let renderer = states
        .data_map
        .get::<RendererSurfaceStateUserData>()?
        .lock()
        .unwrap();
    renderer.buffer()?;
    Some(SurfaceCommit {
        surface: surface.clone(),
        commit: renderer.current_commit(),
    })
}

fn surface_commit(surface: &WlSurface) -> Option<SurfaceCommit> {
    compositor::with_states(surface, |states| committed_surface(surface, states))
}

impl HeadlessSession {
    /// Select actual software rendering. Marker capture and software rendering
    /// are mutually exclusive. From now on only `complete_render` supplies frame
    /// callbacks, so no loop turn can impersonate a completed image.
    pub(in crate::compositor) fn enable_software_rendering(&mut self) {
        assert!(
            !self.runtime.virtual_capture_enabled(),
            "marker capture cannot accompany rendering"
        );
        assert!(
            self.runtime.software_rendering.is_none(),
            "software rendering is already enabled"
        );
        self.runtime.software_rendering =
            Some(SoftwareRendering::new().expect("initialize software rendering"));
        self.runtime
            .prepare_source_management()
            .expect("prepare virtual output source-aware paths");
        self.runtime.require_source_management();
    }

    pub(in crate::compositor) fn software_backend(&self) -> &str {
        &self
            .runtime
            .software_rendering
            .as_ref()
            .expect("enable software rendering first")
            .backend
    }

    /// Samples the root surface's actual buffer commit after the client has
    /// supplied its own consumption/paint receipt. Mapping or roundtrip alone
    /// must not be used as an application-consumption assertion.
    pub(in crate::compositor) fn window_buffer_commit(&self, window: u64) -> Option<SurfaceCommit> {
        surface_commit(
            &self
                .runtime
                .wayland
                .capture_window_snapshot(window)?
                .surface,
        )
    }

    pub(in crate::compositor) fn completed_render(
        &self,
        output: &str,
    ) -> Option<&SoftwareFrameIdentity> {
        let (key, surface) = self
            .runtime
            .virtual_outputs
            .iter()
            .find(|(_, surface)| surface.output.name() == output)?;
        self.runtime
            .software_rendering
            .as_ref()?
            .outputs
            .get(key)?
            .completed
            .as_ref()
            .filter(|frame| {
                frame.output_incarnation == surface.frame_observation.observe().incarnation
            })
    }

    /// Submits exactly the current broker composition. Client commits must have
    /// been consumed before this call. Later loop turns cannot alter this frame.
    pub(in crate::compositor) fn submit_render(&mut self, output: &str) -> SubmittedSoftwareFrame {
        self.submit_render_with_age(output, None)
    }

    // An incorrect age is exposed only to this module's regression tests.
    pub(super) fn submit_render_with_age(
        &mut self,
        output: &str,
        age_override: Option<usize>,
    ) -> SubmittedSoftwareFrame {
        self.try_submit_render(output, age_override)
            .unwrap_or_else(|error| panic!("submit software frame: {error:#}"))
    }

    pub(super) fn try_submit_render(
        &mut self,
        output: &str,
        age_override: Option<usize>,
    ) -> Result<SubmittedSoftwareFrame> {
        match self.try_draw_output(output, age_override, false)? {
            SoftwareDraw::Submitted(token) => Ok(token),
            SoftwareDraw::Canonical(_) => unreachable!("requested a physical submission"),
        }
    }

    /// Read the actual normal scene after fitting/theme, before physical color.
    /// This isolated target creates no frame token, completion or client release
    /// and never changes the public capture scene or its privacy decisions.
    pub(super) fn canonical_output_pixels(&mut self, output: &str) -> CanonicalSoftwareFrame {
        match self
            .try_draw_output(output, None, true)
            .expect("draw the canonical output reference")
        {
            SoftwareDraw::Canonical(frame) => frame,
            SoftwareDraw::Submitted(_) => unreachable!("requested an isolated canonical reference"),
        }
    }

    fn try_draw_output(
        &mut self,
        output: &str,
        age_override: Option<usize>,
        canonical_reference: bool,
    ) -> Result<SoftwareDraw> {
        let _guard =
            seeddesk_test_seal::hang_guard::StallGuard::start("software rendering", HANG_GUARD);
        let runtime = &mut self.runtime;
        ensure!(
            runtime.session.is_active()
                && !runtime.input_suspended
                && runtime.render_submission.may_submit(&runtime.model),
            "the session cannot submit frames"
        );
        ensure!(
            runtime.wayland.desktop_power.display_power
                != crate::desktop_protocol::DisplayPower::Off
                && !runtime.rendering_blocked_by_lock(),
            "the display is powered off"
        );
        // Told of the desktop whatever this frame shows, so that a recording's
        // daemon never falls behind it.
        let recorded_background = match runtime
            .software_rendering
            .as_mut()
            .and_then(|renderer| renderer.background_daemon.as_mut())
        {
            Some(daemon) if daemon.recorded => daemon.follow(
                &mut runtime.wayland,
                &runtime.user_applications.listing,
                runtime.repository_listing.watched(),
                &runtime.application_session.home,
            )?,
            _ => false,
        };
        let pointer = runtime.model.pointer();
        let hide_pointer = runtime
            .software_rendering
            .as_ref()
            .is_some_and(|renderer| renderer.hide_pointer);
        // A software frame is presented when it is read back, which a test
        // does on the clock it reads now.
        let presented_at = crate::clock::behaviour();
        // Only the display holding the pointer plays its swing, as a live
        // display does.
        if runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == output)
            .is_some_and(|surface| {
                crate::compositor::hardware_outputs::holds_pointer(surface, pointer)
            })
        {
            runtime.advance_cursor_swing(presented_at);
        }
        runtime.advance_cursor_companion(presented_at);
        let display = runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == output)
            .map(|surface| surface.rectangle);
        let mut windows = runtime.wayland.window_snapshots_on(display);
        let private = crate::compositor::windows::PrivateShown::of(
            &windows,
            display,
            runtime.wayland.active_theme_is_repository(),
        );
        let suppress_effects = private.on_display
            || runtime.effects_disabled
            || runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive;
        // The pointer as this display draws it live, swung and with its
        // companion, and where its drawing hangs from: the pointer, or on a
        // display the companion strayed onto, the companion alone.
        let displayed = runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == output)
            .map(SurfaceRuntime::grid)
            .map(|grid| runtime.wayland.display_cursor(pointer, grid));
        let cursor_at = displayed.as_ref().map_or(pointer, |displayed| displayed.at);
        let live_cursor = displayed
            .as_ref()
            .and_then(|displayed| displayed.live.clone());
        let companion = displayed
            .as_ref()
            .map(|displayed| std::sync::Arc::clone(&displayed.companion))
            .unwrap_or_default();
        runtime
            .wayland
            .presentation_tracks
            .windows_at(&mut windows, presented_at);
        let gpu_scene = runtime
            .wayland
            .presentation_tracks
            .scene_at(&runtime.wayland.desktop_appearance.gpu_scene, presented_at);
        let hard_suppress_particles = runtime.effects_disabled
            || runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
            || runtime.wayland.desktop_appearance.lock_screen
            || runtime.wayland.desktop_appearance.credential_prompt;
        let mut particles = if hard_suppress_particles {
            Vec::new()
        } else if suppress_effects {
            runtime
                .wayland
                .presentation_tracks
                .built_in_particles_at(&runtime.wayland.desktop_appearance.gpu_scene, presented_at)
        } else {
            runtime
                .wayland
                .presentation_tracks
                .particles_at(&runtime.wayland.desktop_appearance.gpu_scene, presented_at)
        };
        crate::compositor::cursor_fun::add_particles(
            &runtime.wayland,
            runtime.effects_disabled,
            runtime.model.pointer(),
            presented_at,
            &mut particles,
        );
        let inlays = runtime.wayland.inlay_snapshots();
        let cursor = runtime
            .wayland
            .client_cursor_surface_to_draw_at(pointer)
            .filter(|_| !hide_pointer);
        let icon = runtime.wayland.client_dnd_icon_snapshot_at(pointer);
        let held = runtime
            .wayland
            .desktop_appearance
            .held_desktop_frame
            .filter(|request| request.presented)
            .and_then(|request| {
                runtime
                    .held_desktop
                    .as_ref()
                    .filter(|held| held.frame == request.frame)
            });
        let renderer = runtime
            .software_rendering
            .as_mut()
            .context("enable software rendering first")?;
        ensure!(
            renderer.pending.is_none(),
            "complete the outstanding software frame before submitting another"
        );
        let (&key, surface) = runtime
            .virtual_outputs
            .iter_mut()
            .find(|(_, surface)| surface.output.name() == output)
            .context("the requested virtual output does not exist")?;
        let grid = surface.grid();
        let broker_notice = runtime.desktop_recovery_state.notice_for_grid(
            grid,
            runtime.wayland.desktop_error.is_some(),
            runtime.wayland.desktop_appearance.lock_screen
                || runtime.wayland.desktop_power.lock_required,
        );
        let _color_scope = renderer.raster_textures.managed.enter(&renderer.renderer)?;
        let asked = match (&mut renderer.background_daemon, display) {
            (Some(daemon), _) if daemon.recorded => {
                (recorded_background && !suppress_effects && held.is_none()).then_some(daemon)
            }
            (Some(daemon), Some(display))
                if !suppress_effects
                    && held.is_none()
                    && windows
                        .iter()
                        .find_map(|window| window_drawn_only_by_broker(window, display))
                        .or_else(|| {
                            drawn_only_by_broker(
                                &[],
                                &[],
                                true,
                                &runtime.wayland.desktop_appearance.gpu_scene,
                                &runtime.wayland.presentation_tracks,
                                presented_at,
                                Some((&runtime.wayland.desktop_scene, display)),
                                &|_, _| false,
                            )
                        })
                        .or_else(|| refitted_reason(surface))
                        .is_some_and(stands_behind) =>
            {
                Some(daemon)
            }
            _ => None,
        };
        let asked = match asked {
            Some(daemon) => {
                let output_id = daemon.output(key);
                daemon
                    .prepare_output(output_id, surface)?
                    .then_some((daemon, output_id))
            }
            None => None,
        };
        let daemon_background = if let Some((daemon, output_id)) = asked {
            surface.daemon_background.ask();
            let request = BackgroundDaemon::request(render_daemon_frame_request(
                &runtime.wayland,
                &windows,
                pointer,
                runtime.effects_disabled,
                output_id,
                0,
            ));
            let size = (grid.device_width as u32, grid.device_height as u32);
            let outcome = daemon.host.submit_frame(request)?;
            let picture = BackgroundFrame::of(outcome, size).and_then(|frame| {
                surface
                    .daemon_background
                    .show(&mut renderer.renderer, &daemon.host, frame)
            });
            ensure!(
                picture.is_some() || !daemon.recorded,
                "the render daemon drew no background for this frame"
            );
            picture
        } else {
            surface.daemon_background.forget();
            None
        };
        let mut elements = frame_elements(
            &mut renderer.renderer,
            &mut renderer.raster_textures,
            grid,
            FrameComposition {
                gpu_scene: &gpu_scene,
                public_capture: false,
                background_rgba: runtime.wayland.desktop_appearance.background_rgba,
                pointer: cursor_at,
                cursor: if hide_pointer {
                    &[]
                } else {
                    crate::compositor::cursor_swing::shown(
                        &runtime.wayland.desktop_appearance.cursor,
                        live_cursor.as_ref(),
                    )
                },
                client_cursor_surface: cursor.as_ref(),
                companion: if hide_pointer { &[] } else { &companion },
                client_dnd_icon: icon.as_ref(),
                cursor_art: &mut surface.cursor_art,
                cursor_plane: &mut surface.cursor_plane,
                cursor_lut: None,
                foreground_art: &mut surface.foreground_art,
                foreground: &runtime.wayland.desktop_appearance.foreground,
                foreground_revision: runtime.wayland.desktop_foreground_revision,
                overlay_art: &mut surface.overlay_art,
                decorative_overlay: &runtime.wayland.desktop_appearance.decorative_overlay,
                overlay_revision: runtime.wayland.desktop_overlay_revision,
                broker_notice,
                scene: &runtime.wayland.desktop_scene,
                scene_rasters: &runtime.wayland.desktop_scene_rasters,
                scene_revision: runtime.wayland.desktop_scene_revision,
                scene_plane: runtime.wayland.desktop_appearance.scene_plane,
                scene_art: &mut surface.scene_art,
                inlays: &inlays,
                background: &runtime.wayland.desktop_background,
                background_rasters: &runtime.wayland.desktop_background_rasters,
                background_revision: runtime.wayland.desktop_background_revision,
                background_art: &mut surface.background_art,
                background_layer: (!suppress_effects).then(|| {
                    (
                        &mut surface.background_layer,
                        crate::clock::drawing_monotonic(),
                    )
                }),
                daemon_background,
                windows: &windows,
                held_desktop: held.map(|held| HeldFrameComposition {
                    rasters: &held.rasters,
                    revision: held.revision,
                }),
                particles: &particles,
            },
        );
        ensure!(
            surface.scene_art.retained_texture_ready()
                && surface.background_art.retained_texture_ready()
                && surface.foreground_art.retained_texture_ready()
                && surface.overlay_art.retained_texture_ready(),
            "software rendering did not prepare the production retained shell textures"
        );
        if renderer.force_direct_shell {
            for element in &mut elements {
                if let SeedDeskRenderElement::Art(art) = element {
                    art.forgo_retained_texture();
                }
            }
        }
        let magnifier = Magnifier::new(runtime.wayland.desktop_appearance.zoom_percent, pointer)
            .with_anchor(runtime.wayland.desktop_appearance.zoom_anchor);
        let unmagnified = rendering::unmagnified_element(
            &mut renderer.renderer,
            &mut renderer.raster_textures,
            &mut surface.unmagnified_art,
            &runtime.wayland.desktop_appearance.unmagnified,
            runtime.wayland.desktop_unmagnified_revision,
            grid,
            magnifier,
        );
        let effect = runtime.wayland.desktop_appearance.gpu_scene.effect.as_ref();
        let effect_active =
            unmagnified.is_none() && !suppress_effects && surface.effect_watchdog.enabled(effect);
        surface.effect_watchdog.sampling = effect_active;
        let elements = fit_output_elements(
            surface,
            unmagnified,
            elements,
            grid,
            runtime.wayland.desktop_appearance.background_rgba,
            magnifier,
        );
        let (effect_grid, effect_pointer) = effect_grid(surface, grid, pointer);
        let effect_pointer =
            crate::compositor::hardware_outputs::withheld_pointer(effect_pointer, private);
        let (elements, effect_states) = apply_output_effect(
            &mut renderer.renderer,
            &renderer.raster_textures.gpu,
            effect_grid,
            elements,
            effect.filter(|_| effect_active),
            effect_pointer,
            if surface.mirror_of.is_some() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                rendering::managed::shell_rgba(runtime.wayland.desktop_appearance.background_rgba)
            },
        )?;
        if canonical_reference {
            let mode = surface.mode.size();
            let size: SmithaySize<i32, BufferCoord> = (i32::from(mode.0), i32::from(mode.1)).into();
            let mut target = rendering::managed::allocate(
                &mut renderer.renderer,
                size,
                rendering::linear::WorkingRole::Scene,
            )?;
            let mut framebuffer = renderer.renderer.bind(target.native_mut())?;
            let clear = if surface.mirror_of.is_some() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                rendering::managed::shell_rgba(runtime.wayland.desktop_appearance.background_rgba)
            };
            OutputDamageTracker::new(
                (size.w, size.h),
                f64::from(grid.scale_percent) / 100.0,
                surface.orientation.transform(),
            )
            .render_output(
                &mut renderer.renderer,
                &mut framebuffer,
                0,
                &elements,
                clear,
            )?;
            drop(framebuffer);
            let mut target = rendering::managed::encode_public(&mut renderer.renderer, target)?;
            let framebuffer = renderer.renderer.bind(target.native_mut())?;
            let mapping = renderer.renderer.copy_framebuffer(
                &framebuffer,
                SmithayRectangle::from_size(size),
                SUPPORTED_CAPTURE_FORMAT,
            )?;
            let pixels = renderer.renderer.map_texture(&mapping)?.to_vec();
            return Ok(SoftwareDraw::Canonical(CanonicalSoftwareFrame {
                state_revision: runtime.wayland.state_revision,
                scene_revision: runtime.wayland.desktop_scene_revision,
                target: surface.inventory_entry().physical_target(),
                grid: effect_grid,
                width: size.w as u32,
                height: size.h as u32,
                pixels,
            }));
        }
        let inventory = surface.inventory_entry();
        if surface.sdr_baseline_owned {
            surface.output_color.ensure_current(&inventory);
        } else {
            surface.output_color.unavailable(
                crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown,
            );
        }
        if rendering::managed::active() {
            ensure!(
                surface.output_color.managed_frame_ready(),
                "selected managed physical pipeline unavailable"
            );
        }
        let colored = apply_output_color(
            &mut renderer.renderer,
            surface.output_color.prepared.as_ref(),
            effect_grid,
            elements,
            if surface.mirror_of.is_some() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                rendering::managed::shell_rgba(runtime.wayland.desktop_appearance.background_rgba)
            },
        );
        let (elements, color_states) = match colored {
            Ok(result) => result,
            Err(error) => {
                surface.output_color.application_failed();
                return Err(error);
            }
        };

        if !renderer
            .outputs
            .get(&key)
            .is_some_and(|output| output.matches(surface))
        {
            renderer
                .outputs
                .insert(key, RetainedOutput::new(&mut renderer.renderer, surface)?);
        }
        let retained = renderer
            .outputs
            .get_mut(&key)
            .expect("retained output just ensured");
        let slot = retained.frames as usize % TARGETS;
        let frame_number = retained.frames + 1;
        let target = &mut retained.targets[slot];
        let age = target
            .last_frame
            .map_or(0, |last| (frame_number - last) as usize);
        let mut framebuffer = renderer.renderer.bind(&mut target.texture)?;
        let clear = if surface.mirror_of.is_some() {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            rendering::managed::shell_rgba(runtime.wayland.desktop_appearance.background_rgba)
        };
        let result = retained.tracker.render_output(
            &mut renderer.renderer,
            &mut framebuffer,
            age_override.unwrap_or(age),
            &elements,
            clear,
        );
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                surface.output_color.application_failed();
                return Err(error.into());
            }
        };
        surface.output_color.application_ready();
        let mut presentation_states = result.states.clone();
        for source in effect_states.into_iter().chain(color_states) {
            presentation_states.states.extend(source.states);
        }
        let mut surfaces = Vec::new();
        let trees = windows
            .iter()
            .flat_map(|window| {
                std::iter::once(&window.surface)
                    .chain(window.popups.iter().map(|popup| &popup.surface))
            })
            .chain(inlays.iter().map(|inlay| &inlay.surface))
            .chain(cursor.iter().map(|cursor| &cursor.surface))
            .chain(icon.iter().map(|icon| &icon.surface));
        for tree in trees {
            with_surfaces_surface_tree(tree, |surface, states| {
                if presentation_states.element_was_presented(surface) {
                    if let Some(commit) = committed_surface(surface, states) {
                        surfaces.push(commit);
                    }
                }
            });
        }
        let mut submission = collect_output_presentation(
            &surface.output,
            &windows,
            &inlays,
            cursor.as_ref(),
            icon.as_ref(),
            &presentation_states,
        );
        submission.output_color = surface.output_color.submission();
        submission.color_state_revision = runtime.wayland.state_revision;
        submission.source_domain = renderer.raster_textures.managed.domain();
        let sync = result.sync.clone();
        let damage = result.damage.cloned().unwrap_or_default();
        drop(framebuffer);
        retained.frames = frame_number;
        target.last_frame = Some(frame_number);
        renderer.sequence += 1;
        let token = SubmittedSoftwareFrame {
            renderer: renderer.instance,
            sequence: renderer.sequence,
        };
        let composition = ObservedComposition {
            state_revision: runtime.wayland.state_revision,
            scene_revision: runtime.wayland.desktop_scene_revision,
            pointer,
            dispatched_pointer: runtime.wayland.pointer_positions.input,
            generation_motion_pending: runtime.desktop_motion_owed,
            consumed_input: runtime.input_consumption.watermark(),
        };
        let observation = surface.frame_observation.begin(composition);
        let (output_incarnation, output_submission) = observation.identity();
        submission.observation = Some(observation);
        let frame = SoftwareFrame {
            identity: SoftwareFrameIdentity {
                renderer: renderer.instance,
                output_instance: surface.output.clone(),
                output: output.to_owned(),
                output_incarnation,
                output_submission,
                rendered_pointer: pointer,
                broker_pointer: composition.dispatched_pointer,
                generation_motion_pending: composition.generation_motion_pending,
                consumed_input: composition.consumed_input,
                sequence: token.sequence,
                state_revision: composition.state_revision,
                scene_revision: composition.scene_revision,
                rectangle: surface.rectangle,
                scale_percent: surface.scale_percent,
                orientation: surface.orientation,
                mirror_of: surface.mirror_of.clone(),
                width: retained.size.0 as u32,
                height: retained.size.1 as u32,
            },
            buffer_age: age,
            damage,
            surfaces,
            pixels: Vec::new(),
        };
        renderer.pending = Some(PendingFrame {
            token,
            output: key,
            target: target.texture.clone(),
            sync,
            submission,
            frame,
        });
        if runtime.wayland.desktop_appearance.lock_screen {
            surface.pending_lock_frame = false;
        }
        let model_index = surface.model_index;
        runtime.model.frame_submitted(model_index);
        if runtime.wayland.desktop_appearance.lock_screen {
            runtime.clear_lock_frame_grace_if_satisfied();
        }
        Ok(SoftwareDraw::Submitted(token))
    }

    /// Waits for the exact submission, reads its real pixels, then releases
    /// presentation feedback and frame callbacks. Reusing a token is an error.
    pub(in crate::compositor) fn complete_render(
        &mut self,
        token: SubmittedSoftwareFrame,
    ) -> SoftwareFrame {
        self.try_complete_render(token)
            .unwrap_or_else(|error| panic!("complete software frame: {error:#}"))
    }

    pub(in crate::compositor) fn try_complete_render(
        &mut self,
        token: SubmittedSoftwareFrame,
    ) -> Result<SoftwareFrame> {
        let _guard =
            seeddesk_test_seal::hang_guard::StallGuard::start("software rendering", HANG_GUARD);
        let runtime = &mut self.runtime;
        let rendering = runtime
            .software_rendering
            .as_mut()
            .context("enable software rendering first")?;
        ensure!(
            rendering
                .pending
                .as_ref()
                .is_some_and(|frame| frame.token == token),
            "this software submission is absent or already completed"
        );
        let mut pending = rendering.pending.take().expect("the token was checked");
        while pending.sync.wait().is_err() {}
        let framebuffer = rendering.renderer.bind(&mut pending.target)?;
        let size = (
            pending.frame.identity.width as i32,
            pending.frame.identity.height as i32,
        );
        let mapping = rendering.renderer.copy_framebuffer(
            &framebuffer,
            SmithayRectangle::from_size(size.into()),
            SUPPORTED_CAPTURE_FORMAT,
        )?;
        pending.frame.pixels = rendering.renderer.map_texture(&mapping)?.to_vec();
        drop(framebuffer);
        ensure!(
            runtime.session.is_active()
                && !runtime.input_suspended
                && runtime.render_submission.may_submit(&runtime.model),
            "the submitted session was suspended before completion"
        );
        ensure!(
            runtime.wayland.desktop_power.display_power
                != crate::desktop_protocol::DisplayPower::Off
                && !runtime
                    .desktop_recovery_state
                    .rendering_blocked_by_lock(&runtime.wayland),
            "the submitted display was protected before completion"
        );
        let surface = runtime
            .virtual_outputs
            .get_mut(&pending.output)
            .context("the submitted output was removed before completion")?;
        ensure!(
            surface.output == pending.frame.identity.output_instance
                && u32::from(surface.mode.size().0) == pending.frame.identity.width
                && u32::from(surface.mode.size().1) == pending.frame.identity.height
                && surface.rectangle == pending.frame.identity.rectangle
                && surface.scale_percent == pending.frame.identity.scale_percent
                && surface.orientation == pending.frame.identity.orientation
                && surface.mirror_of == pending.frame.identity.mirror_of,
            "the submitted output was replaced or reconfigured before completion"
        );
        let retained = rendering
            .outputs
            .get_mut(&pending.output)
            .context("the submitted render target disappeared")?;
        let inventory = surface.inventory_entry();
        ensure!(
            pending.submission.source_domain == rendering.raster_textures.managed.domain(),
            "the submitted rendering domain was superseded before completion"
        );
        ensure!(
            surface.output_color.matches_submission(
                &pending.submission.output_color,
                &inventory,
                pending.submission.color_state_revision
            ),
            "the submitted color pipeline was superseded before completion"
        );
        let observation = pending
            .submission
            .observation
            .take()
            .expect("every software submission owns its observation token");
        ensure!(
            surface
                .frame_observation
                .complete(observation, ObservedFrameCompletionKind::Readback),
            "the submitted output lifetime ended before completion"
        );
        surface.output_color.complete(
            pending.submission.output_color.take(),
            &inventory,
            pending.submission.color_state_revision,
        );
        surface.displayed_client_buffers = pending.submission.presented_offscreen(token.sequence);
        let output = surface.output.clone();
        let rectangle = pending.frame.identity.rectangle;
        retained.completed = Some(pending.frame.identity.clone());
        runtime.model.page_flip_completed(surface.model_index);
        runtime.send_frame_callbacks(&output, rectangle, FrameCallbackCause::PageFlip);
        runtime.complete_screen_copies(&output, true);
        Ok(pending.frame)
    }

    /// Software frames show the pointer by default unless hidden here.
    pub(in crate::compositor) fn show_pointer_in_frames(&mut self, shown: bool) {
        self.runtime
            .software_rendering
            .as_mut()
            .expect("enable software rendering first")
            .hide_pointer = !shown;
    }

    pub(in crate::compositor) fn render_output(&mut self, output: &str) -> SoftwareFrame {
        let token = self.submit_render(output);
        self.complete_render(token)
    }
}
