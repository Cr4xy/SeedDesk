//! Bounded native crops from immutable public source pixels. No picker policy
//! or renderer target selection belongs to this retained-image operation.

use super::*;
use crate::desktop_protocol::NativeCaptureRegion;

impl Runtime {
    pub(in crate::compositor) fn capture_held_image_to_service(
        &mut self,
        capture: u64,
        frame: u64,
        output: &str,
        region: NativeCaptureRegion,
        request: u64,
        format: ClipboardImageFormat,
    ) {
        self.capture_service_image(capture, request, format, |runtime| {
            let pixels = runtime.capture_held_native_pixels(frame, output, region)?;
            let (_, source) = runtime.held_native_source(frame, output)?;
            Ok((pixels, Some(source.clone())))
        });
    }

    /// Writes a desktop-coordinate region (possibly multi-display) of a retained frame, composed
    /// like a held clipboard picture, into the request's fresh private file. Reads nothing live,
    /// preserving the exact pixels seen when held.
    pub(in crate::compositor) fn capture_held_region_to_service(
        &mut self,
        capture: u64,
        frame: u64,
        region: Rect,
        request: u64,
        format: ClipboardImageFormat,
    ) {
        self.capture_service_image(capture, request, format, |runtime| {
            let pixels = runtime.capture_held_desktop_region(frame, region, format)?;
            Ok((pixels.region, None))
        });
    }

    fn held_native_source(&self, frame: u64, output: &str) -> Result<(usize, &HeldDesktopOutput)> {
        let held = self
            .held_desktop_pixels(frame)
            .context("the requested held desktop frame is no longer retained")?;
        let index = held
            .outputs
            .iter()
            .position(|source| source.display == output)
            .context("the output is not a source in this retained frame")?;
        Ok((index, &held.outputs[index]))
    }

    /// The retained metadata stays with a writer after the one-response
    /// retirement slot ends. Success still requires the same live source
    /// incarnation and grid, and the public capture and scanout admission.
    pub(super) fn validate_held_native_source(&self, source: &HeldDesktopOutput) -> Result<()> {
        if !self.render_submission.may_submit(&self.model)
            || self.wayland.desktop_capture_scene_plane == ScenePlane::Exclusive
        {
            bail!("the public desktop source is not available for capture");
        }
        let live = self
            .sorted_surface_keys()
            .into_iter()
            .find_map(|key| {
                self.surface(key)
                    .filter(|surface| surface.output.name() == source.display)
            })
            .context("the retained output is no longer connected")?;
        if live.mirror_of.is_some()
            || live.grid() != source.grid
            || live.orientation != source.orientation
            || live.frame_observation.observe().incarnation != source.incarnation
        {
            bail!("the retained output lifetime or configuration changed");
        }
        Ok(())
    }

    /// Resolves exactly one raster in the held source, validates its original
    /// output lifetime, then copies rows verbatim. The current scene and
    /// pointer cannot change the stored pixels or introduce a second transform.
    pub(in crate::compositor) fn capture_held_native_pixels(
        &self,
        frame: u64,
        output: &str,
        region: NativeCaptureRegion,
    ) -> Result<ComposedRegion> {
        region.validate()?;
        if frame == 0 || output.is_empty() || output.len() > 256 {
            bail!("a held image requires an exact frame and output source");
        }
        let (index, source) = self.held_native_source(frame, output)?;
        self.validate_held_native_source(source)?;
        let held = self
            .held_desktop_pixels(frame)
            .context("the requested held desktop frame is no longer retained")?;
        let image = &held.rasters[index].image;
        let right = region
            .x
            .checked_add(region.width)
            .context("crop right overflow")?;
        let bottom = region
            .y
            .checked_add(region.height)
            .context("crop bottom overflow")?;
        if right > image.width || bottom > image.height {
            bail!("the native crop lies outside the retained source grid");
        }
        let source_stride = usize::try_from(image.width)?
            .checked_mul(4)
            .context("source stride overflow")?;
        let expected = source_stride
            .checked_mul(usize::try_from(image.height)?)
            .context("source byte count overflow")?;
        if image.pixels.len() != expected {
            bail!("the retained source has an inconsistent pixel buffer");
        }
        let row_bytes = usize::try_from(region.width)?
            .checked_mul(4)
            .context("crop stride overflow")?;
        let bytes = row_bytes
            .checked_mul(usize::try_from(region.height)?)
            .context("crop byte count overflow")?;
        let mut pixels = Vec::with_capacity(bytes);
        for y in region.y..bottom {
            let start = usize::try_from(y)? * source_stride + usize::try_from(region.x)? * 4;
            pixels.extend_from_slice(&image.pixels[start..start + row_bytes]);
        }
        Ok(ComposedRegion {
            width: region.width,
            height: region.height,
            displays: 1,
            pixels,
        })
    }
}
