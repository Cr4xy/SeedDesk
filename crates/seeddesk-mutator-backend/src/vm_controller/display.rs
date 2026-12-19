//! Output topology, pointer mapping, and low-level screen capture.

use std::{
    fs::{self},
    path::PathBuf,
    time::Instant,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL;
use serde::Deserialize;
use serde_json::{json, Value};

use super::operations::media::fit_recording_frame;
use super::operations::media::ScreenRecordingFrame;
use super::operations::media::MAX_SCREEN_RECORDING_HEIGHT;
use super::operations::media::MAX_SCREEN_RECORDING_WIDTH;
use super::process::emulator_identity_has_ended;
use super::process::qmp_exchange;
use crate::vm_bridge::VmProfile;

/// The most pixels one screen may have before a snapshot is refused. A guest
/// screen is declared at 1280x800; this is far beyond it and bounds the
/// allocation a malformed dump could ask for.
pub(super) const MAX_SCREEN_PIXELS: u64 = 16 * 1024 * 1024;
/// QEMU's absolute input axis range.
pub(super) const ABSOLUTE_AXIS_MAX: u64 = 0x7fff;
/// Emulator console and head (`tests/vm/vm_substrate.py` binds the relative pointer and touchscreen
/// here); naming it restricts input events to those devices alone.
pub(super) const POINTER_DEVICE_DISPLAY: &str = "display0";
pub(super) const POINTER_DEVICE_HEAD: u32 = 0;
/// The name the relative pointing device gives itself in the guest's own
/// device list. A boot is asked whether it really provisioned one rather than
/// promised one by its profile.
pub(super) const RELATIVE_POINTER_GUEST_NAME: &str = "QEMU Virtio Mouse";
pub(super) const OUTPUT_POINTER_SPACE_SCHEMA: u32 = 1;
pub(super) const WAYLAND_PROBE_PATH: &str = "/opt/seeddesk/seeddesk-wayland-probe";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PointerLocation {
    pub(super) output: u32,
    pub(super) x: u32,
    pub(super) y: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct PointerSize {
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct PointerRectangle {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ReportedPointerOutput {
    pub(super) name: String,
    pub(super) snapshot: PointerSize,
    pub(super) guest_rectangle: PointerRectangle,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct OutputPointerSpaceReport {
    pub(super) schema: u32,
    pub(super) outputs: Vec<ReportedPointerOutput>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PointerOutputSpace {
    pub(super) output: u32,
    pub(super) name: String,
    pub(super) snapshot: PointerSize,
    pub(super) guest_rectangle: PointerRectangle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PointerBounds {
    pub(super) x: i64,
    pub(super) y: i64,
    pub(super) width: u64,
    pub(super) height: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PointerTopology {
    pub(super) outputs: Vec<PointerOutputSpace>,
    pub(super) bounds: Option<PointerBounds>,
}
pub(super) fn visible_output_count(profile: VmProfile) -> u32 {
    match profile {
        VmProfile::Vkms => 0,
        VmProfile::Normal => 1,
        VmProfile::Full | VmProfile::Fault | VmProfile::Nested => 2,
    }
}

impl PointerTopology {
    pub(super) fn empty() -> Self {
        Self {
            outputs: Vec::new(),
            bounds: None,
        }
    }

    /// A bounded initial description used before SeedDesk exposes its public
    /// Wayland output geometry. The live probe replaces it before a ready
    /// guest is offered to a tool caller.
    pub(super) fn profile_row(profile: VmProfile, viewport: PointerSize) -> Result<Self> {
        let mut outputs = Vec::new();
        for output in 0..visible_output_count(profile) {
            outputs.push(ReportedPointerOutput {
                name: format!("card{output}-Virtual-1"),
                snapshot: viewport,
                guest_rectangle: PointerRectangle {
                    x: i32::try_from(u64::from(output) * u64::from(viewport.width))
                        .context("the initial output row exceeds i32")?,
                    y: 0,
                    width: viewport.width,
                    height: viewport.height,
                },
            });
        }
        Self::from_report(
            profile,
            OutputPointerSpaceReport {
                schema: OUTPUT_POINTER_SPACE_SCHEMA,
                outputs,
            },
        )
    }

    pub(super) fn from_report(
        profile: VmProfile,
        report: OutputPointerSpaceReport,
    ) -> Result<Self> {
        ensure!(
            report.schema == OUTPUT_POINTER_SPACE_SCHEMA,
            "output geometry schema {} is not supported",
            report.schema
        );
        let expected = visible_output_count(profile);
        ensure!(
            report.outputs.len() == usize::try_from(expected)?,
            "the {} profile exposes {} output(s), but the desktop described {}",
            profile.wire(),
            expected,
            report.outputs.len()
        );
        if expected == 0 {
            return Ok(Self::empty());
        }

        let mut outputs = Vec::with_capacity(report.outputs.len());
        for reported in report.outputs {
            ensure!(
                reported.snapshot.width > 0 && reported.snapshot.height > 0,
                "{} has an empty snapshot grid",
                reported.name
            );
            ensure!(
                u64::from(reported.snapshot.width)
                    .checked_mul(u64::from(reported.snapshot.height))
                    .is_some_and(|pixels| pixels <= MAX_SCREEN_PIXELS),
                "{} has an unsupported snapshot grid",
                reported.name
            );
            ensure!(
                reported.guest_rectangle.width > 0 && reported.guest_rectangle.height > 0,
                "{} has an empty guest rectangle",
                reported.name
            );
            let (card, _) = reported
                .name
                .strip_prefix("card")
                .and_then(|name| name.split_once('-'))
                .with_context(|| {
                    format!("output {:?} does not identify its DRM card", reported.name)
                })?;
            let output = card
                .parse::<u32>()
                .with_context(|| format!("output {:?} has no numeric DRM card", reported.name))?;
            ensure!(
                output < expected,
                "output {:?} names display {output}, which the {} profile does not expose",
                reported.name,
                profile.wire()
            );
            let x2 = i64::from(reported.guest_rectangle.x)
                .checked_add(i64::from(reported.guest_rectangle.width))
                .context("output guest rectangle overflows")?;
            let y2 = i64::from(reported.guest_rectangle.y)
                .checked_add(i64::from(reported.guest_rectangle.height))
                .context("output guest rectangle overflows")?;
            ensure!(
                x2 <= i64::from(i32::MAX) + 1 && y2 <= i64::from(i32::MAX) + 1,
                "output guest rectangle exceeds the supported pointer space"
            );
            outputs.push(PointerOutputSpace {
                output,
                name: reported.name,
                snapshot: reported.snapshot,
                guest_rectangle: reported.guest_rectangle,
            });
        }
        outputs.sort_by_key(|space| space.output);
        ensure!(
            outputs
                .iter()
                .enumerate()
                .all(|(index, space)| space.output == u32::try_from(index).unwrap_or(u32::MAX)),
            "the desktop output description is missing or repeats a visible output"
        );
        for (index, left) in outputs.iter().enumerate() {
            for right in &outputs[index + 1..] {
                ensure!(
                    !rectangles_overlap(left.guest_rectangle, right.guest_rectangle),
                    "outputs {} and {} overlap in the guest pointer space",
                    left.output,
                    right.output
                );
            }
        }
        if outputs.len() > 1 {
            ensure!(
                outputs_touch(outputs[0].guest_rectangle, outputs[1].guest_rectangle),
                "the visible outputs do not share an edge, so a real pointer cannot travel between them"
            );
        }

        let min_x = outputs
            .iter()
            .map(|space| i64::from(space.guest_rectangle.x))
            .min()
            .context("the desktop has no output")?;
        let min_y = outputs
            .iter()
            .map(|space| i64::from(space.guest_rectangle.y))
            .min()
            .context("the desktop has no output")?;
        let max_x = outputs
            .iter()
            .map(|space| {
                i64::from(space.guest_rectangle.x) + i64::from(space.guest_rectangle.width)
            })
            .max()
            .context("the desktop has no output")?;
        let max_y = outputs
            .iter()
            .map(|space| {
                i64::from(space.guest_rectangle.y) + i64::from(space.guest_rectangle.height)
            })
            .max()
            .context("the desktop has no output")?;
        let width = u64::try_from(max_x - min_x).context("the pointer space has no width")?;
        let height = u64::try_from(max_y - min_y).context("the pointer space has no height")?;
        ensure!(width > 0 && height > 0, "the pointer space is empty");
        Ok(Self {
            outputs,
            bounds: Some(PointerBounds {
                x: min_x,
                y: min_y,
                width,
                height,
            }),
        })
    }

    pub(super) fn output(&self, output: u32) -> Option<&PointerOutputSpace> {
        self.outputs.iter().find(|space| space.output == output)
    }

    pub(super) fn contains(&self, location: PointerLocation) -> bool {
        self.output(location.output).is_some_and(|space| {
            location.x < space.snapshot.width && location.y < space.snapshot.height
        })
    }

    /// Map a snapshot pixel's centre through its output's logical rect and combined desktop bounds
    /// onto QEMU's absolute tablet axis, using integer rational math so endpoints and cross-output
    /// mapping stay deterministic.
    pub(super) fn axes(&self, location: PointerLocation) -> Result<(u64, u64)> {
        let space = self
            .output(location.output)
            .with_context(|| format!("output {} is absent", location.output))?;
        ensure!(
            self.contains(location),
            "({}, {}) is outside output {}",
            location.x,
            location.y,
            location.output
        );
        let bounds = self.bounds.context("the guest has no pointer space")?;
        Ok((
            mapped_axis(
                location.x,
                space.snapshot.width,
                i64::from(space.guest_rectangle.x),
                space.guest_rectangle.width,
                bounds.x,
                bounds.width,
            )?,
            mapped_axis(
                location.y,
                space.snapshot.height,
                i64::from(space.guest_rectangle.y),
                space.guest_rectangle.height,
                bounds.y,
                bounds.height,
            )?,
        ))
    }

    /// Map a snapshot pixel's centre to desktop logical pixels; stops before
    /// [`PointerTopology::axes`] axis conversion because relative movement distances must be
    /// computed in desktop units.
    pub(super) fn guest_point(&self, location: PointerLocation) -> Result<(i64, i64)> {
        let space = self
            .output(location.output)
            .with_context(|| format!("output {} is absent", location.output))?;
        ensure!(
            self.contains(location),
            "({}, {}) is outside output {}",
            location.x,
            location.y,
            location.output
        );
        let along = |local: u32, snapshot_extent: u32, start: i32, extent: u32| -> i64 {
            let centre = (i128::from(local) * 2 + 1) * i128::from(extent)
                / (i128::from(snapshot_extent) * 2);
            i64::from(start) + i64::try_from(centre).unwrap_or(i64::from(extent))
        };
        Ok((
            along(
                location.x,
                space.snapshot.width,
                space.guest_rectangle.x,
                space.guest_rectangle.width,
            ),
            along(
                location.y,
                space.snapshot.height,
                space.guest_rectangle.y,
                space.guest_rectangle.height,
            ),
        ))
    }

    /// Map one SeedDesk scene-grid point back to the snapshot pixel containing
    /// it. Semantic inventory regions use this space; real VM input uses
    /// [`PointerLocation`].
    pub(super) fn location_for_scene_point(
        &self,
        scene_x: i64,
        scene_y: i64,
    ) -> Result<PointerLocation> {
        let scene_units_per_pixel = i64::from(SCENE_UNITS_PER_PIXEL);
        let space = self
            .outputs
            .iter()
            .find(|space| {
                let left = i64::from(space.guest_rectangle.x) * scene_units_per_pixel;
                let top = i64::from(space.guest_rectangle.y) * scene_units_per_pixel;
                let right = left + i64::from(space.guest_rectangle.width) * scene_units_per_pixel;
                let bottom = top + i64::from(space.guest_rectangle.height) * scene_units_per_pixel;
                scene_x >= left && scene_x < right && scene_y >= top && scene_y < bottom
            })
            .context("the semantic UI region is outside every visible output")?;
        let map = |point: i64, start: i32, logical: u32, snapshot: u32| -> Result<u32> {
            let offset = u64::try_from(point - i64::from(start) * scene_units_per_pixel)?;
            let extent = u64::from(logical) * u64::try_from(scene_units_per_pixel)?;
            let pixel = offset.saturating_mul(u64::from(snapshot)) / extent;
            Ok(u32::try_from(pixel)?.min(snapshot.saturating_sub(1)))
        };
        Ok(PointerLocation {
            output: space.output,
            x: map(
                scene_x,
                space.guest_rectangle.x,
                space.guest_rectangle.width,
                space.snapshot.width,
            )?,
            y: map(
                scene_y,
                space.guest_rectangle.y,
                space.guest_rectangle.height,
                space.snapshot.height,
            )?,
        })
    }

    pub(super) fn fields(&self, output: u32) -> Option<Value> {
        let space = self.output(output)?;
        let bounds = self.bounds?;
        Some(json!({
            "output": output,
            "name": space.name,
            "snapshot": {
                "width": space.snapshot.width,
                "height": space.snapshot.height,
            },
            "guest_rectangle": {
                "x": space.guest_rectangle.x,
                "y": space.guest_rectangle.y,
                "width": space.guest_rectangle.width,
                "height": space.guest_rectangle.height,
            },
            "combined_guest_bounds": {
                "x": bounds.x,
                "y": bounds.y,
                "width": bounds.width,
                "height": bounds.height,
            },
            "mapping": "snapshot_pixel_centres_to_guest_rectangle",
        }))
    }
}

pub(super) fn mapped_axis(
    local: u32,
    snapshot_extent: u32,
    rectangle_start: i64,
    rectangle_extent: u32,
    bounds_start: i64,
    bounds_extent: u64,
) -> Result<u64> {
    ensure!(
        local < snapshot_extent,
        "pointer coordinate is outside its snapshot grid"
    );
    ensure!(
        rectangle_start >= bounds_start,
        "output begins outside the pointer bounds"
    );
    let snapshot_extent = u128::from(snapshot_extent);
    let local = u128::from(local);
    let offset = u128::try_from(rectangle_start - bounds_start)?;
    let numerator = (offset * snapshot_extent * 2 + (local * 2 + 1) * u128::from(rectangle_extent))
        * u128::from(ABSOLUTE_AXIS_MAX);
    let denominator = snapshot_extent * 2 * u128::from(bounds_extent);
    Ok(u64::try_from(
        (numerator / denominator).min(u128::from(ABSOLUTE_AXIS_MAX)),
    )?)
}

pub(super) fn rectangles_overlap(left: PointerRectangle, right: PointerRectangle) -> bool {
    let left_x2 = i64::from(left.x) + i64::from(left.width);
    let left_y2 = i64::from(left.y) + i64::from(left.height);
    let right_x2 = i64::from(right.x) + i64::from(right.width);
    let right_y2 = i64::from(right.y) + i64::from(right.height);
    i64::from(left.x) < right_x2
        && i64::from(right.x) < left_x2
        && i64::from(left.y) < right_y2
        && i64::from(right.y) < left_y2
}

pub(super) fn outputs_touch(left: PointerRectangle, right: PointerRectangle) -> bool {
    let left_x2 = i64::from(left.x) + i64::from(left.width);
    let left_y2 = i64::from(left.y) + i64::from(left.height);
    let right_x2 = i64::from(right.x) + i64::from(right.width);
    let right_y2 = i64::from(right.y) + i64::from(right.height);
    let vertical_overlap = i64::from(left.y) < right_y2 && i64::from(right.y) < left_y2;
    let horizontal_overlap = i64::from(left.x) < right_x2 && i64::from(right.x) < left_x2;
    ((left_x2 == i64::from(right.x) || right_x2 == i64::from(left.x)) && vertical_overlap)
        || ((left_y2 == i64::from(right.y) || right_y2 == i64::from(left.y)) && horizontal_overlap)
}

pub(super) fn latest_wayland_socket(journal: &str) -> Result<PathBuf> {
    for line in journal.lines().rev() {
        let start = line
            .find("{\"timestamp\":")
            .or_else(|| line.find("{\"fields\":"));
        let Some(start) = start else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<Value>(&line[start..]) else {
            continue;
        };
        let Some(fields) = record.get("fields").and_then(Value::as_object) else {
            continue;
        };
        if fields.get("event").and_then(Value::as_str) != Some("wayland_socket_exposed") {
            continue;
        }
        let Some(path) = fields.get("path").and_then(Value::as_str) else {
            continue;
        };
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.starts_with("/run"),
            "the desktop advertised a Wayland socket outside /run"
        );
        ensure!(
            path.parent().is_some() && path.file_name().is_some(),
            "the desktop advertised an incomplete Wayland socket path"
        );
        return Ok(path);
    }
    bail!("the running desktop recorded no exposed Wayland socket")
}

/// Whether a guest program holds the pointer from the newest grant/release journal entry (false if
/// neither). Read from the caller's already-fetched journal rather than a separate query so the
/// answer is as fresh as the move state.
pub(super) fn pointer_is_held(journal: &str) -> bool {
    for line in journal.lines().rev() {
        let start = line
            .find("{\"timestamp\":")
            .or_else(|| line.find("{\"fields\":"));
        let Some(start) = start else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<Value>(&line[start..]) else {
            continue;
        };
        let Some(fields) = record.get("fields").and_then(Value::as_object) else {
            continue;
        };
        match fields.get("event").and_then(Value::as_str) {
            Some("pointer_constraint_granted") => return true,
            Some("pointer_constraint_released") => return false,
            _ => {}
        }
    }
    false
}
/// The immutable pieces a recording worker needs after the serial guest worker
/// has returned to accepting interactions.
#[derive(Clone)]
pub(super) struct ScreenCapture {
    pub(super) qemu_pid: u32,
    pub(super) qemu_start_ticks: u64,
    pub(super) qmp: PathBuf,
    pub(super) qmp_lock: std::sync::Arc<std::sync::Mutex<()>>,
    pub(super) work: PathBuf,
    pub(super) profile: VmProfile,
}
pub(super) fn validate_screen_output(profile: VmProfile, output: u32) -> Result<()> {
    let count = visible_output_count(profile);
    ensure!(
        output < count,
        "the {} profile has {count} inspectable output(s), so output {output} does not exist",
        profile.wire()
    );
    Ok(())
}
impl ScreenCapture {
    pub(super) fn qmp(&self, execute: &str, arguments: Value) -> Result<Value> {
        let _exchange = self
            .qmp_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        qmp_exchange(&self.qmp, execute, arguments).map_err(|error| {
            if emulator_identity_has_ended(self.qemu_pid, self.qemu_start_ticks) {
                anyhow::anyhow!(
                    "the guest's own emulator ended before answering {execute}; \
                     everything it wrote is retained"
                )
            } else {
                error
            }
        })
    }

    pub(super) fn screen_rgba(&self, output: u32) -> Result<(u32, u32, Vec<u8>)> {
        validate_screen_output(self.profile, output)?;
        // Separate observation workers may sample the same output. Their QMP
        // exchanges are serial, but each must own its file through decoding.
        let dump = self.work.join(format!(
            "screen-recording-{output}-{}.ppm",
            uuid::Uuid::new_v4().simple()
        ));
        struct RemoveFrame(PathBuf);
        impl Drop for RemoveFrame {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = RemoveFrame(dump.clone());
        self.qmp(
            "screendump",
            json!({"filename": dump, "device": format!("display{output}")}),
        )?;
        let bytes = fs::read(&dump)
            .with_context(|| format!("read the recorded guest screen dump {}", dump.display()))?;
        let _ = fs::remove_file(&dump);
        decode_ppm(&bytes)
    }

    pub(super) fn frame(&self, output: u32, started: Instant) -> Result<ScreenRecordingFrame> {
        let (source_width, source_height, rgba) = self.screen_rgba(output)?;
        // Completion time is the honest timestamp when this capture waited
        // behind an input exchange on the shared QMP boundary.
        let captured_ms = u64::try_from(seeddesk_core::clock::behaviour_since(started).as_millis())
            .unwrap_or(u64::MAX);
        let (width, height, rgba) = fit_recording_frame(
            source_width,
            source_height,
            rgba,
            MAX_SCREEN_RECORDING_WIDTH,
            MAX_SCREEN_RECORDING_HEIGHT,
        );
        Ok(ScreenRecordingFrame {
            captured_ms,
            source_width,
            source_height,
            width,
            height,
            rgba,
        })
    }
}
/// Decode a binary P6 PPM into RGBA, which is what the PNG encoder takes.
pub(super) fn decode_ppm(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut fields = Vec::new();
    let mut index = 0_usize;
    while fields.len() < 4 && index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'#' {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        let start = index;
        while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if start == index {
            break;
        }
        fields.push(String::from_utf8_lossy(&bytes[start..index]).into_owned());
    }
    ensure!(
        fields.len() == 4,
        "the guest screen dump has no complete header"
    );
    ensure!(
        fields[0] == "P6",
        "the guest screen dump is not a binary PPM"
    );
    let width: u32 = fields[1].parse().context("guest screen dump width")?;
    let height: u32 = fields[2].parse().context("guest screen dump height")?;
    ensure!(
        fields[3] == "255",
        "the guest screen dump does not use 8-bit samples"
    );
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_SCREEN_PIXELS,
        "the guest screen dump is {width}x{height}, which is outside the readable range"
    );
    // Exactly one whitespace byte separates the header from the samples.
    let pixels = bytes
        .get(index + 1..)
        .context("the guest screen dump has no pixels")?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(3))
        .context("the guest screen dump is too large to read")?;
    ensure!(
        pixels.len() >= expected,
        "the guest screen dump is truncated: {} of {expected} bytes",
        pixels.len()
    );
    let mut rgba = Vec::with_capacity(expected / 3 * 4);
    for pixel in pixels[..expected].as_chunks::<3>().0 {
        rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 0xff]);
    }
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_bridge::VmProfile;

    use std::path::Path;

    fn two_output_topology() -> PointerTopology {
        PointerTopology::from_report(
            VmProfile::Full,
            OutputPointerSpaceReport {
                schema: OUTPUT_POINTER_SPACE_SCHEMA,
                outputs: vec![
                    ReportedPointerOutput {
                        name: "card1-Virtual-1".to_owned(),
                        snapshot: PointerSize {
                            width: 640,
                            height: 400,
                        },
                        guest_rectangle: PointerRectangle {
                            x: 1_280,
                            y: 0,
                            width: 1_280,
                            height: 800,
                        },
                    },
                    ReportedPointerOutput {
                        name: "card0-Virtual-1".to_owned(),
                        snapshot: PointerSize {
                            width: 1_280,
                            height: 800,
                        },
                        guest_rectangle: PointerRectangle {
                            x: 0,
                            y: 0,
                            width: 1_280,
                            height: 800,
                        },
                    },
                ],
            },
        )
        .unwrap()
    }

    #[test]
    fn a_binary_ppm_becomes_opaque_rgba() {
        let mut dump = b"P6\n2 1\n255\n".to_vec();
        dump.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let (width, height, rgba) = decode_ppm(&dump).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn a_screen_dump_with_a_comment_and_extra_whitespace_still_reads() {
        let mut dump = b"P6\n# qemu\n2  1\n255\n".to_vec();
        dump.extend_from_slice(&[9, 9, 9, 8, 8, 8]);
        let (width, height, rgba) = decode_ppm(&dump).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba.len(), 8);
    }

    #[test]
    fn a_truncated_or_foreign_screen_dump_is_refused_rather_than_guessed_at() {
        assert!(decode_ppm(b"P3\n1 1\n255\n\x00\x00\x00").is_err());
        assert!(decode_ppm(b"P6\n2 2\n255\n\x00\x00\x00").is_err());
        assert!(decode_ppm(b"P6\n0 1\n255\n").is_err());
        assert!(decode_ppm(b"P6\n99999 99999\n255\n").is_err());
    }

    #[test]
    fn every_output_snapshot_pixel_maps_through_its_guest_rectangle() {
        let topology = two_output_topology();
        let primary_last = topology
            .axes(PointerLocation {
                output: 0,
                x: 1_279,
                y: 400,
            })
            .unwrap();
        let secondary_first = topology
            .axes(PointerLocation {
                output: 1,
                x: 0,
                y: 200,
            })
            .unwrap();
        assert!(primary_last.0 < ABSOLUTE_AXIS_MAX / 2);
        assert!(secondary_first.0 >= ABSOLUTE_AXIS_MAX / 2);
        assert!(
            primary_last.1.abs_diff(secondary_first.1) <= ABSOLUTE_AXIS_MAX / 800,
            "equivalent centres on differently scaled grids should land within one logical pixel"
        );
        assert_eq!(topology.outputs[0].output, 0);
        assert_eq!(topology.outputs[1].output, 1);
        assert_eq!(topology.outputs[1].snapshot.width, 640);
    }

    #[test]
    fn semantic_scene_points_map_back_to_the_right_scaled_output_pixel() {
        let topology = two_output_topology();
        assert_eq!(
            topology
                .location_for_scene_point(640 * 1024, 400 * 1024)
                .unwrap(),
            PointerLocation {
                output: 0,
                x: 640,
                y: 400,
            }
        );
        assert_eq!(
            topology
                .location_for_scene_point(1_920 * 1024, 400 * 1024)
                .unwrap(),
            PointerLocation {
                output: 1,
                x: 320,
                y: 200,
            },
            "the half-resolution snapshot still names the same desktop point"
        );
        assert!(topology.location_for_scene_point(-1, 10 * 1024).is_err());
        assert!(topology
            .location_for_scene_point(2_560 * 1024, 10 * 1024)
            .is_err());
    }

    #[test]
    fn absent_outputs_and_coordinates_outside_one_output_are_not_mapped() {
        let normal = PointerTopology::profile_row(
            VmProfile::Normal,
            PointerSize {
                width: 1_280,
                height: 800,
            },
        )
        .unwrap();
        assert!(normal.output(1).is_none());
        assert!(normal
            .axes(PointerLocation {
                output: 1,
                x: 0,
                y: 0,
            })
            .is_err());
        assert!(normal
            .axes(PointerLocation {
                output: 0,
                x: 1_280,
                y: 0,
            })
            .is_err());
        assert!(normal
            .axes(PointerLocation {
                output: 0,
                x: 0,
                y: 800,
            })
            .is_err());
    }

    #[test]
    fn the_newest_grant_or_release_says_whether_a_program_holds_the_pointer() {
        let granted =
            "prefix {\"fields\":{\"event\":\"pointer_constraint_granted\",\"held\":\"locked\"}}";
        let released =
            "prefix {\"fields\":{\"event\":\"pointer_constraint_released\",\"announced\":true}}";
        assert!(!pointer_is_held(""));
        assert!(!pointer_is_held("nothing structured here\n"));
        assert!(pointer_is_held(&format!("{released}\n{granted}\n")));
        assert!(!pointer_is_held(&format!("{granted}\n{released}\n")));
        // Everything between the pair belongs to the rest of the desktop and
        // must not be read as either of them.
        assert!(pointer_is_held(&format!(
            "{released}\n{granted}\nprefix {{\"fields\":{{\"event\":\"application_mapped\"}}}}\n"
        )));
    }

    #[test]
    fn the_newest_structured_event_names_the_public_wayland_socket() {
        let journal = concat!(
            "prefix {\"fields\":{\"event\":\"wayland_socket_exposed\",\"path\":\"/run/seeddesk/old\"}}\n",
            "ignored text\n",
            "prefix {\"timestamp\":\"now\",\"fields\":{\"event\":\"wayland_socket_exposed\",\"path\":\"/run/seeddesk/wayland-0\"}}\n",
        );
        assert_eq!(
            latest_wayland_socket(journal).unwrap(),
            Path::new("/run/seeddesk/wayland-0")
        );
        assert!(latest_wayland_socket(
            "{\"fields\":{\"event\":\"wayland_socket_exposed\",\"path\":\"/tmp/not-trusted\"}}"
        )
        .is_err());
    }
}
