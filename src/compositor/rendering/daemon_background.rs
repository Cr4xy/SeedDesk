//! The render daemon's background behind a frame the broker draws
//! (`docs/agents/reference/RENDER_ENGINE.md` §3.5).
//!
//! Only the daemon draws what a Theme Bundle puts behind the desktop: its
//! materials, its emblem and its module's ornaments. A window opening through
//! an effect, a title bar or menu moving with its window and a few other
//! things are drawn by the broker, for as long as they last. So that the
//! background stays where it is meanwhile, the daemon goes on drawing the
//! desktop's deepest layer (`SubmitFrame::background_only`) and the broker
//! puts that picture behind its own frame, in place of its own background
//! program. Without one it draws its own, as it does with no daemon at all.

use super::daemon_host::{FrameOutcome, RenderDaemonHost};
use super::daemon_upload::{
    upload_daemon_frame, DaemonFrameElement, DaemonFrameTexture, FrameRun, SlotFrame,
};
use super::*;
use crate::performance::BrokerFrameReason;
use seeddesk_core::renderer_protocol::{DamageRectF, FrameStatus, ScenePlaneKind};
use smithay::backend::{
    egl::fence::EGLFence,
    renderer::{ImportDma, Texture},
};
use std::os::fd::OwnedFd;

/// Whether a frame the broker draws for `reason` shows the desktop's
/// background while the daemon that draws it is at hand. How the display is
/// driven never decides that: the broker takes the daemon's picture as a
/// texture, turns and fits it with its own frame, and needs neither a
/// framebuffer nor a fence KMS accepts. A swapchain or a desktop image that
/// was refused leaves the daemon able to draw the background, too.
///
/// A flip that was only busy may be busy again at every refresh, after the
/// daemon drew the frame whole. Asking for its background as well would have
/// it draw each one twice, and neither from what it cached.
///
/// The other reasons leave no working daemon or scene, cover the whole
/// background, or show nothing. `Theme` is the caller's to decide, by what the
/// theme declares.
#[must_use]
pub(in crate::compositor) const fn stands_behind(reason: BrokerFrameReason) -> bool {
    use BrokerFrameReason as Reason;
    match reason {
        Reason::ColorManaged
        | Reason::BrokerNotice
        | Reason::Magnified
        | Reason::WindowEffect
        | Reason::WindowDeform
        | Reason::WindowFitted
        | Reason::ShellArtPresented
        | Reason::SurfaceTransform
        | Reason::TooManySurfaces
        | Reason::BufferLayout
        | Reason::BufferFormat
        | Reason::BufferRefused
        | Reason::SourceColor
        | Reason::CursorBent
        | Reason::PointerEffects
        | Reason::SceneParticles
        | Reason::CursorArrow
        | Reason::CursorColor
        | Reason::CursorSubsurfaces
        | Reason::CursorBuffer
        | Reason::CursorSize
        | Reason::CursorPlane
        | Reason::NoCursorPlane
        | Reason::NoFence
        | Reason::Mirrored
        | Reason::Rotated
        | Reason::UploadNotShown
        | Reason::SwapchainRefused
        | Reason::SwapchainWithoutFramebuffers
        | Reason::FlipRefused
        | Reason::Raster => true,
        Reason::NotScannedOut
        | Reason::NoScene
        | Reason::SceneReset
        | Reason::DaemonUnavailable
        | Reason::DaemonStarting
        | Reason::DaemonFailed
        | Reason::FrameError
        | Reason::DirectScanout
        | Reason::UploadFailed
        | Reason::OutputColor
        | Reason::HeldDesktop
        | Reason::Theme
        | Reason::FrameRejected
        | Reason::DeviceLost
        | Reason::FlipBusy
        | Reason::DisplayGone => false,
    }
}

/// A background the daemon answered with.
pub(in crate::compositor) struct BackgroundFrame {
    pub(in crate::compositor) output_id: u32,
    pub(in crate::compositor) slot: u32,
    pub(in crate::compositor) damage: Vec<DamageRectF>,
    pub(in crate::compositor) unchanged: bool,
    pub(in crate::compositor) render_done_fence: Option<OwnedFd>,
    /// The pixels of the upright grid the broker composes on, which the
    /// picture must cover exactly.
    pub(in crate::compositor) size: (u32, u32),
}

impl BackgroundFrame {
    /// The background `outcome` carries for a grid of `size` pixels, or
    /// `None` where the daemon drew none.
    #[must_use]
    pub(in crate::compositor) fn of(outcome: FrameOutcome, size: (u32, u32)) -> Option<Self> {
        match outcome {
            FrameOutcome::Presented {
                output_id,
                swapchain_slot,
                status: status @ (FrameStatus::Rendered | FrameStatus::ReusedIdle),
                damage,
                render_done_fence,
                reused_idle_frame,
                ..
            } => Some(Self {
                output_id,
                slot: swapchain_slot,
                damage,
                unchanged: reused_idle_frame || status == FrameStatus::ReusedIdle,
                render_done_fence,
                size,
            }),
            _ => None,
        }
    }
}

/// The backgrounds a display's current run of broker frames stands on. It
/// begins anew after every frame the daemon drew whole, whose damage it did
/// not see.
#[derive(Debug, Default)]
pub(in crate::compositor) struct DaemonBackground {
    /// The swapchain whose DMA-BUF slots are imported, and their textures.
    imported: Option<(Option<u64>, BTreeMap<u32, GlesTexture>)>,
    /// What a `MemfdShm` slot is copied into.
    copied: Option<DaemonFrameTexture>,
    /// The picture shown last, decoded where the display blends linearly.
    shown: Option<Shown>,
    id: Option<Id>,
    damage: DamageBag<i32, Physical>,
    /// A background was asked for that [`Self::show`] has not shown yet.
    asked: bool,
    /// The swapchain whose picture this renderer could not show: it is not
    /// asked for another.
    refused: Option<(Option<u64>, u64)>,
}

#[derive(Debug)]
struct Shown {
    run: FrameRun,
    slot: u32,
    decoded: Option<managed::SceneTexture>,
}

impl DaemonBackground {
    /// Notes that the daemon is asked for the next background. Where the last
    /// answer was never shown, what it changed is unknown, so the next one is
    /// shown as new.
    pub(in crate::compositor) fn ask(&mut self) {
        if std::mem::replace(&mut self.asked, true) {
            self.shown = None;
            self.copied = None;
        }
    }

    /// Drops the pictures once the broker's own frames are over, or draw
    /// their background themselves.
    pub(in crate::compositor) fn forget(&mut self) {
        if self.shown.is_some() || self.asked {
            *self = Self {
                refused: self.refused,
                ..Self::default()
            };
        }
    }

    #[must_use]
    pub(in crate::compositor) fn refuses(&self, daemon: &RenderDaemonHost, output_id: u32) -> bool {
        self.refused
            .is_some_and(|refused| refused == swapchain_of(daemon, output_id))
    }

    /// The element showing `frame`, or `None` where this renderer cannot show
    /// it and the broker draws its own background.
    pub(in crate::compositor) fn show(
        &mut self,
        renderer: &mut GlesRenderer,
        daemon: &RenderDaemonHost,
        frame: BackgroundFrame,
    ) -> Option<DaemonFrameElement> {
        let output_id = frame.output_id;
        match self.try_show(renderer, daemon, frame) {
            Ok(element) => Some(element),
            Err(error) => {
                warn!(
                    event = "render_daemon_background_refused",
                    output_id,
                    error = %format_args!("{error:#}"),
                    "the render daemon's background cannot be shown behind the broker's frames; they draw their own"
                );
                *self = Self {
                    refused: Some(swapchain_of(daemon, output_id)),
                    ..Self::default()
                };
                None
            }
        }
    }

    /// The element showing `frame`, behind everything the broker draws.
    fn try_show(
        &mut self,
        renderer: &mut GlesRenderer,
        daemon: &RenderDaemonHost,
        frame: BackgroundFrame,
    ) -> Result<DaemonFrameElement> {
        self.asked = false;
        let backing = daemon
            .output_swapchain(frame.output_id)
            .context("the display has no render daemon swapchain")?;
        let run = FrameRun {
            swapchain: daemon.swapchain_generation(frame.output_id),
            daemon: daemon.daemon_serial(),
            plane: ScenePlaneKind::Normal,
        };
        let slot = backing.memfd_slot(frame.slot);
        let copied = slot.is_some();
        let texture = if let Some(slot) = slot {
            upload_daemon_frame(
                &mut self.copied,
                renderer,
                &SlotFrame {
                    pixels: slot.memfd.as_slice(),
                    width: slot.width,
                    height: slot.height,
                    stride: slot.stride,
                    damage: &frame.damage,
                    unchanged: frame.unchanged,
                    run,
                },
            )?;
            self.copied
                .as_ref()
                .map(|copy| copy.texture().clone())
                .context("the copied background is gone")?
        } else {
            if let Some(fence) = frame.render_done_fence {
                wait_on_the_gpu(renderer, fence)?;
            }
            self.import(renderer, daemon, frame.output_id, frame.slot)?
        };
        let size = texture.size();
        ensure!(
            (size.w, size.h) == (frame.size.0 as i32, frame.size.1 as i32),
            "a {}x{} background does not cover a {}x{} display",
            size.w,
            size.h,
            frame.size.0,
            frame.size.1
        );
        let continues = self.shown.as_ref().is_some_and(|shown| {
            shown.run == run
                && shown.decoded.as_ref().map_or(
                    !managed::active(),
                    managed::SceneTexture::matches_current_domain,
                )
        });
        let whole = SmithayRectangle::from_size((size.w, size.h).into());
        if !continues {
            self.damage.add([whole]);
        } else if !frame.unchanged {
            self.damage.add(
                frame
                    .damage
                    .iter()
                    .filter_map(|rect| covered_pixels(rect).intersection(whole)),
            );
        }
        // An unchanged copy is the same texture whichever slot names it.
        let kept = self
            .shown
            .take()
            .filter(|shown| continues && frame.unchanged && (copied || shown.slot == frame.slot));
        let decoded = match kept {
            Some(shown) => shown.decoded,
            None => managed::decode_srgb_texture(renderer, &texture)?,
        };
        self.shown = Some(Shown {
            run,
            slot: frame.slot,
            decoded: decoded.clone(),
        });
        Ok(DaemonFrameElement::showing(
            self.id.get_or_insert_with(Id::new).clone(),
            texture,
            decoded,
            whole,
            self.damage.snapshot(),
        ))
    }

    fn import(
        &mut self,
        renderer: &mut GlesRenderer,
        daemon: &RenderDaemonHost,
        output_id: u32,
        slot: u32,
    ) -> Result<GlesTexture> {
        let generation = daemon.swapchain_generation(output_id);
        if self
            .imported
            .as_ref()
            .is_none_or(|(imported, _)| *imported != generation)
        {
            self.imported = Some((generation, BTreeMap::new()));
        }
        let (_, textures) = self.imported.as_mut().expect("set above");
        if let Some(texture) = textures.get(&slot) {
            return Ok(texture.clone());
        }
        let buffer = daemon.swapchain_slot_dmabuf(output_id, slot)?;
        let texture = renderer
            .import_dmabuf(&buffer, None)
            .context("import a render daemon slot as a background")?;
        textures.insert(slot, texture.clone());
        Ok(texture)
    }
}

/// Holds what the GPU draws for the broker from here on until the daemon's
/// drawing is done. The broker's own thread never waits.
fn wait_on_the_gpu(renderer: &mut GlesRenderer, fence: OwnedFd) -> Result<()> {
    let display = renderer.egl_context().display().clone();
    renderer
        .with_context(|_| EGLFence::import(&display, fence).and_then(|fence| fence.wait(&display)))
        .context("make the broker's renderer current")?
        .context("hold the broker's drawing for the render daemon's")
}

fn swapchain_of(daemon: &RenderDaemonHost, output_id: u32) -> (Option<u64>, u64) {
    (
        daemon.swapchain_generation(output_id),
        daemon.daemon_serial(),
    )
}

fn covered_pixels(rect: &DamageRectF) -> SmithayRectangle<i32, Physical> {
    let (left, top) = (rect.x.floor() as i32, rect.y.floor() as i32);
    let right = (rect.x + rect.width).ceil() as i32;
    let bottom = (rect.y + rect.height).ceil() as i32;
    SmithayRectangle::new(
        (left, top).into(),
        ((right - left).max(0), (bottom - top).max(0)).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::headless::software_rendering::SoftwareRendering;
    use crate::compositor::rendering::daemon_host::tests::mock_daemon_drawing_backgrounds;

    fn answer(slot: u32, damage: Vec<DamageRectF>, unchanged: bool) -> BackgroundFrame {
        BackgroundFrame {
            output_id: 1,
            slot,
            damage,
            unchanged,
            render_done_fence: None,
            size: (16, 8),
        }
    }

    fn changed_since(
        element: &DaemonFrameElement,
        commit: CommitCounter,
    ) -> Vec<SmithayRectangle<i32, Physical>> {
        element
            .damage_since(SmithayScale::from(1.0), Some(commit))
            .iter()
            .copied()
            .collect()
    }

    #[test]
    fn a_background_repaints_what_changed_and_everything_after_an_answer_nobody_showed() {
        seeddesk_test_seal::seal_test!();
        let mut software = SoftwareRendering::new().unwrap();
        let renderer = &mut software.renderer;
        let mut daemon = mock_daemon_drawing_backgrounds(1, (16, 8), [9, 8, 7, 255]);
        let mut held = DaemonBackground::default();
        let whole = SmithayRectangle::from_size((16, 8).into());
        let part = DamageRectF {
            x: 2.5,
            y: 1.0,
            width: 3.0,
            height: 2.0,
        };

        held.ask();
        let first = held
            .show(renderer, &daemon, answer(0, vec![part], false))
            .unwrap();
        held.ask();
        let second = held
            .show(renderer, &daemon, answer(1, vec![part], false))
            .unwrap();
        assert_eq!(first.id(), second.id());
        assert_eq!(
            changed_since(&second, first.current_commit()),
            [SmithayRectangle::new((2, 1).into(), (4, 2).into())]
        );
        held.ask();
        let still = held
            .show(renderer, &daemon, answer(1, Vec::new(), true))
            .unwrap();
        assert_eq!(still.current_commit(), second.current_commit());

        // This answer's changes never reach a frame, nor the copy.
        held.ask();
        held.ask();
        assert!(held.copied.is_none());
        let later = held
            .show(renderer, &daemon, answer(2, vec![part], false))
            .unwrap();
        assert_eq!(changed_since(&later, still.current_commit()), [whole]);
        daemon.shutdown();
    }

    #[test]
    fn an_unchanged_copy_is_decoded_once_whichever_slot_names_it() {
        seeddesk_test_seal::seal_test!();
        let mut software = SoftwareRendering::new().unwrap();
        let managed = &software.raster_textures.managed;
        let _scope = managed.enter(&software.renderer).unwrap();
        assert!(managed::active());
        let mut daemon = mock_daemon_drawing_backgrounds(1, (16, 8), [9, 8, 7, 255]);
        let mut held = DaemonBackground::default();
        let mut decoded = |slot, unchanged| {
            held.ask();
            held.show(
                &mut software.renderer,
                &daemon,
                answer(slot, Vec::new(), unchanged),
            )
            .unwrap();
            let shown = held.shown.as_ref().unwrap();
            shown.decoded.as_ref().unwrap().native().clone()
        };
        let first = decoded(0, false);
        assert_eq!(decoded(1, true).tex_id(), first.tex_id());
        assert_ne!(decoded(2, false).tex_id(), first.tex_id());
        daemon.shutdown();
    }

    #[test]
    fn a_picture_that_does_not_fit_is_refused_once_for_its_swapchain() {
        seeddesk_test_seal::seal_test!();
        let mut software = SoftwareRendering::new().unwrap();
        let mut daemon = mock_daemon_drawing_backgrounds(1, (8, 8), [9, 8, 7, 255]);
        let mut held = DaemonBackground::default();
        assert!(!held.refuses(&daemon, 1));
        held.ask();
        assert!(held
            .show(
                &mut software.renderer,
                &daemon,
                answer(0, Vec::new(), false)
            )
            .is_none());
        held.forget();
        assert!(held.refuses(&daemon, 1));
        daemon.shutdown();
    }

    /// Every reason is named here once more, so that a new one is decided
    /// rather than inherited.
    #[test]
    fn only_a_missing_daemon_or_a_covered_background_leaves_the_brokers_own() {
        use BrokerFrameReason as Reason;
        let alone = [
            Reason::NotScannedOut,
            Reason::NoScene,
            Reason::SceneReset,
            Reason::DaemonUnavailable,
            Reason::DaemonStarting,
            Reason::DaemonFailed,
            Reason::FrameError,
            Reason::DirectScanout,
            Reason::UploadFailed,
            Reason::OutputColor,
            Reason::HeldDesktop,
            Reason::Theme,
            Reason::FrameRejected,
            Reason::DeviceLost,
            Reason::FlipBusy,
            Reason::DisplayGone,
        ];
        for reason in Reason::ALL {
            assert_eq!(
                stands_behind(*reason),
                !alone.contains(reason),
                "{reason:?}"
            );
        }
    }
}
