//! The H.264 encoder this host's FFmpeg can run, and each encoder's options.
//!
//! The broker names the render node of the GPU that composes the capture.
//! When FFmpeg offers that GPU's own H.264 encoder (NVENC on NVIDIA's driver,
//! VAAPI or Quick Sync on Intel, VAAPI on every other driver) and the encoder
//! encodes a few frames of the recording's own shape and options there, the
//! recording is encoded on the GPU. Otherwise it is encoded in software. Not
//! every FFmpeg build offers libx264: Fedora's ffmpeg-free is built without
//! it and links OpenH264 instead. The recorder asks the FFmpeg it runs which
//! encoders it has and maps the quality target onto that encoder's own
//! options. Every encoder receives the same BT.709 frames from the software
//! conversion and writes H.264 with the colour declaration the caller passes
//! as stream options.

use super::*;

/// How long a GPU encoder may take over its probe. A wedged driver must not
/// hold up the recording's start for longer than this.
const PROBE_LIMIT: Duration = Duration::from_secs(5);
const ENCODER_PROBE: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("recorder.encoder_probe");
/// Enough frames for a GPU encoder's reordering and flush to run, not only
/// its first picture.
const PROBE_FRAMES: &str = "3";
const NVIDIA: &str = "0x10de";
const INTEL: &str = "0x8086";

/// The GPU composing a capture, as the encoders that run on it name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Gpu {
    /// `n` in `/dev/dri/renderD<n>`.
    render_node: u32,
    maker: Maker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Maker {
    /// NVIDIA's own driver. NVENC names its GPUs by CUDA device ordinal,
    /// which [`media_command`] has CUDA count in PCI bus order.
    Nvidia {
        cuda_device: u32,
    },
    Intel,
    /// AMD, NVIDIA under another driver, and every other maker: VAAPI is the
    /// encoding interface their drivers share.
    Other,
}

impl Gpu {
    /// The GPU the broker named for this capture, if it named a valid one.
    pub(super) fn from_environment() -> Option<Self> {
        let node = env::var_os(seeddesk::desktop_protocol::CAPTURE_RENDER_NODE_ENV)?;
        Self::described(Path::new("/sys"), render_node_number(&node)?)
    }

    /// The render node's maker from its PCI vendor in `sys`, and for
    /// NVIDIA's own driver its CUDA ordinal. A device that is not on PCI is
    /// still a GPU VAAPI may encode on.
    fn described(sys: &Path, render_node: u32) -> Option<Self> {
        let device =
            fs::canonicalize(sys.join(format!("class/drm/renderD{render_node}/device"))).ok()?;
        let maker = match attribute(&device, "vendor").as_deref() {
            Some(INTEL) => Maker::Intel,
            Some(NVIDIA) => cuda_device(sys, &device)
                .map_or(Maker::Other, |cuda_device| Maker::Nvidia { cuda_device }),
            _ => Maker::Other,
        };
        Some(Self { render_node, maker })
    }
}

#[cfg(test)]
impl Gpu {
    pub(super) const fn other(render_node: u32) -> Self {
        Self {
            render_node,
            maker: Maker::Other,
        }
    }

    pub(super) const fn nvidia(render_node: u32, cuda_device: u32) -> Self {
        Self {
            render_node,
            maker: Maker::Nvidia { cuda_device },
        }
    }
}

fn render_node_number(path: &OsStr) -> Option<u32> {
    let digits = path.to_str()?.strip_prefix("/dev/dri/renderD")?;
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn attribute(device: &Path, name: &str) -> Option<String> {
    fs::read_to_string(device.join(name))
        .ok()
        .map(|text| text.trim().to_owned())
}

/// CUDA counts the display controllers NVIDIA's driver drives; in PCI bus
/// order, `device`'s place among them.
fn cuda_device(sys: &Path, device: &Path) -> Option<u32> {
    let address = device.file_name()?;
    let mut driven = fs::read_dir(sys.join("bus/pci/devices"))
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            let path = entry.path();
            attribute(&path, "vendor").as_deref() == Some(NVIDIA)
                && attribute(&path, "class").is_some_and(|class| class.starts_with("0x03"))
                && fs::read_link(path.join("driver"))
                    .is_ok_and(|driver| driver.file_name() == Some(OsStr::new("nvidia")))
        })
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    driven.sort();
    let ordinal = driven.iter().position(|name| name == address)?;
    u32::try_from(ordinal).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum H264Encoder {
    Nvenc { cuda_device: u32 },
    Vaapi { render_node: u32 },
    Qsv { render_node: u32 },
    X264,
    OpenH264,
}

/// What a recording asks of its encoder, which a GPU encoder's probe encodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) width: u64,
    pub(super) height: u64,
    pub(super) frame_rate: u64,
    pub(super) quantizer: u32,
    pub(super) x264_preset: &'static str,
}

/// The encoder a recording starts with, and the software encoder that takes
/// over if a GPU encoder fails while the recording starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) encoder: H264Encoder,
    pub(super) fallback: Option<H264Encoder>,
}

impl H264Encoder {
    /// The software encoders, in order of preference.
    const SOFTWARE: [Self; 2] = [Self::X264, Self::OpenH264];

    /// `gpu`'s own encoders, in order of preference. On Intel VAAPI comes
    /// first: Intel's media driver serves both, and Quick Sync needs a
    /// runtime of its own besides.
    fn on(gpu: Gpu) -> Vec<Self> {
        let render_node = gpu.render_node;
        match gpu.maker {
            Maker::Nvidia { cuda_device } => vec![Self::Nvenc { cuda_device }],
            Maker::Intel => vec![Self::Vaapi { render_node }, Self::Qsv { render_node }],
            Maker::Other => vec![Self::Vaapi { render_node }],
        }
    }

    pub(super) fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc { .. } => "h264_nvenc",
            Self::Vaapi { .. } => "h264_vaapi",
            Self::Qsv { .. } => "h264_qsv",
            Self::X264 => "libx264",
            Self::OpenH264 => "libopenh264",
        }
    }

    pub(super) fn on_gpu(self) -> bool {
        matches!(
            self,
            Self::Nvenc { .. } | Self::Vaapi { .. } | Self::Qsv { .. }
        )
    }

    /// Asks the recorder's own FFmpeg which encoders it was built with, and
    /// tries each candidate whose start is in doubt.
    pub(super) fn detect(gpu: Option<Gpu>, target: Target) -> Result<Choice> {
        Self::detect_with(gpu, "", |encoder| encoder.starts(target))
    }

    pub(super) fn detect_with(
        gpu: Option<Gpu>,
        offered: &str,
        starts: impl Fn(Self) -> bool,
    ) -> Result<Choice> {
        let listing = media_command(FFMPEG)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-encoders",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .context("run FFmpeg to list its encoders")?;
        if !listing.status.success() {
            bail!("FFmpeg could not list its encoders");
        }
        let listing = format!("{}{offered}", String::from_utf8_lossy(&listing.stdout));
        Self::choose(&listing, gpu, starts)
            .ok_or_else(|| classified(RecordingFailure::NoH264Encoder))
    }

    /// Returns the first offered GPU encoder that starts, else the preferred offered software
    /// encoder (testing start only when in doubt).
    /// GPU choices pair with that software encoder as fallback.
    pub(super) fn choose(
        listing: &str,
        gpu: Option<Gpu>,
        starts: impl Fn(Self) -> bool,
    ) -> Option<Choice> {
        let offered = |encoder: &Self| offers_video_encoder(listing, encoder.ffmpeg_name());
        let hardware = gpu
            .into_iter()
            .flat_map(Self::on)
            .filter(offered)
            .find(|encoder| starts(*encoder));
        let software = Self::SOFTWARE
            .into_iter()
            .filter(offered)
            .find(|encoder| !encoder.may_be_placeholder() || starts(*encoder));
        match hardware {
            Some(encoder) => Some(Choice {
                encoder,
                fallback: software,
            }),
            None => software.map(|encoder| Choice {
                encoder,
                fallback: None,
            }),
        }
    }

    /// Fedora's noopenh264 placeholder appears in ffmpeg -encoders; only encoding a frame
    /// distinguishes it.
    fn may_be_placeholder(self) -> bool {
        self == Self::OpenH264
    }

    /// Probes GPU encoders with a few frames using the recording's shape, filters, and options into
    /// a BT.709 MP4, because FFmpeg lists GPU encoders even when the host GPU/driver cannot run
    /// them at that size.
    /// OpenH264 encodes one small frame to distinguish the real library from a placeholder.
    pub(super) fn starts(self, target: Target) -> bool {
        if self.on_gpu() {
            return self.encodes_probe(target).unwrap_or(false);
        }
        media_command(FFMPEG)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=16x16:r=1",
                "-frames:v",
                "1",
            ])
            .args(self.arguments(23, "medium"))
            .args(["-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn encodes_probe(self, target: Target) -> Result<bool> {
        let output = memory_file()?;
        let slot = SlotRange::RECORDING_FILES.slot(0)?;
        let mut probe = self.probe_command(target);
        probe
            .inherit(output.as_fd(), slot)
            .arg(ChildValue::path(slot));
        let mut probe = probe.prepare()?;
        probe
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = probe.spawn()?;
        let status = match seeddesk_wait::child_exit(&mut child, &ENCODER_PROBE.within(PROBE_LIMIT))
        {
            Ok(Some(status)) => status,
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                outcome?;
                return Ok(false);
            }
        };
        Ok(status.success()
            && probed_video_file_quietly(&output)
                .is_some_and(|probe| probe.color == VideoColor::Bt709))
    }

    /// The probe's FFmpeg, short of the output it writes to: a recording's
    /// own frame conversion, upload, colour declaration and encoder options,
    /// at the recording's own size and rate.
    fn probe_command(self, target: Target) -> ChildCommand<'static> {
        let mut probe = launch_of(&media_command(FFMPEG));
        probe
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!(
                "color=c=black:s={}x{}:r={}",
                target.width, target.height, target.frame_rate
            ))
            .args(["-frames:v", PROBE_FRAMES, "-vf"])
            .arg(self.video_filter(&video_filter(target.frame_rate)))
            .args(VIDEO_COLOR_ARGUMENTS)
            .args(self.arguments(target.quantizer, target.x264_preset))
            .args(["-an", "-f", "mp4", "-y"]);
        probe
    }

    /// Appends VAAPI NV12 surface upload after `filter`'s software BT.709 conversion; repacking and
    /// uploading planes alters neither samples nor colour tags.
    /// Every other encoder takes `filter`'s frames unchanged.
    pub(super) fn video_filter(self, filter: &str) -> String {
        match self {
            Self::Vaapi { .. } => format!("{filter},format=nv12,hwupload"),
            _ => filter.to_owned(),
        }
    }

    /// 0-51 quantizer maps to x264 CRF and OpenH264/GPU QP (GPU keeps >= x264 quality in larger
    /// files); QSV uses x264 presets, NVENC maps 7 presets to its middle 3, and OpenH264 has no
    /// presets and never skips frames.
    /// OpenH264 encodes Constrained Baseline and NVENC Main unless asked for High; global device
    /// options work anywhere in FFmpeg args.
    pub(super) fn arguments(self, quantizer: u32, x264_preset: &str) -> Vec<String> {
        let quantizer = quantizer.to_string();
        let device = |render_node: u32| format!("/dev/dri/renderD{render_node}");
        match self {
            Self::X264 => owned(&[
                "-c:v",
                "libx264",
                "-preset",
                x264_preset,
                "-crf",
                &quantizer,
                "-pix_fmt",
                "yuv420p",
            ]),
            Self::OpenH264 => owned(&[
                "-c:v",
                "libopenh264",
                "-profile:v",
                "high",
                "-rc_mode",
                "quality",
                "-qmin",
                &quantizer,
                "-qmax",
                &quantizer,
                "-allow_skip_frames",
                "0",
                "-pix_fmt",
                "yuv420p",
            ]),
            Self::Nvenc { cuda_device } => owned(&[
                "-c:v",
                "h264_nvenc",
                "-gpu",
                &cuda_device.to_string(),
                "-preset",
                match x264_preset {
                    "slow" => "p5",
                    "medium" => "p4",
                    _ => "p3",
                },
                "-rc",
                "constqp",
                "-qp",
                &quantizer,
                "-profile:v",
                "high",
                "-pix_fmt",
                "yuv420p",
            ]),
            Self::Vaapi { render_node } => owned(&[
                "-vaapi_device",
                &device(render_node),
                "-c:v",
                "h264_vaapi",
                "-rc_mode",
                "CQP",
                "-qp",
                &quantizer,
                "-profile:v",
                "high",
            ]),
            Self::Qsv { render_node } => owned(&[
                "-init_hw_device",
                &format!("qsv=qsv:hw_any,child_device={}", device(render_node)),
                "-c:v",
                "h264_qsv",
                "-preset",
                x264_preset,
                "-q:v",
                &quantizer,
                "-profile:v",
                "high",
                "-pix_fmt",
                "nv12",
            ]),
        }
    }

    pub(super) fn needs_frame_padding(self, width: u64, height: u64) -> bool {
        self == Self::OpenH264 && (width / 2 * 2 < 16 || height / 2 * 2 < 16)
    }

    /// OpenH264 requires at least one complete macroblock: keep the even visible size via H.264
    /// crop rather than scaling pixels or rejecting small selections.
    /// A stream-copy remux must also refresh MP4 track dimensions before publication.
    pub(super) fn frame_arguments(self, width: u64, height: u64, filter: &str) -> Vec<String> {
        if !self.needs_frame_padding(width, height) {
            return vec!["-vf".into(), self.video_filter(filter)];
        }
        let (width, height) = (width / 2 * 2, height / 2 * 2);
        vec![
            "-vf".into(),
            format!("{filter},pad=w='max(iw,16)':h='max(ih,16)'"),
            "-bsf:v".into(),
            format!(
                "h264_metadata=crop_right={}:crop_bottom={}",
                width.div_ceil(16) * 16 - width,
                height.div_ceil(16) * 16 - height,
            ),
        ]
    }
}

fn owned(arguments: &[&str]) -> Vec<String> {
    arguments.iter().copied().map(str::to_owned).collect()
}

/// An anonymous file in memory for a probe's MP4, which FFmpeg reopens
/// through its slot.
fn memory_file() -> io::Result<File> {
    // SAFETY: the name is NUL-terminated and outlives the call.
    let descriptor =
        unsafe { libc::memfd_create(c"seeddesk-encoder-probe".as_ptr(), libc::MFD_CLOEXEC) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: memfd_create returned a new descriptor that nothing else owns.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

/// The software encoder the host FFmpeg offers, for fixtures that encode
/// real video wherever they run.
#[cfg(test)]
pub(super) fn host() -> H264Encoder {
    static HOST: std::sync::OnceLock<H264Encoder> = std::sync::OnceLock::new();
    *HOST.get_or_init(|| {
        H264Encoder::detect(None, TEST_TARGET)
            .expect("the host FFmpeg offers an H.264 encoder")
            .encoder
    })
}

#[cfg(test)]
pub(super) const TEST_TARGET: Target = Target {
    width: 16,
    height: 16,
    frame_rate: 30,
    quantizer: 23,
    x264_preset: "medium",
};

/// Encoder lines read `<flags> <name> <description>`, video flags leading
/// with `V`; the legend above them reads `<flags> = <meaning>`.
fn offers_video_encoder(listing: &str, name: &str) -> bool {
    listing.lines().any(|line| {
        let mut fields = line.split_whitespace();
        matches!(
            (fields.next(), fields.next()),
            (Some(flags), Some(candidate)) if flags.starts_with('V') && candidate == name
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The legend and H.264 lines of `ffmpeg -hide_banner -encoders` from
    /// FFmpeg 6.1 built with libx264, as on Ubuntu 24.04 and Mint 22.
    const X264_LISTING: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ..S... = Slice-level multithreading
 ...X.. = Codec is experimental
 ....B. = Supports draw_horiz_band
 .....D = Supports direct rendering method 1
 ------
 V....D apng                 APNG (Animated Portable Network Graphics) image
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V....D libx264rgb           libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 RGB (codec h264)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V..... h264_qsv             H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (Intel Quick Sync Video acceleration) (codec h264)
 V..... h264_v4l2m2m         V4L2 mem2mem H.264 encoder wrapper (codec h264)
 V....D h264_vaapi           H.264/AVC (VAAPI) (codec h264)
 A....D aac                  AAC (Advanced Audio Coding)
";

    /// The same lines from an FFmpeg built with OpenH264 and without
    /// libx264, as Fedora's ffmpeg-free is.
    const OPENH264_LISTING: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ..S... = Slice-level multithreading
 ...X.. = Codec is experimental
 ....B. = Supports draw_horiz_band
 .....D = Supports direct rendering method 1
 ------
 V....D apng                 APNG (Animated Portable Network Graphics) image
 V....D libopenh264          OpenH264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V..... h264_v4l2m2m         V4L2 mem2mem H.264 encoder wrapper (codec h264)
 V....D h264_vaapi           H.264/AVC (VAAPI) (codec h264)
 A....D aac                  AAC (Advanced Audio Coding)
";

    const AMD: Gpu = Gpu::other(129);
    const INTEL_GPU: Gpu = Gpu {
        render_node: 128,
        maker: Maker::Intel,
    };
    const NVIDIA_GPU: Gpu = Gpu::nvidia(130, 1);

    fn software(encoder: H264Encoder) -> Option<Choice> {
        Some(Choice {
            encoder,
            fallback: None,
        })
    }

    /// `choose` with `outcomes` as the probe answers, and the encoders it
    /// asked about in the order it asked.
    fn chosen(
        listing: &str,
        gpu: Option<Gpu>,
        outcomes: &[(H264Encoder, bool)],
    ) -> (Option<Choice>, Vec<H264Encoder>) {
        let tried = std::cell::RefCell::new(Vec::new());
        let choice = H264Encoder::choose(listing, gpu, |encoder| {
            tried.borrow_mut().push(encoder);
            outcomes
                .iter()
                .find(|(candidate, _)| *candidate == encoder)
                .is_some_and(|(_, starts)| *starts)
        });
        (choice, tried.into_inner())
    }

    #[test]
    fn libx264_is_chosen_where_ffmpeg_offers_it_and_openh264_otherwise() {
        assert_eq!(
            H264Encoder::choose(X264_LISTING, None, |_| true),
            software(H264Encoder::X264)
        );
        assert_eq!(
            H264Encoder::choose(OPENH264_LISTING, None, |_| true),
            software(H264Encoder::OpenH264)
        );
        let both = X264_LISTING.replace(
            " V....D h264_nvenc",
            " V....D libopenh264          OpenH264 H.264 (codec h264)\n V....D h264_nvenc",
        );
        assert_eq!(
            H264Encoder::choose(&both, None, |_| true),
            software(H264Encoder::X264)
        );
    }

    #[test]
    fn only_an_openh264_that_starts_is_chosen_and_libx264_is_never_tried() {
        let (choice, tried) = chosen(OPENH264_LISTING, None, &[]);
        assert_eq!(choice, None);
        assert_eq!(tried, [H264Encoder::OpenH264]);
        let (choice, tried) = chosen(X264_LISTING, None, &[]);
        assert_eq!(choice, software(H264Encoder::X264));
        assert!(tried.is_empty());
    }

    #[test]
    fn a_gpu_encoder_is_chosen_only_once_it_starts_with_software_behind_it() {
        let vaapi = H264Encoder::Vaapi { render_node: 129 };
        let (choice, tried) = chosen(X264_LISTING, Some(AMD), &[(vaapi, true)]);
        assert_eq!(
            choice,
            Some(Choice {
                encoder: vaapi,
                fallback: Some(H264Encoder::X264)
            })
        );
        assert_eq!(tried, [vaapi]);

        // Intel's VAAPI comes first; Quick Sync stands behind it.
        let intel_vaapi = H264Encoder::Vaapi { render_node: 128 };
        let qsv = H264Encoder::Qsv { render_node: 128 };
        let (choice, tried) = chosen(X264_LISTING, Some(INTEL_GPU), &[(qsv, true)]);
        assert_eq!(choice.map(|choice| choice.encoder), Some(qsv));
        assert_eq!(tried, [intel_vaapi, qsv]);

        let nvenc = H264Encoder::Nvenc { cuda_device: 1 };
        let (choice, tried) = chosen(X264_LISTING, Some(NVIDIA_GPU), &[(nvenc, true)]);
        assert_eq!(choice.map(|choice| choice.encoder), Some(nvenc));
        assert_eq!(tried, [nvenc]);
    }

    #[test]
    fn a_gpu_encoder_that_fails_its_probe_or_is_not_offered_leaves_software() {
        for gpu in [AMD, INTEL_GPU, NVIDIA_GPU] {
            let (choice, tried) = chosen(X264_LISTING, Some(gpu), &[]);
            assert_eq!(choice, software(H264Encoder::X264));
            assert_eq!(tried, H264Encoder::on(gpu));
        }
        // Fedora's ffmpeg-free offers VAAPI and no NVENC: NVIDIA's encoder is
        // never tried, and OpenH264 is tried as ever.
        let (choice, tried) = chosen(
            OPENH264_LISTING,
            Some(NVIDIA_GPU),
            &[(H264Encoder::OpenH264, true)],
        );
        assert_eq!(choice, software(H264Encoder::OpenH264));
        assert_eq!(tried, [H264Encoder::OpenH264]);
    }

    #[test]
    fn a_working_gpu_encoder_records_even_without_a_software_one_behind_it() {
        let vaapi = H264Encoder::Vaapi { render_node: 129 };
        let only_vaapi = OPENH264_LISTING
            .lines()
            .filter(|line| !line.contains("libopenh264"))
            .collect::<Vec<_>>()
            .join("\n");
        for listing in [only_vaapi.as_str(), OPENH264_LISTING] {
            let (choice, _) = chosen(listing, Some(AMD), &[(vaapi, true)]);
            assert_eq!(
                choice,
                Some(Choice {
                    encoder: vaapi,
                    fallback: None
                })
            );
        }
        let (choice, tried) = chosen(&only_vaapi, Some(AMD), &[]);
        assert_eq!(choice, None);
        assert_eq!(tried, [vaapi]);
    }

    /// The trial uses the recording's own options, so it also proves this
    /// host's FFmpeg accepts each one for the encoder it offers.
    #[test]
    fn the_host_encoder_starts_with_a_recordings_options() {
        assert!(host().starts(TEST_TARGET));
    }

    /// No test host has 128 GPUs, so this VAAPI device is absent everywhere,
    /// and the real FFmpeg's probe must fail without a stray process.
    #[test]
    fn a_gpu_encoder_without_its_device_fails_its_probe() {
        assert!(!H264Encoder::Vaapi { render_node: 255 }.starts(TEST_TARGET));
    }

    #[test]
    fn only_a_video_encoder_line_with_the_exact_name_offers_an_encoder() {
        // libx264rgb encodes RGB, and GPU encoders need a GPU.
        let neither = X264_LISTING
            .lines()
            .filter(|line| !line.starts_with(" V....D libx264 "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(neither.contains("libx264rgb"));
        assert_eq!(H264Encoder::choose(&neither, None, |_| true), None);
        assert_eq!(H264Encoder::choose("", None, |_| true), None);
        assert_eq!(H264Encoder::choose("", Some(AMD), |_| true), None);
        assert_eq!(
            H264Encoder::choose(" A....D libx264  mislabelled audio", None, |_| true),
            None
        );
        assert_eq!(
            H264Encoder::choose("libx264 is mentioned in prose", None, |_| true),
            None
        );
        assert_eq!(
            H264Encoder::choose("h264_vaapi is mentioned in prose", Some(AMD), |_| true),
            None
        );
    }

    #[test]
    fn each_encoder_receives_its_own_rate_control_for_every_quality() {
        for (preset, quantizer, nvenc_preset) in [
            ("slow", 30, "p5"),
            ("medium", 23, "p4"),
            ("veryfast", 18, "p3"),
        ] {
            let q = quantizer.to_string();
            let q = q.as_str();
            let arguments = |encoder: H264Encoder| encoder.arguments(quantizer, preset);
            assert_eq!(
                arguments(H264Encoder::X264),
                ["-c:v", "libx264", "-preset", preset, "-crf", q, "-pix_fmt", "yuv420p"]
            );
            assert_eq!(
                arguments(H264Encoder::OpenH264),
                [
                    "-c:v",
                    "libopenh264",
                    "-profile:v",
                    "high",
                    "-rc_mode",
                    "quality",
                    "-qmin",
                    q,
                    "-qmax",
                    q,
                    "-allow_skip_frames",
                    "0",
                    "-pix_fmt",
                    "yuv420p",
                ]
            );
            assert_eq!(
                arguments(H264Encoder::Nvenc { cuda_device: 2 }),
                [
                    "-c:v",
                    "h264_nvenc",
                    "-gpu",
                    "2",
                    "-preset",
                    nvenc_preset,
                    "-rc",
                    "constqp",
                    "-qp",
                    q,
                    "-profile:v",
                    "high",
                    "-pix_fmt",
                    "yuv420p",
                ]
            );
            assert_eq!(
                arguments(H264Encoder::Vaapi { render_node: 129 }),
                [
                    "-vaapi_device",
                    "/dev/dri/renderD129",
                    "-c:v",
                    "h264_vaapi",
                    "-rc_mode",
                    "CQP",
                    "-qp",
                    q,
                    "-profile:v",
                    "high",
                ]
            );
            assert_eq!(
                arguments(H264Encoder::Qsv { render_node: 128 }),
                [
                    "-init_hw_device",
                    "qsv=qsv:hw_any,child_device=/dev/dri/renderD128",
                    "-c:v",
                    "h264_qsv",
                    "-preset",
                    preset,
                    "-q:v",
                    q,
                    "-profile:v",
                    "high",
                    "-pix_fmt",
                    "nv12",
                ]
            );
        }
    }

    #[test]
    fn every_encoder_receives_the_bt709_conversion_and_vaapi_its_upload_after_it() {
        let filter = video_filter(60);
        assert!(filter.ends_with(BT709_RGB_TO_YUV));
        for encoder in [
            H264Encoder::X264,
            H264Encoder::OpenH264,
            H264Encoder::Nvenc { cuda_device: 0 },
            H264Encoder::Qsv { render_node: 128 },
        ] {
            assert_eq!(encoder.video_filter(&filter), filter);
            assert_eq!(
                encoder.frame_arguments(32, 18, &filter),
                ["-vf".to_owned(), filter.clone()]
            );
        }
        assert_eq!(
            H264Encoder::Vaapi { render_node: 129 }.video_filter(&filter),
            format!("{filter},format=nv12,hwupload")
        );
        assert_eq!(
            H264Encoder::Vaapi { render_node: 129 }.frame_arguments(8, 8, &filter),
            ["-vf".to_owned(), format!("{filter},format=nv12,hwupload")]
        );
    }

    #[test]
    fn a_gpu_probe_encodes_the_recordings_own_shape_conversion_and_options() {
        let target = Target {
            width: 1366,
            height: 769,
            frame_rate: 48,
            quantizer: 18,
            x264_preset: "veryfast",
        };
        for encoder in [
            H264Encoder::Nvenc { cuda_device: 0 },
            H264Encoder::Vaapi { render_node: 129 },
            H264Encoder::Qsv { render_node: 128 },
        ] {
            let arguments = encoder
                .probe_command(target)
                .rendered_arguments()
                .into_iter()
                .map(|argument| argument.into_string().unwrap())
                .collect::<Vec<_>>();
            let expected = [
                vec![
                    "-nostdin".to_owned(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "error".into(),
                    "-f".into(),
                    "lavfi".into(),
                    "-i".into(),
                    "color=c=black:s=1366x769:r=48".into(),
                    "-frames:v".into(),
                    PROBE_FRAMES.into(),
                    "-vf".into(),
                    encoder.video_filter(&video_filter(48)),
                ],
                owned(&VIDEO_COLOR_ARGUMENTS),
                encoder.arguments(18, "veryfast"),
                owned(&["-an", "-f", "mp4", "-y"]),
            ]
            .concat();
            assert_eq!(arguments, expected);
        }
    }

    #[test]
    fn the_named_render_node_finds_its_maker_and_nvidias_cuda_order() {
        use std::os::unix::fs::symlink;
        let sys = tempfile::tempdir().unwrap();
        let sys = sys.path();
        let device = |path: &str, vendor: Option<&str>, class: &str, driver: &str| {
            let directory = sys.join("devices").join(path);
            fs::create_dir_all(&directory).unwrap();
            if let Some(vendor) = vendor {
                seeddesk_atomic_file::write(directory.join("vendor"), format!("{vendor}\n"))
                    .unwrap();
                seeddesk_atomic_file::write(directory.join("class"), format!("{class}\n")).unwrap();
                let drivers = sys.join("bus/pci/drivers").join(driver);
                fs::create_dir_all(&drivers).unwrap();
                symlink(&drivers, directory.join("driver")).unwrap();
                fs::create_dir_all(sys.join("bus/pci/devices")).unwrap();
                symlink(
                    &directory,
                    sys.join("bus/pci/devices")
                        .join(Path::new(path).file_name().unwrap()),
                )
                .unwrap();
            }
            directory
        };
        let render = |node: u32, device: &Path| {
            let directory = sys.join(format!("class/drm/renderD{node}"));
            fs::create_dir_all(&directory).unwrap();
            symlink(device, directory.join("device")).unwrap();
        };
        // CUDA counts only the display controllers NVIDIA's driver drives,
        // in bus order: not its audio function, nor a card nouveau drives.
        let first = device(
            "pci0000:00/0000:01:00.0",
            Some(NVIDIA),
            "0x030000",
            "nvidia",
        );
        let second = device(
            "pci0000:00/0000:05:00.0",
            Some(NVIDIA),
            "0x030200",
            "nvidia",
        );
        device(
            "pci0000:00/0000:01:00.1",
            Some(NVIDIA),
            "0x040300",
            "snd_hda_intel",
        );
        let nouveau = device(
            "pci0000:00/0000:03:00.0",
            Some(NVIDIA),
            "0x030000",
            "nouveau",
        );
        let amd = device(
            "pci0000:00/0000:c5:00.0",
            Some("0x1002"),
            "0x030000",
            "amdgpu",
        );
        let intel = device("pci0000:00/0000:00:02.0", Some(INTEL), "0x030000", "i915");
        let soc = device("platform/gpu", None, "", "");
        for (node, device) in [
            (128, &first),
            (129, &second),
            (130, &nouveau),
            (131, &amd),
            (132, &intel),
            (133, &soc),
        ] {
            render(node, device);
        }
        let maker = |node| Gpu::described(sys, node).map(|gpu| gpu.maker);
        assert_eq!(maker(128), Some(Maker::Nvidia { cuda_device: 0 }));
        assert_eq!(maker(129), Some(Maker::Nvidia { cuda_device: 1 }));
        assert_eq!(maker(130), Some(Maker::Other));
        assert_eq!(maker(131), Some(Maker::Other));
        assert_eq!(maker(132), Some(Maker::Intel));
        assert_eq!(maker(133), Some(Maker::Other));
        assert_eq!(maker(134), None);
        assert_eq!(Gpu::described(sys, 131).unwrap().render_node, 131);
    }

    #[test]
    fn only_an_exact_render_node_path_names_a_gpu() {
        let number = |path: &str| render_node_number(OsStr::new(path));
        assert_eq!(number("/dev/dri/renderD128"), Some(128));
        assert_eq!(number("/dev/dri/renderD9999"), Some(9999));
        for path in [
            "",
            "/dev/dri/renderD",
            "/dev/dri/card0",
            "/dev/dri/renderD12/../renderD128",
            "/dev/dri/renderD+128",
            "/dev/dri/renderD12345",
            "dev/dri/renderD128",
            "/dev/dri/renderD128 ",
        ] {
            assert_eq!(number(path), None, "{path:?}");
        }
    }

    #[test]
    fn a_missing_encoder_is_refused_with_a_plain_explanation() {
        let explanation = RecordingFailure::NoH264Encoder
            .explanation()
            .expect("the refusal explains itself");
        assert!(explanation.contains("graphics card"));
        assert!(explanation.contains("libx264"));
        assert!(explanation.contains("libopenh264"));
        assert!(explanation.contains("placeholder"));
        assert!(explanation.contains(FFMPEG));
        let error = Err::<(), _>(classified(RecordingFailure::NoH264Encoder))
            .context("record")
            .unwrap_err();
        assert_eq!(
            RecordingFailure::of(&error),
            RecordingFailure::NoH264Encoder
        );
    }
}
