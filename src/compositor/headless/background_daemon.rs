//! A render daemon drawing the desktop's background behind the frames of a
//! session without a display device, as `hardware/outputs.rs` has one do on a
//! live display (`rendering/daemon_background.rs`).

use super::*;
use crate::compositor::hardware_outputs::{
    daemon_offers_background, daemon_output_shape, needed_swapchain, sync_theme_bundle,
    theme_repository_listing,
};
use crate::compositor::rendering::daemon_host::{
    FrameSubmitRequest, PendingSceneDeltas, RenderDaemonHost, SwapchainBacking,
};
use crate::compositor::ResolvedThemeBundle;
use seeddesk_core::renderer_protocol::ScenePlaneKind;

/// The display a recording's [`BackgroundDaemon`] draws for, by its host's
/// number. Any other daemon knows each display by [`BackgroundDaemon::output`].
pub(in crate::compositor) const BACKGROUND_OUTPUT: u32 = 1;

pub(in crate::compositor) struct BackgroundDaemon {
    pub(super) host: RenderDaemonHost,
    /// A recording's daemon holds the desktop's scene and theme bundle and
    /// draws behind every frame while the theme brings one. Any other is
    /// asked only for frames a live display's broker draws, and told of no
    /// scene.
    pub(super) recorded: bool,
    bundle: Option<ResolvedThemeBundle>,
}

impl BackgroundDaemon {
    pub(in crate::compositor) fn answering(host: RenderDaemonHost) -> Self {
        Self {
            host,
            recorded: false,
            bundle: None,
        }
    }

    pub(in crate::compositor) fn recording(host: RenderDaemonHost) -> Self {
        Self {
            recorded: true,
            ..Self::answering(host)
        }
    }

    /// The number of the session's display `key`.
    pub(in crate::compositor) fn output(&self, key: u32) -> u32 {
        if self.recorded {
            BACKGROUND_OUTPUT
        } else {
            BACKGROUND_OUTPUT + key
        }
    }

    /// Whether the background may be asked for on `surface`, which is then
    /// given the swapchain and viewport a live display is.
    pub(super) fn prepare_output(
        &mut self,
        output_id: u32,
        surface: &SurfaceRuntime,
    ) -> Result<bool> {
        if self.recorded {
            return Ok(true);
        }
        if !daemon_offers_background(surface, &self.host, output_id) {
            return Ok(false);
        }
        if needed_swapchain(surface, &self.host, output_id).is_some() {
            let shape = daemon_output_shape(surface);
            self.host.configure_output_swapchain(
                output_id,
                shape,
                SwapchainBacking::allocate_memfd_shm(shape.width, shape.height, None)?,
            )?;
        }
        let grid = surface.grid();
        self.host.set_output_viewport(
            output_id,
            grid.rectangle.x as f32,
            grid.rectangle.y as f32,
            grid.scale_percent as u16,
        )?;
        Ok(true)
    }

    /// Gives the daemon the theme's bundle and what the desktop's scene
    /// changed, and answers whether that bundle draws a background.
    pub(super) fn follow(
        &mut self,
        wayland: &mut WaylandState,
        applications: &crate::compositor::RepositoryListing,
        watched: bool,
        home: &Path,
    ) -> Result<bool> {
        let hint = wayland.desktop_appearance.gpu_scene.theme_hint.clone();
        let listing = theme_repository_listing(applications, watched, hint.as_ref());
        ensure!(
            sync_theme_bundle(
                &mut self.bundle,
                &mut self.host,
                home,
                hint.as_ref(),
                listing
            ),
            "the render daemon failed while it was given the theme"
        );
        if !self.bundle.as_ref().is_some_and(ResolvedThemeBundle::draws) {
            return Ok(false);
        }
        let payload = wayland
            .desktop_appearance
            .gpu_scene
            .retained_scene
            .clone()
            .context("the desktop declares no retained scene")?;
        let history = &mut wayland.retained_scene_history;
        let deltas = match self.pending(history, payload.scene_id) {
            PendingSceneDeltas::UpToDate => return Ok(true),
            PendingSceneDeltas::Deltas(deltas) => deltas,
            PendingSceneDeltas::NeedsFullReset => {
                bail!("the render daemon was not given a whole scene before the frame")
            }
        };
        ensure!(
            self.host
                .apply_scene_deltas(ScenePlaneKind::Normal, false, &deltas)?,
            "the render daemon did not take the desktop's scene"
        );
        let applied = history.stamp(
            ScenePlaneKind::Normal,
            false,
            payload.scene_id,
            payload.revision,
        );
        self.host.record_applied_scene_revision(
            ScenePlaneKind::Normal,
            false,
            payload.scene_id,
            applied,
        );
        history.prune_applied(ScenePlaneKind::Normal, false, payload.scene_id, applied);
        Ok(true)
    }

    fn pending(
        &self,
        history: &crate::compositor::rendering::daemon_host::RetainedSceneStreamHistory,
        scene_id: u32,
    ) -> PendingSceneDeltas {
        history.pending_for_daemon(
            ScenePlaneKind::Normal,
            false,
            scene_id,
            self.host
                .applied_scene_revision(ScenePlaneKind::Normal, false, scene_id),
        )
    }

    /// `request` for the background alone, at the time the broker's own
    /// timed backgrounds draw for.
    pub(super) fn request(request: FrameSubmitRequest<'_>) -> FrameSubmitRequest<'_> {
        FrameSubmitRequest {
            target_present_ns: u64::try_from(crate::clock::drawing_monotonic().as_nanos())
                .unwrap_or(u64::MAX),
            background_only: true,
            ..request
        }
    }
}

impl HeadlessSession {
    /// Has the desktop declare its whole scene again where a recording's
    /// daemon cannot follow from what it holds, while the clock stands still.
    pub(in crate::compositor) fn prepare_background(&mut self) {
        let runtime = &mut self.runtime;
        let lacks_scene = runtime
            .software_rendering
            .as_ref()
            .and_then(|rendering| rendering.background_daemon.as_ref())
            .filter(|daemon| daemon.recorded)
            .is_some_and(|daemon| {
                let wayland = &runtime.wayland;
                wayland
                    .desktop_appearance
                    .gpu_scene
                    .retained_scene
                    .as_ref()
                    .is_none_or(|payload| {
                        matches!(
                            daemon.pending(&wayland.retained_scene_history, payload.scene_id),
                            PendingSceneDeltas::NeedsFullReset
                        )
                    })
            });
        if lacks_scene {
            runtime.request_visible_scene_reset();
            self.await_desktop_answers();
        }
    }
}
