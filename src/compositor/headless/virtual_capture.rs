//! Deterministic readback for portable capture policy tests.
//!
//! This is an explicitly owned source, never a renderer: its solid marker
//! pixels say which readback a retained frame came from. Admission, canonical
//! sources, privacy, scale selection, held-frame lifetime, encoding, clipboard
//! ownership and descriptor writers remain the broker's. Pixel composition and
//! physical readback remain VM coverage.

use super::*;
use std::sync::Mutex;

#[derive(Default)]
pub(in crate::compositor) struct VirtualCapture {
    color: Mutex<Option<[u8; 4]>>,
    deadlines: Mutex<BTreeMap<u64, Instant>>,
    readbacks: AtomicUsize,
}

impl VirtualCapture {
    pub(in crate::compositor) fn enabled(&self) -> bool {
        self.color
            .lock()
            .expect("the capture fixture color")
            .is_some()
    }

    pub(in crate::compositor) fn readbacks(&self) -> usize {
        self.readbacks.load(Ordering::SeqCst)
    }
    fn pixels(&self, width: i32, height: i32) -> Option<Vec<u8>> {
        let color = (*self.color.lock().expect("the capture fixture color"))?;
        self.readbacks.fetch_add(1, Ordering::SeqCst);
        Some(color.repeat(width as usize * height as usize))
    }
}

impl Runtime {
    pub(in crate::compositor) fn controlled_capture_clock(&self) -> bool {
        self.virtual_capture_enabled() || self.software_rendering.is_some()
    }

    pub(in crate::compositor) fn virtual_capture_enabled(&self) -> bool {
        self.application_session
            .harness
            .as_ref()
            .is_some_and(|harness| harness.capture.enabled())
    }

    pub(in crate::compositor) fn virtual_capture_pixels(
        &self,
        width: i32,
        height: i32,
    ) -> Option<Vec<u8>> {
        self.application_session
            .harness
            .as_ref()?
            .capture
            .pixels(width, height)
    }
}

impl HeadlessSession {
    /// Owns a deterministic source for this session's capture requests. The
    /// broker still checks every source and owns every resulting resource.
    pub(super) fn enable_virtual_capture(&mut self) {
        self.set_capture_color([31, 67, 113, 255]);
    }

    /// Changes future readbacks. A held frame must keep its earlier marker.
    pub(super) fn set_capture_color(&mut self, color: [u8; 4]) {
        assert!(
            self.runtime.software_rendering.is_none(),
            "marker capture cannot accompany software rendering"
        );
        *self
            .harness()
            .capture
            .color
            .lock()
            .expect("the capture fixture color") = Some(color);
    }

    /// Prevent loop turns from composing frames until released, avoiding races with real-time
    /// writer threads.
    pub(super) fn hold_capture_clock(&mut self) {
        self.capture_clock_held = true;
    }

    pub(super) fn release_capture_clock(&mut self) {
        self.capture_clock_held = false;
    }

    /// Fires the very callback a real capture timer fires, at its next manual
    /// clock deadline. Only explicitly enabled virtual captures omit the real
    /// timer, so an ordinary test-build broker still takes the production path.
    pub(super) fn advance_capture_clock(&mut self) {
        let Some(harness) = self.runtime.application_session.harness.clone() else {
            return;
        };
        if !self.runtime.controlled_capture_clock() {
            return;
        }
        let now = crate::clock::behaviour();
        let due = {
            let mut deadlines = harness.capture.deadlines.lock().expect("capture deadlines");
            deadlines.retain(|capture, _| {
                self.runtime
                    .capture_streams
                    .iter()
                    .any(|stream| stream.capture == *capture && stream.frames_out.is_some())
            });
            self.runtime
                .capture_streams
                .iter()
                .filter_map(|stream| {
                    stream.frames_out.as_ref()?;
                    let deadline = deadlines
                        .entry(stream.capture)
                        .or_insert(stream.started + stream.interval);
                    (*deadline <= now).then_some(stream.capture)
                })
                .collect::<Vec<_>>()
        };
        for capture in due {
            let next = self.runtime.advance_desktop_capture(capture);
            let mut deadlines = harness.capture.deadlines.lock().expect("capture deadlines");
            match next {
                TimeoutAction::ToInstant(deadline) => {
                    deadlines.insert(capture, deadline);
                }
                TimeoutAction::ToDuration(duration) => {
                    deadlines.insert(capture, now + duration);
                }
                TimeoutAction::Drop => {
                    deadlines.remove(&capture);
                }
            }
        }
    }
}

/// Nearest-neighbour fixture on retained marker rasters only; not for testing blending or
/// filtering.
pub(in crate::compositor) fn held_pixels(
    region: Rect,
    width: i32,
    height: i32,
    rasters: &[RasterSceneElement],
    background: [u8; 4],
) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    for y in 0..height {
        for x in 0..width {
            let point = crate::model::Point {
                x: f64::from(region.x)
                    + (f64::from(x) + 0.5) * f64::from(region.width) / f64::from(width),
                y: f64::from(region.y)
                    + (f64::from(y) + 0.5) * f64::from(region.height) / f64::from(height),
            };
            if let Some(raster) = rasters
                .iter()
                .rev()
                .find(|raster| raster.rectangle.contains(point))
            {
                let left = f64::from(raster.rectangle.x) / unit;
                let top = f64::from(raster.rectangle.y) / unit;
                let raster_width = f64::from(raster.rectangle.width) / unit;
                let raster_height = f64::from(raster.rectangle.height) / unit;
                let source_x =
                    ((point.x - left) * f64::from(raster.image.width) / raster_width) as usize;
                let source_y =
                    ((point.y - top) * f64::from(raster.image.height) / raster_height) as usize;
                let offset = (source_y * raster.image.width as usize + source_x) * 4;
                pixels.extend_from_slice(&raster.image.pixels[offset..offset + 4]);
            } else {
                pixels.extend_from_slice(&background);
            }
        }
    }
    pixels
}
