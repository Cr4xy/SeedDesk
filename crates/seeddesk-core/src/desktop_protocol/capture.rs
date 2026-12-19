use super::*;

/// Native capture geometry uses signed pixel coordinates. This is a precision
/// boundary, not a workload budget; actual renderer allocation can fail sooner.
pub const MAX_CAPTURE_DEVICE_EXTENT: i32 = i32::MAX;
/// An RGBA Vec must be representable within Rust's isize-sized allocation.
pub const MAX_CAPTURE_DEVICE_PIXELS: i64 = (isize::MAX / 4) as i64;
/// Stream and still geometry have the same representability contract. The
/// broker bounds queued frames rather than the person's selected workload.
pub const MAX_CAPTURE_STREAM_PIXELS: i64 = MAX_CAPTURE_DEVICE_PIXELS;
/// A retained-source crop is a small pixel/thumbnail operation. It never
/// discloses an unbounded retained desktop through one service descriptor.
pub const MAX_NATIVE_CAPTURE_EXTENT: u32 = 256;
pub const MAX_NATIVE_CAPTURE_PIXELS: u64 = 256 * 256;

/// Device pixels in a top-down upright source raster (not logical coords or render target).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCaptureRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl NativeCaptureRegion {
    pub fn validate(self) -> Result<()> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_NATIVE_CAPTURE_EXTENT
            || self.height > MAX_NATIVE_CAPTURE_EXTENT
            || u64::from(self.width) * u64::from(self.height) > MAX_NATIVE_CAPTURE_PIXELS
            || self.x.checked_add(self.width).is_none()
            || self.y.checked_add(self.height).is_none()
        {
            bail!("a native capture crop exceeds its bounded pixel rectangle");
        }
        Ok(())
    }
}
pub const MIN_CAPTURE_FRAME_RATE: u32 = 1;
/// Env var giving the compositing GPU's render node (e.g. `/dev/dri/renderD128`), set by the broker
/// only for hardware-composed captures so encoders can reuse that GPU.
pub const CAPTURE_RENDER_NODE_ENV: &str = "SEEDDESK_CAPTURE_RENDER_NODE";
/// Deadlines use whole microseconds; higher rates would produce zero-length intervals.
pub const MAX_CAPTURE_FRAME_RATE: u32 = 1_000_000;
/// Must match scene_device_pixel rounding so far-edge scene rects never fall outside the buffer.
#[must_use]
pub fn capture_device_size(region: Rect, scale_percent: u32) -> (i32, i32) {
    let device = |logical: i32| {
        let scaled = (i64::from(logical) * i64::from(scale_percent) + 50) / 100;
        i32::try_from(scaled).unwrap_or(i32::MAX).max(1)
    };
    (device(region.width), device(region.height))
}

/// Largest whole scale where `region` fits within `pixel_budget` (capped at `preferred_percent`),
/// downscaling rather than refusing oversized captures. Returns only the scale; pixel dimensions
/// always come from `capture_device_size` so they cannot diverge.
#[must_use]
pub fn capture_fitting_scale(region: Rect, preferred_percent: u32, pixel_budget: i64) -> u32 {
    let width = i64::from(region.width).max(1);
    let height = i64::from(region.height).max(1);
    let extent = i64::from(MAX_CAPTURE_DEVICE_EXTENT) * 100;
    // Initial float-sqrt floor; rounding both dimensions can still exceed pixel_budget.
    let by_pixels = ((pixel_budget.max(1) as f64) / ((width * height) as f64)).sqrt() * 100.0;
    let by_pixels = if by_pixels >= i64::from(u32::MAX) as f64 {
        i64::from(u32::MAX)
    } else {
        by_pixels.floor() as i64
    };
    let chosen = (extent / width)
        .min(extent / height)
        .min(by_pixels)
        .min(i64::from(preferred_percent))
        .clamp(1, i64::from(u32::MAX));
    let mut chosen = u32::try_from(chosen).expect("a clamped scale fits its own type");
    while chosen > 1 {
        let (width, height) = capture_device_size(region, chosen);
        if i64::from(width) * i64::from(height) <= pixel_budget {
            break;
        }
        chosen -= 1;
    }
    chosen
}

/// Validates shared bounds (rectangle, in-flight-friendly buffer scale, frame rate). Deliberately
/// ignores whether any display covers `region`; only the broker knows live layout and revalidates
/// it.
pub fn validate_capture_stream(
    region: Rect,
    scale_percent: u32,
    frames_per_second: u32,
) -> Result<()> {
    if region.width <= 0
        || region.height <= 0
        || region.x.checked_add(region.width).is_none()
        || region.y.checked_add(region.height).is_none()
    {
        bail!(
            "capture stream region {}x{} at {},{} is not a real rectangle",
            region.width,
            region.height,
            region.x,
            region.y
        );
    }
    if !(MIN_CAPTURE_FRAME_RATE..=MAX_CAPTURE_FRAME_RATE).contains(&frames_per_second) {
        bail!(
            "a capture stream runs at {MIN_CAPTURE_FRAME_RATE} to {MAX_CAPTURE_FRAME_RATE} frames \
             a second, not {frames_per_second}"
        );
    }
    if scale_percent == 0 {
        bail!("a capture stream composes at a positive render scale, not zero");
    }
    let extent = |logical: i32| {
        let pixels = (i64::from(logical) * i64::from(scale_percent) + 50) / 100;
        i32::try_from(pixels.max(1)).context("capture geometry exceeds native pixel precision")
    };
    let width = extent(region.width)?;
    let height = extent(region.height)?;
    if i64::from(width) * i64::from(height) > MAX_CAPTURE_STREAM_PIXELS {
        bail!("capture RGBA bytes exceed allocation precision");
    }
    Ok(())
}
/// Closed set of capturable renderer sources: monitors pin connector identity against hotplug
/// swaps, and windows pin canonical IDs to exclude overlapping clients. Resizes fit the negotiated
/// canvas; destroying the source revokes the stream rather than rebinding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopCaptureSource {
    DesktopRegion {
        region: Rect,
    },
    Monitor {
        display: String,
        region: Rect,
    },
    Window {
        window: u64,
        region: Rect,
        /// Popups belonging to this exact window may be included, clipped to
        /// the selected fixed canvas.  No popup from another window is ever a
        /// candidate.
        include_popups: bool,
        /// Generation-drawn chrome belonging to this window.  Every element
        /// must fit wholly inside `region`; the broker treats it as pixels to
        /// compose, never as window or portal policy.
        chrome: Vec<SolidSceneElement>,
    },
}

impl DesktopCaptureSource {
    #[must_use]
    pub const fn region(&self) -> Rect {
        match self {
            Self::DesktopRegion { region }
            | Self::Monitor { region, .. }
            | Self::Window { region, .. } => *region,
        }
    }

    /// Returns the access boundary echoed during generation migration. Deliberately omits `chrome`
    /// (already broker-owned) so a replacement generation cannot rewrite canonical window, canvas,
    /// or popup policy.
    #[must_use]
    pub fn identity(&self) -> DesktopCaptureSourceIdentity {
        match self {
            Self::DesktopRegion { region } => {
                DesktopCaptureSourceIdentity::DesktopRegion { region: *region }
            }
            Self::Monitor { display, region } => DesktopCaptureSourceIdentity::Monitor {
                display: display.clone(),
                region: *region,
            },
            Self::Window {
                window,
                region,
                include_popups,
                ..
            } => DesktopCaptureSourceIdentity::Window {
                window: *window,
                region: *region,
                include_popups: *include_popups,
            },
        }
    }

    /// Recorder-facing alias for `region()`: a captured window may move, but the initially selected
    /// region keeps fixing raw frame dimensions.
    #[must_use]
    pub const fn initial_region(&self) -> Rect {
        self.region()
    }
}

/// Canonical access boundary returned with active streams during generation migration to prove a
/// reload kept the same source; contains only identity and geometry, never pixels, thumbnails,
/// titles, or chrome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopCaptureSourceIdentity {
    DesktopRegion {
        region: Rect,
    },
    Monitor {
        display: String,
        region: Rect,
    },
    Window {
        window: u64,
        region: Rect,
        include_popups: bool,
    },
}

/// Whether a capture contains the desktop pointer as ordinary pixels.
/// Metadata cursors are absent because SeedDesk advertises no metadata mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopCaptureCursorMode {
    Hidden,
    Embedded,
}

/// Destination for raw top-down RGBA frames: either a registered app or the single fd from a
/// pending service request, transferred into the bounded capture writer without the broker parsing
/// the service protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "destination", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopCaptureDestination {
    RegisteredApplication {
        application_id: String,
        parameters: BTreeMap<String, Vec<u8>>,
    },
    ServiceDescriptor {
        request: u64,
    },
}

pub use seeddesk_service_wire::application_instance::DesktopApplicationInstance;

/// Broker's live capture state; UI reads duration from here rather than its own clock so a desktop
/// reload mid-recording still shows true elapsed length.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCapture {
    /// The handle the generation named this stream by when it started it.
    pub capture: u64,
    /// Device pixels of one frame, which is [`capture_device_size`] of the
    /// region and scale the stream was started with.
    pub width: u32,
    pub height: u32,
    pub frames_per_second: u32,
    pub source: DesktopCaptureSourceIdentity,
    pub cursor_mode: DesktopCaptureCursorMode,
    pub scale_percent: u32,
    /// Present only when the stream is a capability granted to one exact
    /// application instance. SeedDesk's local recorder has no such owner.
    pub application_instance: Option<DesktopApplicationInstance>,
    /// Frames delivered so far, including duplicated fallback frames; frames / rate = duration.
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopCaptureAudioSource {
    Microphone,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCaptureAudioLoss {
    pub source: DesktopCaptureAudioSource,
    /// First missing audio sample, measured from recording consent.
    pub from_millis: u64,
}

/// Whether the frame stream and its consuming helper completed successfully.
/// Audio-loss details travel separately so usable video can still be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopCaptureOutcome {
    /// Every composed frame reached the consuming program, and that program
    /// ended successfully once the stream was closed.
    Completed,
    /// The stream ended without that being true: no frame could be composed,
    /// the program consuming them stopped reading, or it exited badly.
    Failed,
    /// The helper kept its working media for recovery.
    Kept { reason: CaptureFinishFailure },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFinishFailure {
    Storage,
    Permission,
    RecoveryRecord,
    Stalled,
    Media,
    Other,
}

/// Bounded, content-free recorder reports, sharing stdout with audio loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "recording", rename_all = "snake_case", deny_unknown_fields)]
pub enum CaptureFinishStatus {
    /// Every opted-in sound reader of this recording has exited; what remains is
    /// finishing the file from private scratch data.
    SourcesClosed,
    Progress {
        sequence: u64,
    },
    Kept {
        reason: CaptureFinishFailure,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn capture_region(x: u32, y: u32, width: u32, height: u32) -> NativeCaptureRegion {
        NativeCaptureRegion {
            x,
            y,
            width,
            height,
        }
    }

    #[track_caller]
    fn roundtrip_str<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
    ) -> String {
        let encoded = serde_json::to_string(value).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&encoded).unwrap(), value);
        encoded
    }

    #[test]
    fn capture_regions_streams_fitting_scale_and_migration_ownership() {
        capture_region(0, 0, 256, 256).validate().unwrap();
        capture_region(u32::MAX - 256, u32::MAX - 256, 256, 256)
            .validate()
            .unwrap();
        for bad in [
            capture_region(0, 0, 0, 256),
            capture_region(0, 0, 256, 0),
            capture_region(0, 0, 257, 256),
            capture_region(0, 0, 256, 257),
            capture_region(u32::MAX, 0, 256, 256),
            capture_region(0, u32::MAX, 256, 256),
        ] {
            assert!(bad.validate().is_err());
        }

        let region = rect(0, 0, 1920, 1080);
        for (r, scale, fps, ok) in [
            (region, 100, 30, true),
            (region, 100, MIN_CAPTURE_FRAME_RATE, true),
            (region, 100, MAX_CAPTURE_FRAME_RATE, true),
            (region, 100, 0, false),
            (region, 100, MAX_CAPTURE_FRAME_RATE + 1, false),
            (region, 0, 30, false),
            (rect(0, 0, 0, 1080), 100, 30, false),
            (rect(0, 0, 1920, -1), 100, 30, false),
            (rect(i32::MAX, 0, 1920, 1080), 100, 30, false),
            (rect(0, 0, 16385, 9000), 100, 240, true),
            (rect(0, 0, i32::MAX, i32::MAX), 100, 30, false),
            (region, u32::MAX, 30, false),
        ] {
            assert_eq!(validate_capture_stream(r, scale, fps).is_ok(), ok);
        }

        let wide = rect(0, 0, 4000, 2560);
        let canvas_pixels = 9 * 1024 * 1024;
        assert_eq!(capture_device_size(wide, 96), (3840, 2458));
        assert_eq!(capture_fitting_scale(wide, 100, canvas_pixels), 95);
        validate_capture_stream(wide, 100, 120).unwrap();
        let (w95, h95) = capture_device_size(wide, 95);
        let (w96, h96) = capture_device_size(wide, 96);
        assert!(
            i64::from(w95) * i64::from(h95) <= canvas_pixels
                && i64::from(w96) * i64::from(h96) > canvas_pixels
        );

        let stream = DesktopCapture {
            capture: 3,
            width: 1920,
            height: 1080,
            frames_per_second: 30,
            source: DesktopCaptureSourceIdentity::DesktopRegion { region },
            cursor_mode: DesktopCaptureCursorMode::Embedded,
            scale_percent: 100,
            application_instance: None,
            frames: 90,
        };
        let mut before = state();
        before.captures = vec![stream.clone()];
        validate_migration(&before, &before).unwrap();
        for invalid in [
            Vec::new(),
            vec![stream.clone(), stream.clone()],
            vec![DesktopCapture {
                source: DesktopCaptureSourceIdentity::Window {
                    window: 9,
                    region,
                    include_popups: true,
                },
                ..stream.clone()
            }],
            vec![DesktopCapture {
                application_instance: Some(DesktopApplicationInstance::Launch { serial: 4 }),
                ..stream.clone()
            }],
            vec![DesktopCapture {
                frames: 900,
                ..stream
            }],
        ] {
            let mut after = before.clone();
            after.captures = invalid;
            assert!(validate_migration(&before, &after).is_err());
        }
    }

    #[test]
    fn capture_actions_events_and_background_jobs_round_trip() {
        let held = DesktopAction::CaptureHeldImage {
            capture: 7,
            frame: 9,
            output: "source".into(),
            region: capture_region(8, 6, 1, 1),
            request: 11,
            format: ClipboardImageFormat::Png,
        };
        let mut encoded = serde_json::to_value(&held).unwrap();
        assert_eq!(encoded["action"], "capture_held_image");
        assert_eq!(
            serde_json::from_value::<DesktopAction>(encoded.clone()).unwrap(),
            held
        );
        encoded["region"]["scale"] = serde_json::json!(125);
        assert!(serde_json::from_value::<DesktopAction>(encoded).is_err());

        let start = DesktopAction::StartDesktopCapture {
            capture: 7,
            application_id: "screen-recorder".into(),
            parameters: BTreeMap::from([("frame-size".into(), b"1920x1080".to_vec())]),
            source: DesktopCaptureSource::DesktopRegion {
                region: rect(0, 0, 1920, 1080),
            },
            scale_percent: 100,
            frames_per_second: 30,
        };
        assert!(roundtrip_str(&start).contains("\"action\":\"start_desktop_capture\""));
        roundtrip_str(&DesktopAction::StopDesktopCapture { capture: 7 });
        let ended = DesktopEvent::DesktopCaptureEnded {
            audio_lost: vec![DesktopCaptureAudioLoss {
                source: DesktopCaptureAudioSource::Microphone,
                from_millis: 3125,
            }],
            capture: 7,
            frames: 210,
            outcome: DesktopCaptureOutcome::Completed,
        };
        assert_eq!(ended.kind(), "desktop_capture_ended");
        roundtrip_str(&ended);

        let win_src = DesktopCaptureSource::Window {
            window: 41,
            region: rect(90, 70, 800, 600),
            include_popups: true,
            chrome: Vec::new(),
        };
        assert_eq!(win_src.initial_region().width, 800);
        roundtrip_str(&win_src);
        for (ms, ok) in [
            (MIN_BACKGROUND_JOB_TIMEOUT_MILLIS, true),
            (MAX_BACKGROUND_JOB_TIMEOUT_MILLIS, true),
            (0, false),
            (MIN_BACKGROUND_JOB_TIMEOUT_MILLIS - 1, false),
            (MAX_BACKGROUND_JOB_TIMEOUT_MILLIS + 1, false),
        ] {
            assert_eq!(validate_background_job_timeout(ms).is_ok(), ok);
        }
        roundtrip_str(&DesktopAction::StartBackgroundJob {
            job: 12,
            application_id: "media-helper".into(),
            parameters: BTreeMap::from([("opaque-input".into(), b"one value".to_vec())]),
            timeout_millis: MIN_BACKGROUND_JOB_TIMEOUT_MILLIS,
        });
        let job_end = DesktopEvent::BackgroundJobEnded {
            job: 12,
            outcome: BackgroundJobOutcome::TimedOut,
        };
        assert_eq!(job_end.kind(), "background_job_ended");
        roundtrip_str(&job_end);
    }

    #[test]
    fn capture_finish_status_round_trips_with_exact_wire_tags() {
        assert_eq!(
            roundtrip_str(&CaptureFinishStatus::SourcesClosed),
            "{\"recording\":\"sources_closed\"}"
        );
        assert_eq!(
            roundtrip_str(&CaptureFinishStatus::Progress { sequence: 3 }),
            "{\"recording\":\"progress\",\"sequence\":3}"
        );
        assert_eq!(
            roundtrip_str(&CaptureFinishStatus::Kept {
                reason: CaptureFinishFailure::Storage,
            }),
            "{\"recording\":\"kept\",\"reason\":\"storage\"}"
        );
    }
}
