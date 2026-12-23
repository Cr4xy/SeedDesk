//! Broker <-> Render Daemon wire protocol (`docs/agents/reference/RENDER_ENGINE.md` §3).
//!
//! Defines the versioned 24-byte little-endian framing, the seven core message
//! groups exchanged between the stable SeedDesk broker and the hot-reloadable
//! `seeddesk-renderer` daemon, a bounded non-blocking `AF_UNIX` `SOCK_SEQPACKET`
//! endpoint with `SCM_RIGHTS` descriptor passing (`MSG_CMSG_CLOEXEC`), and a
//! `SealedMemfd` shared-memory wrapper used for both the 4 MiB `SceneRing` and
//! `MemfdShm` swapchain/capture slots.

use std::ffi::CString;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::ptr::NonNull;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use rustix::fs::{
    fcntl_add_seals, fcntl_get_seals, fstat, ftruncate, memfd_create, FileType, MemfdFlags,
    SealFlags,
};
use rustix::io::fcntl_dupfd_cloexec;
use rustix::net::{
    recvmsg, sendmsg, socketpair, AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage,
    RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags,
    SocketType,
};
use serde::{Deserialize, Serialize};

use crate::clock::Watchdog;
use crate::pixel_region::{PixelRect, MAX_PIXEL_RECTS};
use crate::socket_end::EndOnDrop;

/// High byte of the visible desktop's retained node ids for purely
/// decorative solid runs, shaped boxes and face animations. Omit these at
/// the moment of a private surface commit, before the desktop responds.
pub const DESKTOP_DECORATION_TAG: u8 = 0x2a;

/// Node id of the desktop scene's deepest layer: its living background and everything a Theme
/// Bundle draws behind the desktop's art and windows. A frame with
/// `SubmitFrame::background_only` holds this layer alone.
pub const DESKTOP_BACKGROUND_LAYER_NODE: u64 = 2;

/// Generation bundle entry name for the hot-reloadable render daemon binary.
pub const RENDERER_BUNDLE_ENTRY: &str = "seeddesk-renderer";

pub const RENDERER_PROTOCOL_MAGIC: u32 = u32::from_le_bytes(*b"SDR1");

/// Current wire protocol major version (incompatible changes increment major).
/// 2: `SubmitFrame` carries no slot release or client acquire fences.
pub const RENDERER_PROTOCOL_MAJOR: u16 = 2;

/// Backwards-compatible minor additions: 6=shown_slot, 7=SHM damage (omitted/earlier minor means
/// whole buffer), 8=external approved & host card (RENDERER_EXTERNAL_APPROVED_MINOR), 9=external
/// sighted (RENDERER_EXTERNAL_SIGHT_MINOR), 10=per-input embedded files, 11=per-op repo grants,
/// 12=composited capture (RENDERER_CAPTURE_COMPOSITED_MINOR), 13=broker-simulated per-frame
/// particle snapshots (RENDERER_FRAME_PARTICLES_MINOR), 14=background-only frames
/// (RENDERER_BACKGROUND_ONLY_MINOR), 15=per-surface deform lattices & window effects
/// (RENDERER_SURFACE_EFFECTS_MINOR), 16=custom particle sprite bitmaps in `SDP2`
/// `particles_ring_slice` (RENDERER_CUSTOM_PARTICLES_MINOR), 17=session-wide `WorldVmRunner`
/// step input, synth voice draining, and wake reporting (RENDERER_WORLD_VM_MINOR), 18=a deform
/// lattice and a window effect drawn together on one surface
/// (RENDERER_COMBINED_SURFACE_EFFECTS_MINOR), 19=a window's title bar and frame named on its
/// placement, and the place a transition leads to (RENDERER_WINDOW_CHROME_MINOR), 20=a theme's
/// module bends windows only under `ThemeBundlePermissions::deform_windows`
/// (RENDERER_DEFORM_WINDOWS_MINOR), 21=unused panel-bar and title-bar space handed to a theme's
/// module as anonymous chrome slots, and the bar's controls told to it as they switch
/// (RENDERER_CHROME_SLOTS_MINOR), 22=per-window chrome clip rectangle and opacity override on
/// `SurfaceWindowChrome` for native morph-crop (RENDERER_MORPH_CHROME_MINOR), 23=a window effect
/// measured over the whole window, its carried chrome composited into the shader's window
/// (`SurfaceWindowEffect::frame`, RENDERER_WHOLE_WINDOW_EFFECT_MINOR).
pub const RENDERER_PROTOCOL_MINOR: u16 = 23;

/// First minor whose daemon reads `SurfaceWindowEffect::frame`: it composites the window's surface
/// and its carried chrome (`CompositedSurfacePlacement::chrome`) into one picture covering that
/// frame, runs the window effect over it, and draws that chrome nowhere else. An earlier one has
/// the field stripped and runs the effect over the surface alone.
pub const RENDERER_WHOLE_WINDOW_EFFECT_MINOR: u16 = 23;

/// First minor whose daemon reads `SurfaceWindowChrome::{clip, opacity}` to clip and hide
/// carried window chrome during native morph-crop transitions. An earlier one has both stripped
/// before `SetFrameSurfaces` is sent.
pub const RENDERER_MORPH_CHROME_MINOR: u16 = 22;

/// First minor whose daemon reads `ThemeBundlePermissions::{link_controls, react_to_windows}`
/// and `WorldStepInput::{chrome_slots, allow_link_controls, allow_window_title_slots}`, and
/// splices a module's chrome-slot decorations into the slot's chrome group. An earlier one is
/// sent neither grant nor slot, and its module is told no control changing.
pub const RENDERER_CHROME_SLOTS_MINOR: u16 = 21;

/// First minor whose daemon reads `ThemeBundlePermissions::deform_windows` and asks a theme's
/// module to bend a window only when it is granted that and declares it bends windows. An
/// earlier one is never sent the grant, which it cannot read; the broker still sends it no
/// lattice request for a theme not granted bending windows.
pub const RENDERER_DEFORM_WINDOWS_MINOR: u16 = 20;

/// First minor whose daemon reads `CompositedSurfacePlacement::chrome`, drawing the chrome the
/// desktop composed for a window wherever the window itself is moved, faded or bent, and
/// `WireWindowLatticeRequest::toward`. An earlier one is sent neither, and the broker draws a
/// window whose title bar moves apart from its composed place.
pub const RENDERER_WINDOW_CHROME_MINOR: u16 = 19;

/// The farthest, along either axis, a transition's target may lie from its window's middle, in
/// logical pixels (matching `seeddesk_render::sandbox::MAX_WINDOW_LATTICE_TARGET`).
pub const MAX_WINDOW_LATTICE_TARGET: f32 = 32_768.0;

/// Top byte of the retained-scene group ids holding one window's chrome each.
pub const WINDOW_CHROME_TAG: u8 = 0x2E;

/// Top byte of the retained-scene group ids holding one output's panel bar each.
pub const PANEL_BAR_CHROME_TAG: u8 = 0x2F;

/// The id of the retained-scene group holding the panel bar of the output at `output_index`
/// among the desktop's outputs. Like [`window_chrome_group`] it follows from the output alone.
#[must_use]
pub const fn panel_bar_group(output_index: u32) -> u64 {
    ((PANEL_BAR_CHROME_TAG as u64) << 56) | output_index as u64
}

/// The output index whose panel bar group `id` is, if it is such an id.
#[must_use]
pub const fn panel_bar_of(id: u64) -> Option<u32> {
    if id >> 56 != PANEL_BAR_CHROME_TAG as u64 || id & 0x00FF_FFFF_0000_0000 != 0 {
        return None;
    }
    Some(id as u32)
}

/// What part of a window's chrome a retained-scene group holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WindowChromePart {
    /// The title bar and all drawn with it.
    Bar = 0,
    /// The ring round the window that holds the keyboard.
    Ring = 1,
    /// What the title bar blurs behind it.
    Veil = 2,
}

impl WindowChromePart {
    /// In the order they are painted.
    pub const PAINTED: [Self; 3] = [Self::Veil, Self::Bar, Self::Ring];
}

/// The id of the retained-scene group holding `part` of `window`'s chrome. It follows from the
/// window alone, so the broker names it without looking into the scene. `None` for a window
/// number too large to have one, whose chrome then stays among the shell's other art.
#[must_use]
pub const fn window_chrome_group(window: u64, part: WindowChromePart) -> Option<u64> {
    if window >> 54 != 0 {
        return None;
    }
    Some(((WINDOW_CHROME_TAG as u64) << 56) | (window << 2) | part as u64)
}

/// The part of a window's chrome group `id` holds, and that window, if it is such an id.
#[must_use]
pub const fn window_chrome_of(id: u64) -> Option<(u64, WindowChromePart)> {
    if id >> 56 != WINDOW_CHROME_TAG as u64 {
        return None;
    }
    let part = match id & 3 {
        0 => WindowChromePart::Bar,
        1 => WindowChromePart::Ring,
        2 => WindowChromePart::Veil,
        _ => return None,
    };
    Some(((id & 0x00FF_FFFF_FFFF_FFFF) >> 2, part))
}

/// First minor whose daemon draws `CompositedSurfacePlacement::deform` and
/// `CompositedSurfacePlacement::effect` together when one placement carries both. An earlier one
/// refuses the whole message and ends its session, so it is never sent both.
pub const RENDERER_COMBINED_SURFACE_EFFECTS_MINOR: u16 = 18;

/// First minor whose daemon runs a 1x session-wide `WorldVmRunner` for world theme modules
/// (`world_step` + `world_render_output`), accepts [`RendererMessage::WorldStepInput`], and
/// returns drained `synth_voices` and `world_wake_after_ms` on [`RendererMessage::FrameReady`].
pub const RENDERER_WORLD_VM_MINOR: u16 = 17;

/// Maximum world interaction events carried in one [`RendererMessage::WorldStepInput`]
/// (matching `seeddesk_render::sandbox::MAX_QUEUED_EVENTS`).
pub const MAX_WORLD_STEP_EVENTS: usize = 256;

/// Maximum anonymized open-window rects carried in one [`RendererMessage::WorldStepInput`]
/// (matching `seeddesk_render::sandbox::MAX_SANDBOX_WINDOWS`).
pub const MAX_WORLD_STEP_WINDOWS: usize = 64;

/// Maximum per-surface window-lattice deformation requests carried in one
/// [`RendererMessage::WorldStepInput`].
pub const MAX_WORLD_LATTICE_REQUESTS: usize = MAX_FRAME_DEFORM_LATTICES;

/// Maximum synthesised voices drained onto one [`RendererMessage::FrameReady`]
/// (matching `seeddesk_render::sandbox::MAX_QUEUED_AUDIO_COMMANDS`).
pub const MAX_WORLD_SYNTH_VOICES: usize = 64;

/// Maximum `world_wake_after_ms` delay reported on [`RendererMessage::FrameReady`]
/// (matching `seeddesk_render::sandbox::MAX_NEXT_WAKE_MS`).
pub const MAX_WORLD_WAKE_AFTER_MS: u32 = 60_000;

/// Validated bounds for [`WireSynthVoice`], matching `seeddesk_appearance::appearance::theme::sounds`.
pub const WIRE_SYNTH_MIN_FREQUENCY_HZ: f32 = 20.0;
pub const WIRE_SYNTH_MAX_FREQUENCY_HZ: f32 = 16_000.0;
pub const WIRE_SYNTH_MIN_DURATION_MS: f32 = 1.0;
pub const WIRE_SYNTH_MAX_DURATION_MS: f32 = 3_000.0;
pub const WIRE_SYNTH_MAX_GAIN: f32 = 0.5;
pub const WIRE_SYNTH_MAX_WAVEFORM: u8 = 4;

/// First minor whose daemon accepts `SDP2` `particles_ring_slice` payloads carrying custom
/// particle sprite bitmaps alongside per-frame particles.
pub const RENDERER_CUSTOM_PARTICLES_MINOR: u16 = 16;

/// First minor whose daemon renders per-surface deformation lattices
/// (`CompositedSurfacePlacement::deform`) and window effects
/// (`CompositedSurfacePlacement::effect`) directly on live client surfaces.
pub const RENDERER_SURFACE_EFFECTS_MINOR: u16 = 15;

/// Maximum control-point grid side carried on [`SurfaceDeformLattice::lattice`].
pub const MAX_SURFACE_DEFORM_SIDE: u8 = 17;

/// Maximum deduplicated per-frame deformation lattices carried on
/// [`RendererMessage::SetFrameSurfaces::deform_lattices`].
pub const MAX_FRAME_DEFORM_LATTICES: usize = 64;

/// Maximum logical-pixel displacement extent beyond a surface's unbent frame for
/// daemon-rendered deformations (matching `seeddesk_render::effects::deform::MAX_DEFORM_EXTENT`).
pub const MAX_SURFACE_DEFORM_EXTENT: f32 = 8192.0;

/// Maximum logical-pixel pass margin around a surface's bounds for [`SurfaceWindowEffect`].
pub const MAX_SURFACE_EFFECT_MARGIN: f32 = 256.0;

/// First minor whose daemon draws `SubmitFrame::background_only` frames. An earlier one ignores
/// the field and draws the whole desktop, so it is never asked.
pub const RENDERER_BACKGROUND_ONLY_MINOR: u16 = 14;

/// First minor whose daemon reads broker-simulated per-frame particle snapshots from
/// `SubmitFrame::particles_ring_slice`.
pub const RENDERER_FRAME_PARTICLES_MINOR: u16 = 13;

/// Maximum live particles carried in one `SubmitFrame::particles_ring_slice`.
pub const MAX_FRAME_PARTICLES: usize = 2048;

/// First minor whose daemon composites live surfaces, viewport scale, desktop theme materials/
/// accents, backdrop blurs, and sanitized theme decorations into `SubmitCapture` when
/// `composite_desktop` is true.
pub const RENDERER_CAPTURE_COMPOSITED_MINOR: u16 = 12;

/// An older daemon cannot suppress an overlay independently of its inputs.
pub const RENDERER_REPOSITORY_PERMISSIONS_MINOR: u16 = 11;

/// Older daemons assume every built-in has permission to run and read inputs.
pub const RENDERER_THEME_PERMISSIONS_MINOR: u16 = 10;

/// First minor whose broker accepts RendererReady's frame-wake eventfd (signaled when an omitted
/// pipeline finishes building so the broker redraws); older brokers get no fd and keep such frames
/// animating.
pub const RENDERER_FRAME_WAKE_MINOR: u16 = 4;

/// First minor whose broker heeds ClientBufferStatus::reading; daemon only lets the GPU read SHM
/// buffers in place for >=5 because older brokers overwrite SHM memory while the GPU still reads
/// it.
pub const RENDERER_SHM_READING_MINOR: u16 = 5;

/// How many upload memfds the broker keeps for one `wl_shm` surface at most,
/// and so how many of a surface's memfds a daemon keeps mapped.
pub const MAX_SHM_UPLOAD_SLOTS: usize = 3;

pub const RENDERER_EXTERNAL_APPROVED_MINOR: u16 = 8;

pub const RENDERER_EXTERNAL_SIGHT_MINOR: u16 = 9;

pub const RENDERER_HEADER_BYTES: usize = 24;

pub const MAX_RENDERER_MESSAGE_BYTES: usize = 256 * 1024;

pub const MAX_RENDERER_MESSAGE_FDS: usize = 32;

pub const SCENE_RING_BYTES: usize = 4 * 1024 * 1024;

/// Minimum logical scale percentage accepted for an output viewport.
pub const MIN_OUTPUT_SCALE_PERCENT: u16 = 50;

/// Maximum logical scale percentage accepted for an output viewport.
pub const MAX_OUTPUT_SCALE_PERCENT: u16 = 800;

pub const MAX_FRAME_SURFACES: usize = 512;

pub const MAX_RASTER_IMAGES: usize = 1024;

pub const MAX_RASTER_IMAGE_DIMENSION: u32 = 8192;

pub const MAX_RASTER_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

pub const MAX_THEME_NAME_BYTES: usize = 192;

pub const MAX_THEME_BUNDLE_DIR_BYTES: usize = 4096;

pub const ASSET_THEME_BUNDLES_REL_DIR: &str = ".local/share/seeddesk/asset-themes/bundles";

pub const ASSET_THEME_PREVIEW_BUNDLES_REL_DIR: &str =
    ".local/share/seeddesk/asset-themes/preview-bundles";

pub const ASSET_THEME_BUNDLE_MANIFEST_FILE: &str = "theme.json";

#[must_use]
pub fn asset_theme_bundle_dir(
    home: &std::path::Path,
    repository: &str,
    id: &str,
    commit: &str,
    preview: bool,
) -> std::path::PathBuf {
    let root = if preview {
        ASSET_THEME_PREVIEW_BUNDLES_REL_DIR
    } else {
        ASSET_THEME_BUNDLES_REL_DIR
    };
    home.join(root).join(repository).join(id).join(commit)
}

/// Upper bound on one mapped `SealedMemfd` region (256 MiB, covering 8K RGBA8 slots).
pub const MAX_SEALED_MEMFD_BYTES: usize = 256 * 1024 * 1024;

pub const MAX_TRANSFER_LUT_SAMPLES: usize = 4096;

const SEND_WATCHDOG: Watchdog = Watchdog::named("renderer_protocol.send");
const SEND_BACKPRESSURE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RendererMessageHeader {
    pub magic: u32,
    pub proto_major: u16,
    pub proto_minor: u16,
    pub msg_type: u16,
    pub flags: u16,
    pub seq: u64,
    pub payload_len: u32,
}

impl RendererMessageHeader {
    pub fn new(msg_type: u16, seq: u64, payload_len: usize) -> Result<Self> {
        ensure!(
            payload_len <= MAX_RENDERER_MESSAGE_BYTES,
            "renderer message payload of {payload_len} bytes exceeds limit {MAX_RENDERER_MESSAGE_BYTES}"
        );
        let payload_len = u32::try_from(payload_len).context("payload length overflow")?;
        Ok(Self {
            magic: RENDERER_PROTOCOL_MAGIC,
            proto_major: RENDERER_PROTOCOL_MAJOR,
            proto_minor: RENDERER_PROTOCOL_MINOR,
            msg_type,
            flags: 0,
            seq,
            payload_len,
        })
    }

    #[must_use]
    pub fn to_le_bytes(self) -> [u8; RENDERER_HEADER_BYTES] {
        let mut out = [0u8; RENDERER_HEADER_BYTES];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.proto_major.to_le_bytes());
        out[6..8].copy_from_slice(&self.proto_minor.to_le_bytes());
        out[8..10].copy_from_slice(&self.msg_type.to_le_bytes());
        out[10..12].copy_from_slice(&self.flags.to_le_bytes());
        out[12..20].copy_from_slice(&self.seq.to_le_bytes());
        out[20..24].copy_from_slice(&self.payload_len.to_le_bytes());
        out
    }

    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == RENDERER_HEADER_BYTES,
            "renderer header must be {RENDERER_HEADER_BYTES} bytes, got {}",
            bytes.len()
        );
        let header = Self {
            magic: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            proto_major: u16::from_le_bytes([bytes[4], bytes[5]]),
            proto_minor: u16::from_le_bytes([bytes[6], bytes[7]]),
            msg_type: u16::from_le_bytes([bytes[8], bytes[9]]),
            flags: u16::from_le_bytes([bytes[10], bytes[11]]),
            seq: u64::from_le_bytes([
                bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18],
                bytes[19],
            ]),
            payload_len: u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        };
        header.validate()?;
        Ok(header)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.magic == RENDERER_PROTOCOL_MAGIC,
            "invalid renderer protocol magic: {:#010x}",
            self.magic
        );
        ensure!(
            self.proto_major == RENDERER_PROTOCOL_MAJOR,
            "unsupported renderer protocol major version {} (expected {RENDERER_PROTOCOL_MAJOR})",
            self.proto_major
        );
        ensure!(
            (self.payload_len as usize) <= MAX_RENDERER_MESSAGE_BYTES,
            "renderer payload length {} exceeds maximum {MAX_RENDERER_MESSAGE_BYTES}",
            self.payload_len
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RendererBackendKind {
    Vulkan,
    Gles3,
    Cpu,
}

/// The renderer flag that forces one tier: the daemon then runs exactly
/// that tier, with no ladder below it, and fails to start when it cannot
/// (`docs/agents/reference/RENDER_ENGINE.md`, "Choosing the render mode").
pub const RENDER_TIER_FLAG: &str = "--seeddesk-render-tier";

impl RendererBackendKind {
    pub const ALL: [Self; 3] = [Self::Vulkan, Self::Gles3, Self::Cpu];

    /// The word naming this tier after [`RENDER_TIER_FLAG`] and in the
    /// render-mode file.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Vulkan => "vulkan",
            Self::Gles3 => "gles",
            Self::Cpu => "cpu",
        }
    }

    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tier| tier.word() == word)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransportKind {
    DmaBufSyncFile,
    MemfdShm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DrmFormatModifier {
    pub fourcc: u32,
    pub modifier: u64,
    #[serde(default = "default_plane_count")]
    pub plane_count: u32,
    #[serde(default)]
    pub renderable: bool,
    /// Whether a client buffer in this layout can be imported for sampling,
    /// which is what drawing a window takes; `None` when the daemon did not
    /// say, and only it can answer.
    #[serde(default)]
    pub sampleable: Option<bool>,
}

const fn default_plane_count() -> u32 {
    1
}

const fn default_theme_settled() -> bool {
    true
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_f32_pair(value: &[f32; 2]) -> bool {
    value[0].to_bits() == 0 && value[1].to_bits() == 0
}

/// One plane of a DMA-BUF allocation, indexing into the message's `SCM_RIGHTS` FD array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DmaBufPlaneDesc {
    pub fd_index: u32,
    pub offset: u32,
    pub stride: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwapchainSlotDesc {
    DmaBuf {
        width: u32,
        height: u32,
        fourcc: u32,
        modifier: u64,
        planes: Vec<DmaBufPlaneDesc>,
    },
    MemfdShm {
        width: u32,
        height: u32,
        stride: u32,
        size_bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientBufferBacking {
    DmaBuf {
        width: u32,
        height: u32,
        fourcc: u32,
        modifier: u64,
        y_inverted: bool,
        planes: Vec<DmaBufPlaneDesc>,
    },
    MemfdShm {
        width: u32,
        height: u32,
        stride: u32,
        size_bytes: u64,
        /// DRM FourCC matching wl_shm's pixel layout (ARGB8888/AR24 is BGRA in memory; an X
        /// format's 4th byte is padding, never alpha). Defaults to wl_shm's mandatory ARGB8888 when
        /// omitted.
        #[serde(default = "default_shm_fourcc")]
        fourcc: u32,
    },
}

/// What a shared-memory client buffer changed since an earlier one of its
/// surface, of the same size, stride and format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientBufferDamage {
    pub base_buffer_id: u64,
    /// At most [`MAX_PIXEL_RECTS`], in the buffer's own pixels.
    pub rects: Vec<PixelRect>,
}

pub const SHM_ARGB8888_FOURCC: u32 = u32::from_le_bytes(*b"AR24");
/// `DRM_FORMAT_XRGB8888`: blue, green, red and a padding byte in memory.
pub const SHM_XRGB8888_FOURCC: u32 = u32::from_le_bytes(*b"XR24");
/// `DRM_FORMAT_ABGR8888`: red, green, blue, alpha in memory.
pub const SHM_ABGR8888_FOURCC: u32 = u32::from_le_bytes(*b"AB24");
/// `DRM_FORMAT_XBGR8888`: red, green, blue and a padding byte in memory.
pub const SHM_XBGR8888_FOURCC: u32 = u32::from_le_bytes(*b"XB24");

const fn default_shm_fourcc() -> u32 {
    SHM_ARGB8888_FOURCC
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RingSlice {
    pub offset: u32,
    pub len: u32,
}

impl RingSlice {
    pub const EMPTY: Self = Self { offset: 0, len: 0 };

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    pub fn slice_from(self, backing: &[u8]) -> Result<&[u8]> {
        let start = usize::try_from(self.offset).context("ring slice offset overflow")?;
        let len = usize::try_from(self.len).context("ring slice length overflow")?;
        let end = start
            .checked_add(len)
            .context("ring slice end offset overflow")?;
        ensure!(
            end <= backing.len(),
            "ring slice [{start}..{end}) exceeds mapped SceneRing length {}",
            backing.len()
        );
        Ok(&backing[start..end])
    }
}

/// Isolation plane for rendered frames: Exclusive (lock screen / credential entry) keeps its
/// retained scene tree and cached frame state completely isolated from Normal.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum ScenePlaneKind {
    #[default]
    Normal,
    Exclusive,
}

/// The broker sends only the user's choices for the exact current request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeBundlePermissions {
    pub run_module: bool,
    pub draw_overlay: bool,
    pub read_screen: bool,
    pub read_pointer: bool,
    /// The module may bend windows (`DeformWindows`), where it declares that it does. Sent only
    /// when granted, and only to a daemon of [`RENDERER_DEFORM_WINDOWS_MINOR`] or later.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deform_windows: bool,
    /// The module is told the bar's controls switching and may decorate unused panel-bar space
    /// (`LinkControls`), where it declares that it does. Sent only when granted, and only to a
    /// daemon of [`RENDERER_CHROME_SLOTS_MINOR`] or later.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link_controls: bool,
    /// The module may decorate unused title-bar space of ordinary windows (`ReactToWindows`),
    /// where it declares that it does. Sent only when granted, and only to a daemon of
    /// [`RENDERER_CHROME_SLOTS_MINOR`] or later.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub react_to_windows: bool,
}

impl ThemeBundlePermissions {
    /// These permissions as a daemon of protocol `minor` can read them.
    #[must_use]
    pub const fn for_peer(mut self, minor: u16) -> Self {
        if minor < RENDERER_DEFORM_WINDOWS_MINOR {
            self.deform_windows = false;
        }
        if minor < RENDERER_CHROME_SLOTS_MINOR {
            self.link_controls = false;
            self.react_to_windows = false;
        }
        self
    }
}

/// The independent source check for a repository program. Only the module
/// with the approved digest may run in an external package. Neither source
/// grants permission to run it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ThemeRepositoryAuthority {
    CoDev,
    External { module_sha256: Option<[u8; 32]> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThemeBundleTrustMode {
    Clear,
    /// Shipped theme with no extra permissions.
    BuiltIn,
    /// Strict budgets and no permissions.
    AssetRepoExternal,
    /// Legacy source classifications remain decodable. None of these
    /// messages conveys an individual grant, even for a co-developed theme.
    AssetRepoCoDevApproved,
    AssetRepoExternalApproved {
        module_sha256: [u8; 32],
    },
    AssetRepoExternalSighted {
        module_sha256: Option<[u8; 32]>,
    },
    /// The receiving daemon checks its own embedded file against the
    /// broker's copy before enabling the built-in effects. Despite the
    /// historical wire name, this never comes from a user decision.
    BuiltInGranted {
        manifest_sha256: [u8; 32],
        permissions: ThemeBundlePermissions,
    },
    /// The daemon verifies the materialized theme file before preparation.
    /// The request digest distinguishes owners or approvals that share a
    /// directory, file and permission set, including across daemon reloads.
    AssetRepoGranted {
        request_sha256: [u8; 32],
        manifest_sha256: [u8; 32],
        authority: ThemeRepositoryAuthority,
        permissions: ThemeBundlePermissions,
    },
}

impl ThemeBundleTrustMode {
    /// Whether this mode names an Asset Repository theme rather than Original
    /// or a theme shipped with SeedDesk.
    #[must_use]
    pub const fn is_repository_theme(self) -> bool {
        !matches!(
            self,
            Self::Clear | Self::BuiltIn | Self::BuiltInGranted { .. }
        )
    }

    /// Legacy classifications and missing decisions grant nothing.
    #[must_use]
    pub fn permissions(self) -> ThemeBundlePermissions {
        match self {
            Self::BuiltInGranted { permissions, .. }
            | Self::AssetRepoGranted { permissions, .. } => permissions,
            _ => ThemeBundlePermissions::default(),
        }
    }

    /// A peer that cannot enforce this source's permissions draws Original. One that cannot
    /// read a grant (to bend windows, link controls or react to windows) is not sent it.
    #[must_use]
    pub const fn for_peer(self, minor: u16) -> Self {
        match self.with_permissions_for_peer(minor) {
            Self::BuiltIn | Self::BuiltInGranted { .. }
                if minor < RENDERER_THEME_PERMISSIONS_MINOR =>
            {
                Self::Clear
            }
            Self::AssetRepoExternal
            | Self::AssetRepoCoDevApproved
            | Self::AssetRepoExternalApproved { .. }
            | Self::AssetRepoExternalSighted { .. }
            | Self::AssetRepoGranted { .. }
                if minor < RENDERER_REPOSITORY_PERMISSIONS_MINOR =>
            {
                Self::Clear
            }
            other => other,
        }
    }

    const fn with_permissions_for_peer(self, minor: u16) -> Self {
        match self {
            Self::BuiltInGranted {
                manifest_sha256,
                permissions,
            } => Self::BuiltInGranted {
                manifest_sha256,
                permissions: permissions.for_peer(minor),
            },
            Self::AssetRepoGranted {
                request_sha256,
                manifest_sha256,
                authority,
                permissions,
            } => {
                let permissions = permissions.for_peer(minor);
                Self::AssetRepoGranted {
                    request_sha256,
                    manifest_sha256,
                    authority,
                    permissions,
                }
            }
            other => other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FrameStatus {
    Rendered,
    ReusedIdle,
    Rejected,
    DeviceLost,
}

/// Stacking layer for a broker-simulated particle snapshot on the render daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameParticleLayer {
    /// On the desktop, behind every window (`GROUP_PARTICLES_DESKTOP`, `NodeId(15)`).
    Desktop = 0,
    /// In front of windows and behind shell chrome (`GROUP_PARTICLES_WINDOWS`, `NodeId(16)`).
    Windows = 1,
    /// In front of shell chrome and overlays (`GROUP_PARTICLES`, `NodeId(12)`).
    Front = 2,
}

impl FrameParticleLayer {
    #[must_use]
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Desktop),
            1 => Some(Self::Windows),
            2 => Some(Self::Front),
            _ => None,
        }
    }
}

impl From<crate::desktop_protocol::ParticleLayer> for FrameParticleLayer {
    fn from(layer: crate::desktop_protocol::ParticleLayer) -> Self {
        match layer {
            crate::desktop_protocol::ParticleLayer::Desktop => Self::Desktop,
            crate::desktop_protocol::ParticleLayer::Windows => Self::Windows,
            crate::desktop_protocol::ParticleLayer::Front => Self::Front,
        }
    }
}

/// One broker-simulated particle snapshot carried in `SubmitFrame::particles_ring_slice`.
/// Coordinates and half-extents are in logical desktop pixels; `colour` is straight encoded
/// sRGB RGBA (`0.0..=1.0`), `sprite` (`0..=11`) matches `ParticleSprite::number`, and a
/// non-zero `custom_sprite_id` selects a custom sprite bitmap carried in an `SDP2` payload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameParticle {
    pub layer: FrameParticleLayer,
    pub sprite: u8,
    pub custom_sprite_id: u64,
    pub centre: [f32; 2],
    pub axis: [f32; 2],
    pub extent: [f32; 2],
    pub flip: f32,
    pub colour: [f32; 4],
    pub glow: f32,
    pub variant: f32,
}

/// One custom particle sprite template carried in an `SDP2` `SubmitFrame::particles_ring_slice`
/// payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameParticleSprite {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub tumble_shade: bool,
    pub rgba: Vec<u8>,
}

impl FrameParticleSprite {
    pub fn validate(&self) -> Result<()> {
        crate::desktop_protocol::validate_custom_particle_sprite_bitmap(
            self.id,
            self.width,
            self.height,
            &self.rgba,
        )
    }
}

const FRAME_PARTICLES_MAGIC: [u8; 4] = *b"SDP1";
const FRAME_PARTICLES_V2_MAGIC: [u8; 4] = *b"SDP2";
const FRAME_PARTICLES_HEADER_BYTES: usize = 8;
const FRAME_PARTICLES_V2_HEADER_BYTES: usize = 12;
const FRAME_PARTICLE_RECORD_BYTES: usize = 56;
const FRAME_PARTICLE_V2_RECORD_BYTES: usize = 64;
const FRAME_PARTICLE_SPRITE_HEADER_BYTES: usize = 20;
const FRAME_PARTICLE_SPRITE_FLAG_TUMBLE_SHADE: u32 = 1;
const MAX_PARTICLE_SPRITE: u8 = 11;

impl FrameParticle {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.sprite <= MAX_PARTICLE_SPRITE,
            "particle sprite {} exceeds maximum {MAX_PARTICLE_SPRITE}",
            self.sprite
        );
        let finite = self.centre.iter().all(|v| v.is_finite())
            && self.axis.iter().all(|v| v.is_finite())
            && self.extent.iter().all(|v| v.is_finite())
            && self.flip.is_finite()
            && self.colour.iter().all(|v| v.is_finite())
            && self.glow.is_finite()
            && self.variant.is_finite();
        ensure!(finite, "particle fields must be finite");
        ensure!(
            self.extent[0] > 0.0 && self.extent[1] > 0.0,
            "particle extent must be strictly positive"
        );
        ensure!(
            self.axis[0] * self.axis[0] + self.axis[1] * self.axis[1] > 0.0,
            "particle axis must be non-zero"
        );
        ensure!(
            self.colour.iter().all(|&c| (0.0..=1.0).contains(&c)),
            "particle colour channels must be in 0..=1"
        );
        ensure!(self.glow >= 0.0, "particle glow must be non-negative");
        ensure!(
            (0.0..=1.0).contains(&self.variant),
            "particle variant must be in 0..=1"
        );
        Ok(())
    }
}

/// Encodes front-to-back broker-simulated built-in particles into a compact little-endian
/// `SceneRing` payload (`b"SDP1"` + `u32` count + 56-byte records).
pub fn encode_frame_particles(particles: &[FrameParticle]) -> Result<Vec<u8>> {
    ensure!(
        particles.len() <= MAX_FRAME_PARTICLES,
        "particle count {} exceeds MAX_FRAME_PARTICLES ({MAX_FRAME_PARTICLES})",
        particles.len()
    );
    let mut out = Vec::with_capacity(
        FRAME_PARTICLES_HEADER_BYTES + particles.len() * FRAME_PARTICLE_RECORD_BYTES,
    );
    out.extend_from_slice(&FRAME_PARTICLES_MAGIC);
    out.extend_from_slice(&(particles.len() as u32).to_le_bytes());
    for particle in particles {
        particle.validate()?;
        ensure!(
            particle.custom_sprite_id == 0,
            "SDP1 frame particle payload cannot carry custom sprite id {}",
            particle.custom_sprite_id
        );
        write_frame_particle_base(&mut out, particle);
    }
    Ok(out)
}

/// Encodes front-to-back broker-simulated particles with optional custom sprite templates into
/// `SceneRing` bytes: emits compact `SDP1` when `sprites` is empty and no particle names a custom
/// sprite, else `SDP2` with validated sprite bitmaps followed by 64-byte particle records.
pub fn encode_frame_particles_with_sprites(
    particles: &[FrameParticle],
    sprites: &[FrameParticleSprite],
) -> Result<Vec<u8>> {
    if sprites.is_empty() && particles.iter().all(|p| p.custom_sprite_id == 0) {
        return encode_frame_particles(particles);
    }
    ensure!(
        sprites.len() <= crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITES,
        "custom particle sprite count {} exceeds {}",
        sprites.len(),
        crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITES
    );
    ensure!(
        particles.len() <= MAX_FRAME_PARTICLES,
        "particle count {} exceeds MAX_FRAME_PARTICLES ({MAX_FRAME_PARTICLES})",
        particles.len()
    );
    let mut seen_sprites = std::collections::BTreeSet::new();
    let mut sprite_bytes = 0usize;
    for sprite in sprites {
        sprite.validate()?;
        ensure!(
            seen_sprites.insert(sprite.id),
            "duplicate custom particle sprite id {}",
            sprite.id
        );
        sprite_bytes = sprite_bytes
            .checked_add(FRAME_PARTICLE_SPRITE_HEADER_BYTES + sprite.rgba.len())
            .context("custom particle sprite payload size overflow")?;
    }
    let total = FRAME_PARTICLES_V2_HEADER_BYTES
        .checked_add(sprite_bytes)
        .and_then(|n| n.checked_add(particles.len() * FRAME_PARTICLE_V2_RECORD_BYTES))
        .context("SDP2 frame particle payload size overflow")?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&FRAME_PARTICLES_V2_MAGIC);
    out.extend_from_slice(&(sprites.len() as u32).to_le_bytes());
    out.extend_from_slice(&(particles.len() as u32).to_le_bytes());
    for sprite in sprites {
        out.extend_from_slice(&sprite.id.to_le_bytes());
        out.extend_from_slice(&sprite.width.to_le_bytes());
        out.extend_from_slice(&sprite.height.to_le_bytes());
        let flags = if sprite.tumble_shade {
            FRAME_PARTICLE_SPRITE_FLAG_TUMBLE_SHADE
        } else {
            0
        };
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&sprite.rgba);
    }
    for particle in particles {
        particle.validate()?;
        write_frame_particle_base(&mut out, particle);
        out.extend_from_slice(&particle.custom_sprite_id.to_le_bytes());
    }
    Ok(out)
}

fn write_frame_particle_base(out: &mut Vec<u8>, particle: &FrameParticle) {
    out.push(particle.layer as u8);
    out.push(particle.sprite);
    out.extend_from_slice(&[0u8; 2]);
    for v in [
        particle.centre[0],
        particle.centre[1],
        particle.axis[0],
        particle.axis[1],
        particle.extent[0],
        particle.extent[1],
        particle.flip,
        particle.colour[0],
        particle.colour[1],
        particle.colour[2],
        particle.colour[3],
        particle.glow,
        particle.variant,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn read_frame_particle_base(rec: &[u8], custom_sprite_id: u64) -> Result<FrameParticle> {
    let layer = FrameParticleLayer::from_wire(rec[0])
        .with_context(|| format!("invalid particle layer {}", rec[0]))?;
    let sprite = rec[1];
    ensure!(
        rec[2] == 0 && rec[3] == 0,
        "non-zero reserved particle header bytes"
    );
    let f = |slot: usize| -> f32 {
        let off = 4 + slot * 4;
        f32::from_le_bytes(rec[off..off + 4].try_into().unwrap())
    };
    let particle = FrameParticle {
        layer,
        sprite,
        custom_sprite_id,
        centre: [f(0), f(1)],
        axis: [f(2), f(3)],
        extent: [f(4), f(5)],
        flip: f(6),
        colour: [f(7), f(8), f(9), f(10)],
        glow: f(11),
        variant: f(12),
    };
    particle.validate()?;
    Ok(particle)
}

/// Decodes and validates an `SDP1` `SubmitFrame::particles_ring_slice` payload.
pub fn decode_frame_particles(bytes: &[u8]) -> Result<Vec<FrameParticle>> {
    ensure!(
        bytes.len() >= FRAME_PARTICLES_HEADER_BYTES,
        "truncated frame particle header ({} bytes)",
        bytes.len()
    );
    ensure!(
        bytes[0..4] == FRAME_PARTICLES_MAGIC,
        "invalid frame particle magic"
    );
    let count = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    ensure!(
        count <= MAX_FRAME_PARTICLES,
        "particle count {count} exceeds MAX_FRAME_PARTICLES ({MAX_FRAME_PARTICLES})"
    );
    let expected_bytes = FRAME_PARTICLES_HEADER_BYTES
        .checked_add(count * FRAME_PARTICLE_RECORD_BYTES)
        .context("particle byte count overflow")?;
    ensure!(
        bytes.len() == expected_bytes,
        "frame particle payload length {} does not match count {count} (expected {expected_bytes})",
        bytes.len()
    );
    let mut particles = Vec::with_capacity(count);
    for index in 0..count {
        let base = FRAME_PARTICLES_HEADER_BYTES + index * FRAME_PARTICLE_RECORD_BYTES;
        let rec = &bytes[base..base + FRAME_PARTICLE_RECORD_BYTES];
        particles.push(read_frame_particle_base(rec, 0)?);
    }
    Ok(particles)
}

/// Decodes and validates either an `SDP1` (built-in only) or `SDP2` (custom sprites + particles)
/// `SubmitFrame::particles_ring_slice` payload.
pub fn decode_frame_particles_with_sprites(
    bytes: &[u8],
) -> Result<(Vec<FrameParticleSprite>, Vec<FrameParticle>)> {
    ensure!(
        bytes.len() >= 4,
        "truncated frame particle magic ({} bytes)",
        bytes.len()
    );
    if bytes[0..4] == FRAME_PARTICLES_MAGIC {
        return Ok((Vec::new(), decode_frame_particles(bytes)?));
    }
    ensure!(
        bytes[0..4] == FRAME_PARTICLES_V2_MAGIC,
        "invalid frame particle magic"
    );
    ensure!(
        bytes.len() >= FRAME_PARTICLES_V2_HEADER_BYTES,
        "truncated SDP2 frame particle header ({} bytes)",
        bytes.len()
    );
    let sprite_count = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let particle_count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    ensure!(
        sprite_count <= crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITES,
        "custom particle sprite count {sprite_count} exceeds {}",
        crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITES
    );
    ensure!(
        particle_count <= MAX_FRAME_PARTICLES,
        "particle count {particle_count} exceeds MAX_FRAME_PARTICLES ({MAX_FRAME_PARTICLES})"
    );
    let mut offset = FRAME_PARTICLES_V2_HEADER_BYTES;
    let mut sprites = Vec::with_capacity(sprite_count);
    let mut seen_sprites = std::collections::BTreeSet::new();
    for _ in 0..sprite_count {
        ensure!(
            offset + FRAME_PARTICLE_SPRITE_HEADER_BYTES <= bytes.len(),
            "truncated custom particle sprite header"
        );
        let id = u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
        let width = u32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap());
        let height = u32::from_le_bytes(bytes[offset + 12..offset + 16].try_into().unwrap());
        let flags = u32::from_le_bytes(bytes[offset + 16..offset + 20].try_into().unwrap());
        offset += FRAME_PARTICLE_SPRITE_HEADER_BYTES;
        ensure!(
            flags & !FRAME_PARTICLE_SPRITE_FLAG_TUMBLE_SHADE == 0,
            "custom particle sprite flags {flags:#x} contain unsupported bits"
        );
        ensure!(
            (crate::desktop_protocol::MIN_CUSTOM_PARTICLE_SPRITE_DIM
                ..=crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITE_DIM)
                .contains(&width)
                && (crate::desktop_protocol::MIN_CUSTOM_PARTICLE_SPRITE_DIM
                    ..=crate::desktop_protocol::MAX_CUSTOM_PARTICLE_SPRITE_DIM)
                    .contains(&height),
            "custom particle sprite dimensions {width}x{height} out of bounds"
        );
        let byte_len = (width as usize) * (height as usize) * 4;
        ensure!(
            offset + byte_len <= bytes.len(),
            "truncated custom particle sprite bitmap"
        );
        let sprite = FrameParticleSprite {
            id,
            width,
            height,
            tumble_shade: flags & FRAME_PARTICLE_SPRITE_FLAG_TUMBLE_SHADE != 0,
            rgba: bytes[offset..offset + byte_len].to_vec(),
        };
        offset += byte_len;
        sprite.validate()?;
        ensure!(
            seen_sprites.insert(sprite.id),
            "duplicate custom particle sprite id {}",
            sprite.id
        );
        sprites.push(sprite);
    }
    let expected_end = offset
        .checked_add(particle_count * FRAME_PARTICLE_V2_RECORD_BYTES)
        .context("SDP2 particle byte length overflow")?;
    ensure!(
        bytes.len() == expected_end,
        "SDP2 frame particle payload length {} does not match expected {expected_end}",
        bytes.len()
    );
    let mut particles = Vec::with_capacity(particle_count);
    for _ in 0..particle_count {
        let custom_sprite_id = u64::from_le_bytes(
            bytes[offset + FRAME_PARTICLE_RECORD_BYTES..offset + FRAME_PARTICLE_V2_RECORD_BYTES]
                .try_into()
                .unwrap(),
        );
        let particle = read_frame_particle_base(
            &bytes[offset..offset + FRAME_PARTICLE_RECORD_BYTES],
            custom_sprite_id,
        )?;
        offset += FRAME_PARTICLE_V2_RECORD_BYTES;
        particles.push(particle);
    }
    Ok((sprites, particles))
}

/// Logical-space damage rectangle returned in [`RendererMessage::FrameReady`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DamageRectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompositedSurfaceLayer {
    /// Layer-shell Background / Bottom inlays beneath ordinary windows.
    BelowWindows,
    /// Ordinary Wayland windows and their subsurfaces.
    Window,
    /// Layer-shell Top panels (bars/docks) above windows and beneath shell chrome.
    TopPanel,
    /// Window popups (stacked at window level or above shell chrome per `above_shell`).
    Popup,
    /// Desktop inlays and layer-shell Overlay surfaces above shell chrome.
    Overlay,
    /// Wayland drag-and-drop pointer icon above overlays.
    DragIcon,
}

const fn default_surface_scale() -> [f32; 2] {
    [1.0, 1.0]
}

const fn default_unit_progress() -> f32 {
    1.0
}

fn is_default_surface_scale(scale: &[f32; 2]) -> bool {
    (scale[0] - 1.0).abs() == 0.0 && (scale[1] - 1.0).abs() == 0.0
}

fn is_zero_vec2(v: &[f32; 2]) -> bool {
    v[0] == 0.0 && v[1] == 0.0
}

/// Deduplicated control-point deformation lattice stored once per frame in
/// [`RendererMessage::SetFrameSurfaces::deform_lattices`] and referenced by index from
/// [`SurfaceDeform::lattice_index`] (minor >= 15).
///
/// The control lattice spans `frame` in unbent logical desktop coordinates; each control point
/// moves by its logical-pixel offset in `offsets` and optionally shades in `-1.0..=1.0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceDeformLattice {
    /// Control-point grid `[columns, rows]`, each in `2..=MAX_SURFACE_DEFORM_SIDE`.
    pub lattice: [u8; 2],
    /// Unbent logical desktop `[x, y, width, height]` covered by the control lattice.
    pub frame: [f32; 4],
    /// Catmull-Rom interpolation when `true`, piecewise-linear when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub smooth: bool,
    /// Per-control-point logical-pixel displacement `[dx, dy]`, row-major (`columns * rows`).
    pub offsets: Vec<[f32; 2]>,
    /// Optional per-control-point shading in `-1.0..=1.0` (`-1` white, `0` none, `+1` black);
    /// empty or `columns * rows`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shade: Vec<f32>,
}

impl SurfaceDeformLattice {
    pub fn validate(&self) -> Result<()> {
        let [cols, rows] = self.lattice;
        ensure!(
            (2..=MAX_SURFACE_DEFORM_SIDE).contains(&cols)
                && (2..=MAX_SURFACE_DEFORM_SIDE).contains(&rows),
            "SurfaceDeformLattice grid {cols}x{rows} outside 2..={MAX_SURFACE_DEFORM_SIDE}"
        );
        let expected = usize::from(cols) * usize::from(rows);
        ensure!(
            self.frame.iter().all(|v| v.is_finite()) && self.frame[2] > 0.0 && self.frame[3] > 0.0,
            "SurfaceDeformLattice frame invalid"
        );
        ensure!(
            self.offsets.len() == expected,
            "SurfaceDeformLattice offsets count {} does not match {expected}",
            self.offsets.len()
        );
        ensure!(
            self.offsets
                .iter()
                .all(|o| o[0].is_finite() && o[1].is_finite()),
            "SurfaceDeformLattice offsets must be finite"
        );
        ensure!(
            self.shade.is_empty() || self.shade.len() == expected,
            "SurfaceDeformLattice shade count {} does not match 0 or {expected}",
            self.shade.len()
        );
        ensure!(
            self.shade
                .iter()
                .all(|&s| s.is_finite() && (-1.0..=1.0).contains(&s)),
            "SurfaceDeformLattice shade must be finite and in -1.0..=1.0"
        );
        Ok(())
    }
}

/// Per-surface reference to a frame-shared [`SurfaceDeformLattice`] carried on
/// [`CompositedSurfacePlacement::deform`] (minor >= 15).
///
/// After deforming `unbent_bounds` through the lattice at `lattice_index`, `scale` about `pivot`
/// and `translation` carry bent vertices into desktop space in the compositor's presentation order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceDeform {
    /// Index into [`RendererMessage::SetFrameSurfaces::deform_lattices`].
    pub lattice_index: u16,
    /// Unbent logical desktop `[x, y, width, height]` of this surface before transform.
    pub unbent_bounds: [f32; 4],
    /// Post-bend presentation scale `[sx, sy]` about `pivot`, followed by `translation`.
    #[serde(
        default = "default_surface_scale",
        skip_serializing_if = "is_default_surface_scale"
    )]
    pub scale: [f32; 2],
    #[serde(default, skip_serializing_if = "is_zero_vec2")]
    pub pivot: [f32; 2],
    #[serde(default, skip_serializing_if = "is_zero_vec2")]
    pub translation: [f32; 2],
}

impl SurfaceDeform {
    pub fn validate(&self, lattice_count: usize) -> Result<()> {
        ensure!(
            usize::from(self.lattice_index) < lattice_count,
            "SurfaceDeform lattice_index {} out of range ({lattice_count} lattices)",
            self.lattice_index
        );
        ensure!(
            self.unbent_bounds.iter().all(|v| v.is_finite())
                && self.unbent_bounds[2] > 0.0
                && self.unbent_bounds[3] > 0.0,
            "SurfaceDeform unbent_bounds invalid"
        );
        ensure!(
            self.scale.iter().all(|&s| s.is_finite() && s > 0.0)
                && self.pivot.iter().all(|v| v.is_finite())
                && self.translation.iter().all(|v| v.is_finite()),
            "SurfaceDeform transform parameters invalid"
        );
        Ok(())
    }
}

/// Which shader renders a [`SurfaceWindowEffect`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceWindowEffectShader {
    /// A library effect by name, as a broker from before theme bundles drew every window effect
    /// asks for one. No renderer has them any more: the window is drawn as it is.
    Builtin(String),
    /// Custom registered theme `BundleMaterialRole::WindowEffect` shader ID (`ShaderId`).
    /// Resolved strictly against the active theme bundle's `WindowEffect` materials; any other
    /// role, built-in ID, or unregistered ID falls back to the plain client surface.
    Custom(u64),
}

/// Per-surface window effect carried on [`CompositedSurfacePlacement::effect`] (minor >= 15).
///
/// ## Custom `BundleMaterialRole::WindowEffect` Uniform Layout
/// When [`Self::shader`] is [`SurfaceWindowEffectShader::Custom`], the renderer populates the
/// standard `MaterialPass` (`mp`) uniform block as follows:
/// - `mp.params` (`uniforms[0..16]`): sixteen author-controlled parameters verbatim; the engine
///   writes none of them.
/// - `mp.window_rect`: the inner un-margined window rectangle `[u0, v0, u1, v1]` in normalized
///   pass UV coordinates (`[0, 0, 1, 1]` when `margin` is zero).
/// - `mp.window_size.xy`: the window's size in unscaled logical pixels.
/// - `mp.window_size.zw`: live visible morph reach `[rx, ry]` in `0.0..=1.0` during morph
///   transitions (`[1.0, 1.0]` outside morphs; minor >= [`RENDERER_MORPH_CHROME_MINOR`]).
/// - `mp.time.x`: effect animation clock in seconds (`time_ms / 1000.0` when `time_ms` is set,
///   otherwise the daemon's monotonic shader clock; `0.0` under Reduce motion).
/// - `mp.time.y`: transition progress in `0.0..=1.0` (`progress`).
/// - `mp.time.z` / `mp.time.w`: `1.0` under Reduce motion / High contrast, else `0.0`.
/// - `input_0`: the wrapped client surface (`MaterialInput::Surface`, readable even when
///   `screen_blind` is active), or with [`Self::frame`] the whole window as shown: the surface
///   with its carried chrome composited over that frame.
/// - With [`Self::frame`], `mp.window_rect` and `mp.window_size.xy` measure that frame instead of
///   the surface, and the placement's chrome is drawn only inside the effect (minor >=
///   [`RENDERER_WHOLE_WINDOW_EFFECT_MINOR`]).
/// - `input_1`: optional `MaterialInput::Backdrop` when `reads_backdrop` is true and `read_screen`
///   is permitted (stripped under `screen_blind`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceWindowEffect {
    pub shader: SurfaceWindowEffectShader,
    /// The shader's sixteen uniforms (`mp.params`), all of them its author's.
    #[serde(default)]
    pub uniforms: [f32; 16],
    /// Transition progress in `0.0..=1.0` (`fx.clock.y` / `mp.time.y`).
    #[serde(default = "default_unit_progress")]
    pub progress: f32,
    /// Optional effect-local animation clock in milliseconds (`WindowEffect::time_ms`), keeping
    /// continuous `window_time` / `mp.time.x` seconds across broker and daemon handoffs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u32>,
    /// Pass margin `[left, top, right, bottom]` in unscaled logical pixels around the window frame.
    #[serde(default)]
    pub margin: [f32; 4],
    /// Unscaled logical window size `[width, height]` before window presentation scaling
    /// (`WindowVisualTransform::scale`). When omitted, defaults to `placement.bounds[2..4]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unscaled_size: Option<[f32; 2]>,
    /// Optional live visible morph reach `[rx, ry]` in `0.0..=1.0` exposed to custom shaders in
    /// `mp.window_size.zw` (`[1.0, 1.0]` when omitted; minor >= [`RENDERER_MORPH_CHROME_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub morph_reach: Option<[f32; 2]>,
    /// Requests `MaterialInput::Backdrop` in slot 1 for custom window shaders (still subject to
    /// `read_screen` / `screen_blind` limits).
    #[serde(default)]
    pub reads_backdrop: bool,
    /// Quality cost hint for custom window shaders.
    #[serde(default)]
    pub quality_cost: u16,
    /// The whole window the effect is measured over, `[x, y, width, height]` in logical desktop
    /// coordinates where it is shown: the surface and the title bar its carried chrome draws.
    /// The daemon composites both into the shader's window and draws that chrome nowhere else.
    /// `None` measures the surface alone (minor >= [`RENDERER_WHOLE_WINDOW_EFFECT_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<[f32; 4]>,
}

impl SurfaceWindowEffect {
    pub fn validate(&self) -> Result<()> {
        match &self.shader {
            SurfaceWindowEffectShader::Builtin(name) => {
                ensure!(
                    !name.is_empty()
                        && name.len() <= 64
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "SurfaceWindowEffect built-in name invalid"
                );
            }
            SurfaceWindowEffectShader::Custom(id) => {
                ensure!(
                    *id != 0,
                    "SurfaceWindowEffect custom shader_id must be non-zero"
                );
            }
        }
        ensure!(
            self.uniforms.iter().all(|v| v.is_finite()),
            "SurfaceWindowEffect uniforms must be finite"
        );
        ensure!(
            self.progress.is_finite() && (0.0..=1.0).contains(&self.progress),
            "SurfaceWindowEffect progress must be finite and in 0.0..=1.0"
        );
        ensure!(
            self.margin
                .iter()
                .all(|&m| m.is_finite() && (0.0..=MAX_SURFACE_EFFECT_MARGIN).contains(&m)),
            "SurfaceWindowEffect margin must be finite and in 0.0..={MAX_SURFACE_EFFECT_MARGIN}"
        );
        if let Some(size) = self.unscaled_size {
            ensure!(
                size.iter().all(|&v| v.is_finite() && v > 0.0),
                "SurfaceWindowEffect unscaled_size must be finite and strictly positive"
            );
        }
        if let Some(reach) = self.morph_reach {
            ensure!(
                reach
                    .iter()
                    .all(|&v| v.is_finite() && (0.0..=1.0).contains(&v)),
                "SurfaceWindowEffect morph_reach must be finite and in 0.0..=1.0"
            );
        }
        if let Some(frame) = self.frame {
            ensure!(
                frame.iter().all(|v| v.is_finite()) && frame[2] > 0.0 && frame[3] > 0.0,
                "SurfaceWindowEffect frame must be finite with a strictly positive size"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompositedSurfacePlacement {
    /// Stable compositor surface ID matching `RegisterClientBuffer`.
    pub surface_id: u64,
    /// Active buffer ID matching `RegisterClientBuffer`.
    pub buffer_id: u64,
    /// Destination bounds in logical desktop coordinates `[x, y, width, height]`.
    pub bounds: [f32; 4],
    /// Buffer-space source crop `[x, y, width, height]`; zero width/height samples the full surface.
    pub source_rect: [f32; 4],
    /// Optional clip rectangle in logical desktop coordinates `[x, y, width, height]`.
    pub clip: Option<[f32; 4]>,
    /// Uniform rounded-corner clip radius in logical pixels (`0.0` = sharp).
    pub corner_radius: f32,
    pub opacity: f32,
    pub layer: CompositedSurfaceLayer,
    /// Whether this surface sits above `GROUP_SHELL_CHROME` (e.g. topmost popups, overlays, drag icons).
    pub above_shell: bool,
    /// Optional registered `SetSourceColorDescription` ID for source color management.
    pub color_description_id: Option<u64>,
    pub y_inverted: bool,
    /// The compositor protects this placement from theme effects. Set for
    /// a committed Mutator or Settings card and for the window of a private
    /// input field, including its popups. This grants no client privileges.
    #[serde(default)]
    pub shows_host_card: bool,
    /// Optional per-surface lattice deformation rendered directly by the daemon (minor >= 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deform: Option<SurfaceDeform>,
    /// Optional per-surface built-in or custom window effect rendered directly by the daemon
    /// (minor >= 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<SurfaceWindowEffect>,
    /// The chrome the desktop drew for the window this surface is the content of (minor >=
    /// [`RENDERER_WINDOW_CHROME_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome: Option<SurfaceWindowChrome>,
}

/// Where a window's title bar, frame and focus ring stand, which the desktop draws into the
/// retained scene apart from the client's surface, under [`window_chrome_group`]'s ids.
///
/// The daemon leaves them where they were composed until the window is moved, faded or bent. Then
/// it draws them with the window, by the same transform and the same lattice, so the two never
/// come apart.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceWindowChrome {
    /// The window number [`window_chrome_group`] takes.
    pub window: u64,
    /// The window with its title bar as composed, `[x, y, width, height]` in logical desktop
    /// coordinates.
    pub frame: [f32; 4],
    /// How a composed point is shown: scaled about `pivot`, then moved.
    pub scale: [f32; 2],
    pub pivot: [f32; 2],
    pub translation: [f32; 2],
    /// Optional desktop-space logical clip rectangle `[x, y, width, height]` applied to the
    /// window's carried chrome (minor >= [`RENDERER_MORPH_CHROME_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<[f32; 4]>,
    /// Optional opacity override (`0.0..=1.0`) applied to the window's carried chrome instead
    /// of the placement's opacity (minor >= [`RENDERER_MORPH_CHROME_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
}

impl SurfaceWindowChrome {
    /// `rect`, as composed, where it is shown.
    #[must_use]
    pub fn shown(&self, rect: [f32; 4]) -> [f32; 4] {
        let at = |axis: usize| {
            self.pivot[axis]
                + (rect[axis] - self.pivot[axis]) * self.scale[axis]
                + self.translation[axis]
        };
        [
            at(0),
            at(1),
            rect[2] * self.scale[0],
            rect[3] * self.scale[1],
        ]
    }

    /// Whether the window stands where its chrome was composed.
    #[must_use]
    pub fn stands(&self) -> bool {
        self.scale == [1.0, 1.0] && self.translation == [0.0, 0.0]
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            window_chrome_group(self.window, WindowChromePart::Bar).is_some(),
            "SurfaceWindowChrome window has no chrome group"
        );
        ensure!(
            self.frame.iter().all(|v| v.is_finite()) && self.frame[2] > 0.0 && self.frame[3] > 0.0,
            "SurfaceWindowChrome frame must be finite and non-empty"
        );
        ensure!(
            self.scale.iter().all(|&v| v.is_finite() && v > 0.0)
                && self.pivot.iter().all(|v| v.is_finite())
                && self.translation.iter().all(|v| v.is_finite())
                && self.shown(self.frame).iter().all(|v| v.is_finite()),
            "SurfaceWindowChrome transform parameters invalid"
        );
        if let Some(clip) = self.clip {
            ensure!(
                clip.iter().all(|v| v.is_finite()) && clip[2] >= 0.0 && clip[3] >= 0.0,
                "SurfaceWindowChrome clip must be finite with non-negative size"
            );
        }
        if let Some(opacity) = self.opacity {
            ensure!(
                opacity.is_finite() && (0.0..=1.0).contains(&opacity),
                "SurfaceWindowChrome opacity must be finite and in 0.0..=1.0"
            );
        }
        Ok(())
    }
}

/// One anonymized world-module interaction event carried in [`RendererMessage::WorldStepInput`]
/// (minor >= [`RENDERER_WORLD_VM_MINOR`]).
///
/// Mirrors `seeddesk_render::sandbox::WorldEvent` 1:1. Windows and controls carry only opaque
/// numeric identifiers: there is deliberately no field for titles, application IDs, typed text,
/// or character content.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum WireWorldEvent {
    WindowMoved {
        window_id: u64,
        /// `[x, y, width, height]` in session logical coordinates.
        rect: [f32; 4],
        velocity: [f32; 2],
        timestamp_ms: f64,
    },
    WindowOpened {
        window_id: u64,
        rect: [f32; 4],
        timestamp_ms: f64,
    },
    WindowClosed {
        window_id: u64,
        timestamp_ms: f64,
    },
    PointerMoved {
        pos: [f32; 2],
        vel: [f32; 2],
        timestamp_ms: f64,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        pos: [f32; 2],
        timestamp_ms: f64,
    },
    ControlStateChanged {
        control_id: u64,
        value: f32,
    },
    DisplayLayoutChanged {
        output_id: u32,
        bounds: [f32; 4],
        scale: f32,
    },
    OverflowResync {
        dropped_count: u32,
    },
}

impl WireWorldEvent {
    pub fn validate(&self) -> Result<()> {
        match *self {
            Self::WindowMoved {
                rect,
                velocity,
                timestamp_ms,
                ..
            } => {
                ensure!(
                    rect.iter().all(|v| v.is_finite())
                        && rect[2] >= 0.0
                        && rect[3] >= 0.0
                        && velocity.iter().all(|v| v.is_finite())
                        && timestamp_ms.is_finite(),
                    "WireWorldEvent::WindowMoved contains invalid coordinates or timestamp"
                );
            }
            Self::WindowOpened {
                rect, timestamp_ms, ..
            } => {
                ensure!(
                    rect.iter().all(|v| v.is_finite())
                        && rect[2] >= 0.0
                        && rect[3] >= 0.0
                        && timestamp_ms.is_finite(),
                    "WireWorldEvent::WindowOpened contains invalid rect or timestamp"
                );
            }
            Self::WindowClosed { timestamp_ms, .. } => {
                ensure!(
                    timestamp_ms.is_finite(),
                    "WireWorldEvent::WindowClosed timestamp must be finite"
                );
            }
            Self::PointerMoved {
                pos,
                vel,
                timestamp_ms,
            } => {
                ensure!(
                    pos.iter().all(|v| v.is_finite())
                        && vel.iter().all(|v| v.is_finite())
                        && timestamp_ms.is_finite(),
                    "WireWorldEvent::PointerMoved contains non-finite values"
                );
            }
            Self::PointerButton {
                pos, timestamp_ms, ..
            } => {
                ensure!(
                    pos.iter().all(|v| v.is_finite()) && timestamp_ms.is_finite(),
                    "WireWorldEvent::PointerButton contains non-finite values"
                );
            }
            Self::ControlStateChanged { value, .. } => {
                ensure!(
                    value.is_finite(),
                    "WireWorldEvent::ControlStateChanged value must be finite"
                );
            }
            Self::DisplayLayoutChanged { bounds, scale, .. } => {
                ensure!(
                    bounds.iter().all(|v| v.is_finite())
                        && bounds[2] >= 0.0
                        && bounds[3] >= 0.0
                        && scale.is_finite()
                        && scale > 0.0,
                    "WireWorldEvent::DisplayLayoutChanged contains invalid bounds or scale"
                );
            }
            Self::OverflowResync { .. } => {}
        }
        Ok(())
    }
}

/// Anonymized open-window geometry entry carried in [`RendererMessage::WorldStepInput`]
/// (minor >= [`RENDERER_WORLD_VM_MINOR`]). Deliberately carries no window title, app ID, or PID.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireWindowRect {
    /// The window's anonymous name, in its low 32 bits.
    pub id: u64,
    /// `[x, y, width, height]` in session logical coordinates.
    pub rect: [f32; 4],
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub workspace_idx: u16,
}

impl WireWindowRect {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.rect.iter().all(|v| v.is_finite()) && self.rect[2] >= 0.0 && self.rect[3] >= 0.0,
            "WireWindowRect rect must be finite with non-negative dimensions"
        );
        Ok(())
    }
}

/// Most chrome slots carried in one [`RendererMessage::WorldStepInput`].
pub const MAX_WORLD_CHROME_SLOTS: usize = 64;

/// Most visible rectangles one [`WireChromeSlot`] is drawn in.
pub const MAX_CHROME_SLOT_CLIPS: usize = 8;

/// Most controls one [`WireChromeSlot`] links.
pub const MAX_CHROME_SLOT_CONTROLS: usize = 16;

/// What unused space of SeedDesk's own chrome a [`WireChromeSlot`] hands a theme's module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum WireChromeSlotKind {
    /// The panel bar's spare strip past its window buttons, with a rail along its inner margin
    /// from the active button. Needs `LinkControls`.
    PanelBarSpare = 0,
    /// The room an ordinary window's title bar leaves beside its name. Needs `ReactToWindows`.
    WindowTitleSpare = 1,
}

/// One piece of unused chrome a theme's module may decorate, in its output's own logical
/// pixels (minor >= [`RENDERER_CHROME_SLOTS_MINOR`]). Anonymous: windows are named by the
/// world's made-up names, and nothing a window shows travels here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireChromeSlot {
    /// Names the slot for the module; stable while the slot stands.
    pub slot_id: u64,
    pub kind: WireChromeSlotKind,
    /// The renderer output the slot stands on.
    pub output_id: u32,
    /// The retained-scene group the slot's decorations are drawn in (`panel_bar_group` or
    /// `window_chrome_group(window, Bar)`). Known to the host alone: never handed to a module.
    pub target_group_id: u64,
    /// The window's anonymous world name for a title-bar slot, else 0.
    #[serde(default)]
    pub anonymized_target_id: u64,
    /// Bits 0-1: the bar's edge (0 bottom, 1 top, 2 left, 3 right).
    #[serde(default)]
    pub edge_flags: u32,
    /// `[x, y, width, height]` of the spare strip.
    pub bounds: [f32; 4],
    /// The panel bar's rail, or the window's registration point `[x, y, 0, 0]`.
    #[serde(default)]
    pub anchor: [f32; 4],
    /// Where decorations may show: the decoration is clipped to each in turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visible_clips: Vec<[f32; 4]>,
    /// The world names of the controls a panel bar slot links, in bar order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_controls: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_control_index: Option<u32>,
}

impl WireChromeSlot {
    pub fn validate(&self) -> Result<()> {
        let rect_ok = |r: &[f32; 4]| r.iter().all(|v| v.is_finite()) && r[2] >= 0.0 && r[3] >= 0.0;
        ensure!(
            rect_ok(&self.bounds) && self.anchor.iter().all(|v| v.is_finite()),
            "WireChromeSlot bounds and anchor must be finite with non-negative dimensions"
        );
        ensure!(
            self.visible_clips.len() <= MAX_CHROME_SLOT_CLIPS && self.visible_clips.iter().all(rect_ok),
            "WireChromeSlot.visible_clips must hold at most {MAX_CHROME_SLOT_CLIPS} valid rectangles"
        );
        ensure!(
            self.linked_controls.len() <= MAX_CHROME_SLOT_CONTROLS,
            "WireChromeSlot.linked_controls must hold at most {MAX_CHROME_SLOT_CONTROLS} controls"
        );
        ensure!(
            self.active_control_index
                .is_none_or(|index| (index as usize) < self.linked_controls.len()),
            "WireChromeSlot.active_control_index must name a linked control"
        );
        Ok(())
    }
}

/// Window transition or live interaction mode for [`WireWindowLatticeRequest`], matching
/// `seeddesk_render::sandbox::WindowLatticeMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum WireWindowLatticeMode {
    Open = 0,
    Close = 1,
    Minimise = 2,
    Unminimise = 3,
    Maximise = 4,
    Unmaximise = 5,
    Drag = 6,
    Resize = 7,
}

/// Per-surface request asking the daemon's active `WorldVmRunner` to evaluate
/// `eval_window_lattice` for a live client surface when that surface carries no explicit
/// broker-computed `SurfaceDeform` (minor >= [`RENDERER_WORLD_VM_MINOR`]). A
/// `SurfaceWindowEffect` on it is drawn through the bend.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireWindowLatticeRequest {
    /// Stable compositor surface ID matching `CompositedSurfacePlacement::surface_id`.
    pub surface_id: u64,
    /// Anonymous stable window name passed to `eval_window_lattice` (never title/app ID/PID): the
    /// very number [`WireWindowRect::id`] and the window events of [`WireWorldEvent`] carry.
    pub window_id_hash: u32,
    pub mode: WireWindowLatticeMode,
    /// Transition progress or live drag/resize intensity in `0.0..=1.0`.
    pub progress: f32,
    /// Control-point grid `[columns, rows]`, each in `2..=MAX_SURFACE_DEFORM_SIDE`.
    pub lattice: [u8; 2],
    /// Where the transition leads, from the middle of the window in logical pixels: the window's
    /// button on the bar while it is minimised or comes back (minor >=
    /// [`RENDERER_WINDOW_CHROME_MINOR`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toward: Option<[f32; 2]>,
}

impl WireWindowLatticeRequest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.surface_id != 0,
            "WireWindowLatticeRequest surface_id must be non-zero"
        );
        ensure!(
            self.progress.is_finite() && (0.0..=1.0).contains(&self.progress),
            "WireWindowLatticeRequest progress must be finite and in 0.0..=1.0"
        );
        let [cols, rows] = self.lattice;
        ensure!(
            (2..=MAX_SURFACE_DEFORM_SIDE).contains(&cols)
                && (2..=MAX_SURFACE_DEFORM_SIDE).contains(&rows),
            "WireWindowLatticeRequest grid {cols}x{rows} outside 2..={MAX_SURFACE_DEFORM_SIDE}"
        );
        if let Some(toward) = self.toward {
            ensure!(
                toward
                    .iter()
                    .all(|v| v.is_finite() && v.abs() <= MAX_WINDOW_LATTICE_TARGET),
                "WireWindowLatticeRequest target must be finite and within {MAX_WINDOW_LATTICE_TARGET}"
            );
        }
        Ok(())
    }
}

/// Plain-data wire representation of one synthesised voice drained from `WorldVmRunner` on
/// [`RendererMessage::FrameReady`] (minor >= [`RENDERER_WORLD_VM_MINOR`]).
///
/// Kept free of `seeddesk-appearance` types to preserve the one-way `seeddesk-core` crate
/// boundary. `waveform` discriminants match `SynthWaveform`:
/// `0 = Sine`, `1 = Triangle`, `2 = Saw`, `3 = DampedHarmonic`, `4 = FilteredNoiseBurst`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireSynthVoice {
    pub waveform: u8,
    pub frequency_hz: f32,
    pub duration_ms: f32,
    pub gain: f32,
    pub attack_ms: f32,
    pub decay_ms: f32,
    pub brightness: f32,
    pub pan: f32,
    /// Step timestamp in milliseconds when the world module started this voice.
    #[serde(default)]
    pub time_ms: f64,
}

impl WireSynthVoice {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.waveform <= WIRE_SYNTH_MAX_WAVEFORM,
            "WireSynthVoice waveform {} exceeds maximum {WIRE_SYNTH_MAX_WAVEFORM}",
            self.waveform
        );
        ensure!(
            self.frequency_hz.is_finite()
                && (WIRE_SYNTH_MIN_FREQUENCY_HZ..=WIRE_SYNTH_MAX_FREQUENCY_HZ)
                    .contains(&self.frequency_hz),
            "WireSynthVoice frequency_hz {} outside {WIRE_SYNTH_MIN_FREQUENCY_HZ}..={WIRE_SYNTH_MAX_FREQUENCY_HZ}",
            self.frequency_hz
        );
        ensure!(
            self.duration_ms.is_finite()
                && (WIRE_SYNTH_MIN_DURATION_MS..=WIRE_SYNTH_MAX_DURATION_MS)
                    .contains(&self.duration_ms),
            "WireSynthVoice duration_ms {} outside {WIRE_SYNTH_MIN_DURATION_MS}..={WIRE_SYNTH_MAX_DURATION_MS}",
            self.duration_ms
        );
        ensure!(
            self.gain.is_finite() && (0.0..=WIRE_SYNTH_MAX_GAIN).contains(&self.gain),
            "WireSynthVoice gain {} outside 0.0..={WIRE_SYNTH_MAX_GAIN}",
            self.gain
        );
        ensure!(
            self.attack_ms.is_finite() && (0.0..=self.duration_ms).contains(&self.attack_ms),
            "WireSynthVoice attack_ms {} outside 0.0..={}",
            self.attack_ms,
            self.duration_ms
        );
        ensure!(
            self.decay_ms.is_finite() && (0.0..=self.duration_ms).contains(&self.decay_ms),
            "WireSynthVoice decay_ms {} outside 0.0..={}",
            self.decay_ms,
            self.duration_ms
        );
        ensure!(
            self.brightness.is_finite() && (0.0..=1.0).contains(&self.brightness),
            "WireSynthVoice brightness {} outside 0.0..=1.0",
            self.brightness
        );
        ensure!(
            self.pan.is_finite() && (-1.0..=1.0).contains(&self.pan),
            "WireSynthVoice pan {} outside -1.0..=1.0",
            self.pan
        );
        ensure!(
            self.time_ms.is_finite(),
            "WireSynthVoice time_ms must be finite"
        );
        Ok(())
    }
}

/// Strictly content-free per-frame pass timings in microseconds
/// (`docs/agents/reference/RENDER_ENGINE.md` §7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RendererPassTimings {
    pub shell_us: u64,
    pub windows_us: u64,
    pub backdrop_blur_us: u64,
    pub screen_effect_us: u64,
    pub window_effect_us: u64,
    pub living_background_us: u64,
    pub particles_us: u64,
    pub color_transform_us: u64,
    pub capture_us: u64,
    /// Daemon wall time from taking up SubmitFrame to replying (scene decode/apply, uploads,
    /// encode/submit); excludes earlier client buffer registration and GPU execution.
    pub total_us: u64,
    /// The output's earlier frames whose GPU work the daemon has since seen
    /// complete. Absent when none has, and from a daemon that reports none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_gpu: Option<CompletedGpuFrames>,
}

/// Output frames whose render-done fence signaled since last report, timed from just before submit
/// to fence signal; an upper bound on GPU work (includes device queuing, not per-pass).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedGpuFrames {
    pub frames: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl CompletedGpuFrames {
    pub fn add(&mut self, gpu_us: u64) {
        self.frames = self.frames.saturating_add(1);
        self.total_us = self.total_us.saturating_add(gpu_us);
        self.max_us = self.max_us.max(gpu_us);
    }
}

/// Broker <-> Renderer protocol message groups (§3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RendererMessage {
    RendererHello {
        protocol_major: u16,
        protocol_minor: u16,
        preferred_transport: TransportKind,
        allow_software_vulkan: bool,
        color_managed: bool,
    },
    /// Carries the daemon's frame wake as its one descriptor when the
    /// hello's minor is at least [`RENDERER_FRAME_WAKE_MINOR`].
    RendererReady {
        backend: RendererBackendKind,
        transport: TransportKind,
        device_identity: String,
        fp16_linear_verified: bool,
        importable_formats: Vec<DrmFormatModifier>,
        build_id: String,
    },

    ConfigureOutputSwapchain {
        output_id: u32,
        width: u32,
        height: u32,
        refresh_mhz: u32,
        scale_percent: u16,
        slots: Vec<SwapchainSlotDesc>,
    },
    OutputSwapchainReady {
        output_id: u32,
        slot_count: u32,
        accepted_transport: TransportKind,
    },
    SetOutputColor {
        output_id: u32,
        linear_mode: bool,
        matrix_3x3: [[f32; 3]; 3],
        lut_ring_slice: Option<RingSlice>,
        opacity: f32,
    },
    SetSourceColorDescription {
        description_id: u64,
        matrix_3x3: [[f32; 3]; 3],
        lut_ring_slice: Option<RingSlice>,
        premultiplied: bool,
    },
    DropSourceColorDescription {
        description_id: u64,
    },

    RegisterClientBuffer {
        buffer_id: u64,
        surface_id: u64,
        backing: ClientBufferBacking,
        /// Changed regions since an earlier SHM buffer of the surface (memory still holds the whole
        /// buffer); falls back to full-buffer damage if None or if base_buffer_id is not held by
        /// the daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        damage: Option<ClientBufferDamage>,
    },
    ClientBufferStatus {
        buffer_id: u64,
        ok: bool,
        error: Option<String>,
        /// Earlier SHM buffers of this surface still read by the GPU; broker must not write them
        /// until omitted from a later status. Empty means the daemon finished reading before
        /// replying.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reading: Vec<u64>,
    },
    ReleaseClientBuffer {
        buffer_id: u64,
    },

    SubmitFrame {
        output_id: u32,
        target_present_ns: u64,
        swapchain_slot: u32,
        plane: ScenePlaneKind,
        ring_slice: RingSlice,
        background_rgba: [f32; 4],
        pointer_pos: [f32; 2],
        pointer_vel: [f32; 2],
        reduce_motion: bool,
        high_contrast: bool,
        screen_effects_off: bool,
        /// True when any output—even one this daemon does not draw—shows a private field or
        /// SeedDesk card; daemons before RENDERER_EXTERNAL_APPROVED_MINOR run no external module
        /// and ignore it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        host_card_shown: bool,
        /// The swapchain slot the display shows now and the broker would
        /// show again for an unchanged frame. `None`, as from a broker that
        /// names none, always draws into `swapchain_slot`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown_slot: Option<u32>,
        /// Optional binary `FrameParticle` list (`encode_frame_particles`) in the `SceneRing` for
        /// this output's frame, front to back. Omitted when empty or for daemons before
        /// [`RENDERER_FRAME_PARTICLES_MINOR`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        particles_ring_slice: Option<RingSlice>,
        /// Draws only the desktop's background layer ([`DESKTOP_BACKGROUND_LAYER_NODE`]) and the
        /// theme module's ornaments, in encoded sRGB without the output's own colour transform:
        /// the broker draws the rest of this frame itself and puts this picture behind it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        background_only: bool,
    },
    /// Names the slot holding the frame: request's swapchain_slot, or shown_slot when unchanged
    /// (status is FrameStatus::ReusedIdle, nothing drawn, and no fence is attached).
    FrameReady {
        output_id: u32,
        swapchain_slot: u32,
        status: FrameStatus,
        damage: Vec<DamageRectF>,
        has_render_done_fence: bool,
        has_active_animations: bool,
        reused_idle_frame: bool,
        timings: RendererPassTimings,
        /// True once the latest StageThemeBundle finished background preparation and settled on
        /// this Normal frame (committed, cleared, or refused); false while pending or on Exclusive
        /// frames.
        #[serde(default = "default_theme_settled")]
        theme_settled: bool,
        /// Bounded synthesised audio voices drained from the session-wide `WorldVmRunner`
        /// (minor >= [`RENDERER_WORLD_VM_MINOR`]; omitted when empty or for older peers).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        synth_voices: Vec<WireSynthVoice>,
        /// Milliseconds until the active `WorldVmRunner` next wants to wake (`Some(0)` for
        /// immediate next frame, `Some(ms)` for a bounded timer, `None` when idle/inactive;
        /// minor >= [`RENDERER_WORLD_VM_MINOR`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        world_wake_after_ms: Option<u32>,
        /// Whether the daemon holds a running world module, even while it is suspended or idle
        /// (minor >= [`RENDERER_WORLD_VM_MINOR`]). The broker sends
        /// [`RendererMessage::WorldStepInput`] only while the last answer said so; a theme
        /// without a world module, and a quarantined one, answers `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        world_active: bool,
    },

    SubmitCapture {
        output_id: u32,
        width: u32,
        height: u32,
        ring_slice: RingSlice,
        background_rgba: [f32; 4],
        output_stride: u32,
        output_size_bytes: u64,
        /// Evaluation clock matching the live desktop at capture time (`shader_clock_seconds`).
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        target_present_ns: u64,
        /// Logical pointer position for pointer-lit desktop accents/materials when permitted.
        #[serde(default, skip_serializing_if = "is_zero_f32_pair")]
        pointer_pos: [f32; 2],
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reduce_motion: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        high_contrast: bool,
        /// True when `Ctrl+Alt+Shift+E` disabled effects on this session.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        screen_effects_off: bool,
        /// True when any output shows a private field or SeedDesk host card.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        host_card_shown: bool,
        /// When true, composite live Normal-plane surfaces, output viewport/scale, desktop theme
        /// materials/accents, backdrop blurs, and sanitized theme module decorations in canonical
        /// SDR sRGB (still omitting output LUTs, `Exclusive`, auth, zoom, and screen post).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        composite_desktop: bool,
    },
    CaptureReady {
        output_id: u32,
        ok: bool,
        bytes_written: u64,
        error: Option<String>,
    },

    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    DrainAndExit,

    // Message numbers 18..=21 are unused (reserved after removing client retained scenes).
    SetOutputViewport {
        output_id: u32,
        origin_x: f32,
        origin_y: f32,
        scale_percent: u16,
    },
    /// Registers one immutable desktop raster image (wallpaper, icon, label)
    /// carried in a sealed `memfd` descriptor for `NodeKind::Image` lookups.
    RegisterRasterImage {
        resource_id: u64,
        width: u32,
        height: u32,
        size_bytes: u64,
        premultiplied: bool,
    },
    RasterImageStatus {
        resource_id: u64,
        ok: bool,
        error: Option<String>,
    },
    ReleaseRasterImage {
        resource_id: u64,
    },
    /// Sets the ordered live Wayland surface placements (windows, subsurfaces,
    /// popups, inlays, drag icons) for `(output_id, plane)` composited into
    /// subsequent frames on that output. Always empty on [`ScenePlaneKind::Exclusive`].
    SetFrameSurfaces {
        output_id: u32,
        plane: ScenePlaneKind,
        shell_above_clients: bool,
        surfaces: Vec<CompositedSurfacePlacement>,
        /// Deduplicated per-frame control lattices referenced by
        /// `CompositedSurfacePlacement::deform::lattice_index` (minor >= 15).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deform_lattices: Vec<SurfaceDeformLattice>,
    },
    /// Pipelined retained-scene delta batch sent ahead of `SubmitFrame` or
    /// `SubmitCapture` so intermediate desktop revisions produced between
    /// VBlanks or captures apply in strict causal order without extra round-trips.
    ApplySceneDelta {
        plane: ScenePlaneKind,
        /// When `true`, targets the canonical capture stream rather than the
        /// live display plane tree.
        #[serde(default)]
        for_capture: bool,
        ring_slice: RingSlice,
        /// Expected `last_applied_sequence` on the daemon immediately before
        /// applying this batch (`None` for a full reset).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_prev_sequence: Option<u64>,
    },

    /// Requests off-thread preparation and atomic vblank activation of a Theme Bundle 2.0 (or
    /// Clear); SHA-256 verification, WGSL compile, WASM init, and readability audit MUST run off
    /// the vblank thread so frame pacing is never stalled.
    StageThemeBundle {
        /// Theme reference: built-in name (`"original"`, `"paper"`, `"sci-fi"`,
        /// `"conversation-pit"`) or asset-repository reference
        /// (`"repository:<repo>:<id>"`).
        theme_name: String,
        /// Absolute directory holding the materialized bundle files (`theme.json`
        /// plus relative assets/WGSL/WASM) for asset-repository themes, or `None`
        /// for built-in themes and `Clear`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bundle_dir: Option<String>,
        trust_mode: ThemeBundleTrustMode,
    },

    /// Session-wide world-module step input and policy snapshot (minor >=
    /// [`RENDERER_WORLD_VM_MINOR`]). Carries bounded anonymized events, anonymized window rects,
    /// optional per-surface `eval_window_lattice` requests, and world policy flags.
    WorldStepInput {
        /// Optional session clock in milliseconds (on the same clock as event timestamps) used to
        /// advance `WorldVmRunner` immediately when present; `SubmitFrame` also advances at
        /// `target_present_ns / 1_000_000.0`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        now_ms: Option<f64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        events: Vec<WireWorldEvent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        windows: Vec<WireWindowRect>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lattice_requests: Vec<WireWindowLatticeRequest>,
        #[serde(default)]
        audio_enabled: bool,
        #[serde(default)]
        allow_window_geometry: bool,
        #[serde(default)]
        allow_window_deform: bool,
        #[serde(default)]
        pointer_withheld: bool,
        #[serde(default)]
        host_card_shown: bool,
        /// The unused chrome the theme may decorate, granted by the broker (minor >=
        /// [`RENDERER_CHROME_SLOTS_MINOR`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        chrome_slots: Vec<WireChromeSlot>,
        /// The theme's access names `LinkControls`: its module may be told controls changing
        /// and decorate panel-bar slots.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_link_controls: bool,
        /// The theme's access names `ReactToWindows`: its module may decorate title-bar slots.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_window_title_slots: bool,
    },

    /// Notifies the daemon that `output_id` was unplugged or disabled so it drops its swapchain,
    /// render targets and lockdown state and recomputes session-wide `WorldPolicy` (minor
    /// >= [`RENDERER_WORLD_VM_MINOR`]).
    DropOutput {
        output_id: u32,
    },

    /// `output_id` is now drawn without the daemon (direct scanout, or the broker's own renderer),
    /// so what its last `SubmitFrame` locked down no longer holds. Only its lockdown state goes
    /// and session-wide `WorldPolicy` is recomputed; its swapchain, colour and viewport stay for
    /// the next `SubmitFrame` (minor >= [`RENDERER_WORLD_VM_MINOR`]).
    ClearOutputLockdown {
        output_id: u32,
    },
}

impl RendererMessage {
    #[must_use]
    pub const fn msg_type(&self) -> u16 {
        match self {
            Self::RendererHello { .. } => 1,
            Self::RendererReady { .. } => 2,
            Self::ConfigureOutputSwapchain { .. } => 3,
            Self::OutputSwapchainReady { .. } => 4,
            Self::SetOutputColor { .. } => 5,
            Self::SetSourceColorDescription { .. } => 6,
            Self::DropSourceColorDescription { .. } => 7,
            Self::RegisterClientBuffer { .. } => 8,
            Self::ClientBufferStatus { .. } => 9,
            Self::ReleaseClientBuffer { .. } => 10,
            Self::SubmitFrame { .. } => 11,
            Self::FrameReady { .. } => 12,
            Self::SubmitCapture { .. } => 13,
            Self::CaptureReady { .. } => 14,
            Self::Ping { .. } => 15,
            Self::Pong { .. } => 16,
            Self::DrainAndExit => 17,
            // Message numbers 18..=21 are unused.
            Self::SetOutputViewport { .. } => 22,
            Self::RegisterRasterImage { .. } => 23,
            Self::RasterImageStatus { .. } => 24,
            Self::ReleaseRasterImage { .. } => 25,
            Self::SetFrameSurfaces { .. } => 26,
            Self::ApplySceneDelta { .. } => 27,
            Self::StageThemeBundle { .. } => 28,
            Self::WorldStepInput { .. } => 29,
            Self::DropOutput { .. } => 30,
            Self::ClearOutputLockdown { .. } => 31,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::SetOutputColor {
                matrix_3x3,
                opacity,
                ..
            } => {
                validate_matrix_f32(matrix_3x3, "SetOutputColor.matrix_3x3")?;
                ensure!(
                    opacity.is_finite() && (0.0..=1.0).contains(opacity),
                    "SetOutputColor.opacity must be finite and in 0.0..=1.0"
                );
            }
            Self::SetSourceColorDescription { matrix_3x3, .. } => {
                validate_matrix_f32(matrix_3x3, "SetSourceColorDescription.matrix_3x3")?;
            }
            Self::SubmitFrame {
                background_rgba,
                pointer_pos,
                pointer_vel,
                ..
            } => {
                ensure!(
                    background_rgba.iter().all(|c| c.is_finite()),
                    "SubmitFrame.background_rgba must be finite"
                );
                ensure!(
                    pointer_pos.iter().all(|c| c.is_finite()),
                    "SubmitFrame.pointer_pos must be finite"
                );
                ensure!(
                    pointer_vel.iter().all(|c| c.is_finite()),
                    "SubmitFrame.pointer_vel must be finite"
                );
            }
            Self::FrameReady {
                damage,
                synth_voices,
                world_wake_after_ms,
                ..
            } => {
                for rect in damage {
                    ensure!(
                        rect.x.is_finite()
                            && rect.y.is_finite()
                            && rect.width.is_finite()
                            && rect.height.is_finite()
                            && rect.width >= 0.0
                            && rect.height >= 0.0,
                        "FrameReady.damage contains invalid rectangle"
                    );
                }
                ensure!(
                    synth_voices.len() <= MAX_WORLD_SYNTH_VOICES,
                    "FrameReady.synth_voices count {} exceeds MAX_WORLD_SYNTH_VOICES ({MAX_WORLD_SYNTH_VOICES})",
                    synth_voices.len()
                );
                for voice in synth_voices {
                    voice.validate()?;
                }
                if let Some(wake_ms) = world_wake_after_ms {
                    ensure!(
                        *wake_ms <= MAX_WORLD_WAKE_AFTER_MS,
                        "FrameReady.world_wake_after_ms {wake_ms} exceeds MAX_WORLD_WAKE_AFTER_MS ({MAX_WORLD_WAKE_AFTER_MS})"
                    );
                }
            }
            Self::SubmitCapture {
                width,
                height,
                background_rgba,
                output_stride,
                output_size_bytes,
                pointer_pos,
                ..
            } => {
                ensure!(
                    *width > 0 && *height > 0,
                    "SubmitCapture dimensions must be positive"
                );
                ensure!(
                    background_rgba.iter().all(|c| c.is_finite()),
                    "SubmitCapture.background_rgba must be finite"
                );
                ensure!(
                    pointer_pos.iter().all(|c| c.is_finite()),
                    "SubmitCapture.pointer_pos must be finite"
                );
                let min_stride = width
                    .checked_mul(4)
                    .context("SubmitCapture minimum stride overflow")?;
                ensure!(
                    *output_stride >= min_stride,
                    "SubmitCapture stride {} is smaller than width*4 ({min_stride})",
                    output_stride
                );
                let required_bytes = u64::from(*output_stride)
                    .checked_mul(u64::from(*height))
                    .context("SubmitCapture byte size overflow")?;
                ensure!(
                    *output_size_bytes >= required_bytes,
                    "SubmitCapture output_size_bytes {} is smaller than stride*height ({required_bytes})",
                    output_size_bytes
                );
            }
            Self::ConfigureOutputSwapchain {
                width,
                height,
                scale_percent,
                slots,
                ..
            } => {
                ensure!(
                    *width > 0 && *height > 0,
                    "ConfigureOutputSwapchain dimensions must be positive"
                );
                ensure!(
                    *scale_percent >= 1,
                    "ConfigureOutputSwapchain scale_percent must be positive"
                );
                ensure!(
                    !slots.is_empty() && slots.len() <= MAX_RENDERER_MESSAGE_FDS,
                    "ConfigureOutputSwapchain slot count {} out of range 1..={MAX_RENDERER_MESSAGE_FDS}",
                    slots.len()
                );
            }
            Self::SetOutputViewport {
                origin_x,
                origin_y,
                scale_percent,
                ..
            } => {
                ensure!(
                    origin_x.is_finite() && origin_y.is_finite(),
                    "SetOutputViewport origin must be finite"
                );
                ensure!(
                    (MIN_OUTPUT_SCALE_PERCENT..=MAX_OUTPUT_SCALE_PERCENT).contains(scale_percent),
                    "SetOutputViewport scale_percent {scale_percent} outside {MIN_OUTPUT_SCALE_PERCENT}..={MAX_OUTPUT_SCALE_PERCENT}"
                );
            }
            Self::RegisterClientBuffer {
                damage: Some(damage),
                ..
            } => {
                ensure!(
                    damage.rects.len() <= MAX_PIXEL_RECTS,
                    "RegisterClientBuffer damage count {} exceeds MAX_PIXEL_RECTS ({MAX_PIXEL_RECTS})",
                    damage.rects.len()
                );
            }
            Self::RegisterRasterImage {
                resource_id,
                width,
                height,
                size_bytes,
                ..
            } => {
                ensure!(
                    *resource_id != 0,
                    "RegisterRasterImage resource_id must be non-zero"
                );
                ensure!(
                    *width > 0
                        && *height > 0
                        && *width <= MAX_RASTER_IMAGE_DIMENSION
                        && *height <= MAX_RASTER_IMAGE_DIMENSION,
                    "RegisterRasterImage dimensions {width}x{height} outside 1..={MAX_RASTER_IMAGE_DIMENSION}"
                );
                let expected = u64::from(*width)
                    .checked_mul(u64::from(*height))
                    .and_then(|pixels| pixels.checked_mul(4))
                    .context("RegisterRasterImage byte size overflow")?;
                ensure!(
                    *size_bytes == expected && *size_bytes <= MAX_RASTER_IMAGE_BYTES,
                    "RegisterRasterImage size_bytes {size_bytes} invalid for {width}x{height} (expected {expected}, max {MAX_RASTER_IMAGE_BYTES})"
                );
            }
            Self::RasterImageStatus { resource_id, .. }
            | Self::ReleaseRasterImage { resource_id } => {
                ensure!(
                    *resource_id != 0,
                    "raster image message resource_id must be non-zero"
                );
            }
            Self::SetFrameSurfaces {
                plane,
                surfaces,
                deform_lattices,
                ..
            } => {
                ensure!(
                    surfaces.len() <= MAX_FRAME_SURFACES,
                    "SetFrameSurfaces count {} exceeds MAX_FRAME_SURFACES ({MAX_FRAME_SURFACES})",
                    surfaces.len()
                );
                ensure!(
                    deform_lattices.len() <= MAX_FRAME_DEFORM_LATTICES,
                    "SetFrameSurfaces deform_lattices count {} exceeds MAX_FRAME_DEFORM_LATTICES ({MAX_FRAME_DEFORM_LATTICES})",
                    deform_lattices.len()
                );
                ensure!(
                    *plane != ScenePlaneKind::Exclusive
                        || (surfaces.is_empty() && deform_lattices.is_empty()),
                    "SetFrameSurfaces on Exclusive plane must be empty"
                );
                for lattice in deform_lattices {
                    lattice.validate()?;
                }
                for surface in surfaces {
                    ensure!(
                        surface.surface_id != 0,
                        "CompositedSurfacePlacement surface_id must be non-zero"
                    );
                    ensure!(
                        surface.bounds.iter().all(|v| v.is_finite())
                            && surface.bounds[2] >= 0.0
                            && surface.bounds[3] >= 0.0,
                        "CompositedSurfacePlacement bounds invalid"
                    );
                    ensure!(
                        surface.source_rect.iter().all(|v| v.is_finite())
                            && surface.source_rect[2] >= 0.0
                            && surface.source_rect[3] >= 0.0,
                        "CompositedSurfacePlacement source_rect invalid"
                    );
                    if let Some(clip) = surface.clip {
                        ensure!(
                            clip.iter().all(|v| v.is_finite()) && clip[2] >= 0.0 && clip[3] >= 0.0,
                            "CompositedSurfacePlacement clip invalid"
                        );
                    }
                    ensure!(
                        surface.corner_radius.is_finite() && surface.corner_radius >= 0.0,
                        "CompositedSurfacePlacement corner_radius must be finite and non-negative"
                    );
                    ensure!(
                        surface.opacity.is_finite() && (0.0..=1.0).contains(&surface.opacity),
                        "CompositedSurfacePlacement opacity must be finite and in 0.0..=1.0"
                    );
                    if let Some(deform) = &surface.deform {
                        deform.validate(deform_lattices.len())?;
                    }
                    if let Some(effect) = &surface.effect {
                        effect.validate()?;
                    }
                    if let Some(chrome) = &surface.chrome {
                        chrome.validate()?;
                    }
                }
            }
            Self::ApplySceneDelta {
                plane,
                for_capture,
                ring_slice,
                ..
            } => {
                ensure!(
                    !(*for_capture && *plane == ScenePlaneKind::Exclusive),
                    "ApplySceneDelta for_capture must not target Exclusive plane"
                );
                ensure!(
                    !ring_slice.is_empty(),
                    "ApplySceneDelta ring_slice must not be empty"
                );
                let end = (ring_slice.offset as usize)
                    .checked_add(ring_slice.len as usize)
                    .context("ApplySceneDelta ring_slice overflow")?;
                ensure!(
                    end <= SCENE_RING_BYTES,
                    "ApplySceneDelta ring_slice end {end} exceeds SCENE_RING_BYTES ({SCENE_RING_BYTES})"
                );
            }
            Self::StageThemeBundle {
                theme_name,
                bundle_dir,
                trust_mode,
            } => {
                ensure!(
                    !theme_name.is_empty() && theme_name.len() <= MAX_THEME_NAME_BYTES,
                    "StageThemeBundle theme_name length {} outside 1..={MAX_THEME_NAME_BYTES}",
                    theme_name.len()
                );
                ensure!(
                    theme_name.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'-' | b'_' | b'.' | b':')),
                    "StageThemeBundle theme_name contains invalid characters"
                );
                match trust_mode {
                    ThemeBundleTrustMode::Clear
                    | ThemeBundleTrustMode::BuiltIn
                    | ThemeBundleTrustMode::BuiltInGranted { .. } => {
                        ensure!(
                            bundle_dir.is_none(),
                            "StageThemeBundle Clear/BuiltIn must not carry a bundle_dir"
                        );
                    }
                    ThemeBundleTrustMode::AssetRepoExternal
                    | ThemeBundleTrustMode::AssetRepoCoDevApproved
                    | ThemeBundleTrustMode::AssetRepoExternalApproved { .. }
                    | ThemeBundleTrustMode::AssetRepoExternalSighted { .. }
                    | ThemeBundleTrustMode::AssetRepoGranted { .. } => {
                        ensure!(
                            !matches!(
                                trust_mode,
                                ThemeBundleTrustMode::AssetRepoGranted {
                                    authority: ThemeRepositoryAuthority::External {
                                        module_sha256: None
                                    },
                                    permissions: ThemeBundlePermissions {
                                        run_module: true,
                                        ..
                                    },
                                    ..
                                }
                            ),
                            "StageThemeBundle requires the approved external module digest"
                        );
                        let dir = bundle_dir.as_deref().context(
                            "StageThemeBundle asset repository mode requires bundle_dir",
                        )?;
                        ensure!(
                            !dir.is_empty()
                                && dir.len() <= MAX_THEME_BUNDLE_DIR_BYTES
                                && dir.starts_with('/')
                                && !dir.contains('\0'),
                            "StageThemeBundle bundle_dir must be a bounded absolute path without NUL"
                        );
                    }
                }
            }
            Self::WorldStepInput {
                now_ms,
                events,
                windows,
                lattice_requests,
                chrome_slots,
                ..
            } => {
                ensure!(
                    chrome_slots.len() <= MAX_WORLD_CHROME_SLOTS,
                    "WorldStepInput.chrome_slots count {} exceeds MAX_WORLD_CHROME_SLOTS ({MAX_WORLD_CHROME_SLOTS})",
                    chrome_slots.len()
                );
                for slot in chrome_slots {
                    slot.validate()?;
                }
                if let Some(now) = now_ms {
                    ensure!(now.is_finite(), "WorldStepInput.now_ms must be finite");
                }
                ensure!(
                    events.len() <= MAX_WORLD_STEP_EVENTS,
                    "WorldStepInput.events count {} exceeds MAX_WORLD_STEP_EVENTS ({MAX_WORLD_STEP_EVENTS})",
                    events.len()
                );
                for event in events {
                    event.validate()?;
                }
                ensure!(
                    windows.len() <= MAX_WORLD_STEP_WINDOWS,
                    "WorldStepInput.windows count {} exceeds MAX_WORLD_STEP_WINDOWS ({MAX_WORLD_STEP_WINDOWS})",
                    windows.len()
                );
                for window in windows {
                    window.validate()?;
                }
                ensure!(
                    lattice_requests.len() <= MAX_WORLD_LATTICE_REQUESTS,
                    "WorldStepInput.lattice_requests count {} exceeds MAX_WORLD_LATTICE_REQUESTS ({MAX_WORLD_LATTICE_REQUESTS})",
                    lattice_requests.len()
                );
                let mut seen_surfaces = std::collections::BTreeSet::new();
                for request in lattice_requests {
                    request.validate()?;
                    ensure!(
                        seen_surfaces.insert(request.surface_id),
                        "WorldStepInput.lattice_requests contains duplicate surface_id {}",
                        request.surface_id
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn validate_matrix_f32(matrix: &[[f32; 3]; 3], field: &str) -> Result<()> {
    ensure!(
        matrix.iter().flatten().all(|v| v.is_finite()),
        "{field} contains non-finite value"
    );
    Ok(())
}

/// Fast, provably conservative upper bound on the serialized JSON payload size of a valid
/// [`RendererMessage::SetFrameSurfaces`]. Callers can skip exact serialization whenever this
/// bound is `<= max_payload_bytes`, falling back to [`renderer_message_fits_limit`] only when a
/// crowded frame could approach the cap.
#[must_use]
pub fn frame_surfaces_wire_upper_bound(
    surfaces: &[CompositedSurfacePlacement],
    deform_lattices: &[SurfaceDeformLattice],
) -> usize {
    // Worst-case JSON bytes (keys + punctuation + 20-char u64 + 16-char finite f32):
    // envelope <= 160, plain placement <= 560, optional deform <= 320,
    // optional effect (incl. 64-byte shader name, 16 uniforms, unscaled_size, morph_reach) <= 780,
    // optional chrome (incl. optional clip & opacity) <= 440,
    // lattice header <= 192, offset pair <= 40, shade scalar <= 20.
    let mut bound: usize = 160;
    for placement in surfaces {
        bound = bound.saturating_add(560);
        if placement.deform.is_some() {
            bound = bound.saturating_add(320);
        }
        if placement.effect.is_some() {
            bound = bound.saturating_add(780);
        }
        if placement.chrome.is_some() {
            bound = bound.saturating_add(440);
        }
    }
    for lattice in deform_lattices {
        bound = bound
            .saturating_add(192)
            .saturating_add(lattice.offsets.len().saturating_mul(40))
            .saturating_add(lattice.shade.len().saturating_mul(20));
    }
    bound
}

/// Measures the exact serialized JSON payload size of `msg` without allocating, returning
/// whether it fits within `max_payload_bytes` (clamped to [`MAX_RENDERER_MESSAGE_BYTES`]).
pub fn renderer_message_fits_limit(
    msg: &RendererMessage,
    max_payload_bytes: usize,
) -> Result<bool> {
    let limit = max_payload_bytes.min(MAX_RENDERER_MESSAGE_BYTES);
    struct CountingWriter(usize);
    impl io::Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = CountingWriter(0);
    serde_json::to_writer(&mut counter, msg).context("measure RendererMessage JSON size")?;
    Ok(counter.0 <= limit)
}

/// Measures the exact serialized JSON payload size of `msg` without allocating, returning
/// whether it fits within [`MAX_RENDERER_MESSAGE_BYTES`].
pub fn renderer_message_fits_wire_limit(msg: &RendererMessage) -> Result<bool> {
    renderer_message_fits_limit(msg, MAX_RENDERER_MESSAGE_BYTES)
}

pub fn encode_renderer_frame(seq: u64, msg: &RendererMessage) -> Result<Vec<u8>> {
    msg.validate()?;
    let payload = serde_json::to_vec(msg).context("serialize RendererMessage")?;
    let header = RendererMessageHeader::new(msg.msg_type(), seq, payload.len())?;
    let mut frame = Vec::with_capacity(RENDERER_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&header.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_renderer_frame(frame: &[u8]) -> Result<(u64, RendererMessage)> {
    let (header, msg) = decode_renderer_frame_with_header(frame)?;
    Ok((header.seq, msg))
}

fn decode_renderer_frame_with_header(
    frame: &[u8],
) -> Result<(RendererMessageHeader, RendererMessage)> {
    ensure!(
        frame.len() >= RENDERER_HEADER_BYTES,
        "renderer frame too short: {} bytes (minimum {RENDERER_HEADER_BYTES})",
        frame.len()
    );
    let header = RendererMessageHeader::from_le_bytes(&frame[..RENDERER_HEADER_BYTES])?;
    let expected_len = RENDERER_HEADER_BYTES
        .checked_add(header.payload_len as usize)
        .context("renderer frame length overflow")?;
    ensure!(
        frame.len() == expected_len,
        "renderer frame byte length {} does not match header payload_len {} (+{RENDERER_HEADER_BYTES})",
        frame.len(),
        header.payload_len
    );
    let msg: RendererMessage = serde_json::from_slice(&frame[RENDERER_HEADER_BYTES..])
        .context("deserialize RendererMessage")?;
    ensure!(
        msg.msg_type() == header.msg_type,
        "renderer header msg_type {} disagrees with payload variant {}",
        header.msg_type,
        msg.msg_type()
    );
    msg.validate()?;
    Ok((header, msg))
}

pub fn encode_transfer_luts_blob(channels: &[&[u16]; 3]) -> Result<Vec<u8>> {
    let mut total_samples: usize = 0;
    for samples in channels {
        ensure!(
            (2..=MAX_TRANSFER_LUT_SAMPLES).contains(&samples.len()),
            "transfer LUT channel must hold 2..={MAX_TRANSFER_LUT_SAMPLES} samples, got {}",
            samples.len()
        );
        ensure!(
            !samples.windows(2).any(|pair| pair[0] > pair[1]),
            "transfer LUT samples must be nondecreasing"
        );
        total_samples = total_samples
            .checked_add(samples.len())
            .context("transfer LUT sample count overflow")?;
    }
    let mut out = Vec::with_capacity(12 + total_samples * 2);
    for samples in channels {
        out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    }
    for samples in channels {
        for &entry in *samples {
            out.extend_from_slice(&entry.to_le_bytes());
        }
    }
    Ok(out)
}

pub fn decode_transfer_luts_blob(bytes: &[u8]) -> Result<[Vec<u16>; 3]> {
    ensure!(
        bytes.len() >= 12,
        "transfer LUT blob too short ({} bytes, need at least 12)",
        bytes.len()
    );
    let counts = [
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize,
        u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize,
        u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize,
    ];
    let mut expected_bytes: usize = 12;
    for count in counts {
        ensure!(
            (2..=MAX_TRANSFER_LUT_SAMPLES).contains(&count),
            "transfer LUT channel sample count {count} outside 2..={MAX_TRANSFER_LUT_SAMPLES}"
        );
        expected_bytes = expected_bytes
            .checked_add(count * 2)
            .context("transfer LUT byte length overflow")?;
    }
    ensure!(
        bytes.len() == expected_bytes,
        "transfer LUT blob length {} does not match header-declared {expected_bytes} bytes",
        bytes.len()
    );
    let mut offset = 12;
    let mut result: [Vec<u16>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (slot, count) in result.iter_mut().zip(counts) {
        let mut samples = Vec::with_capacity(count);
        for _ in 0..count {
            let value = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
            offset += 2;
            samples.push(value);
        }
        ensure!(
            !samples.windows(2).any(|pair| pair[0] > pair[1]),
            "transfer LUT samples must be nondecreasing"
        );
        *slot = samples;
    }
    Ok(result)
}

#[derive(Debug)]
// `RecvEvent` is a transient return value destructured immediately on the hot
// IPC loop; keep `RendererMessage` inline to avoid a per-message heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum RecvEvent {
    Message {
        seq: u64,
        proto_minor: u16,
        msg: RendererMessage,
        fds: Vec<OwnedFd>,
    },
    TimedOut,
    PeerClosed,
}

/// Target `SO_SNDBUF` / `SO_RCVBUF` requested on renderer `SOCK_SEQPACKET` endpoints so a full
/// [`MAX_RENDERER_MESSAGE_BYTES`] datagram plus queued messages fit above Linux's 212 KiB default.
const RENDERER_SOCKET_BUFFER_BYTES: libc::c_int = 512 * 1024;

/// Conservative kernel `sk_buff` / control-data headroom reserved beneath `SO_SNDBUF` when
/// computing the effective maximum payload a socket accepts without `EMSGSIZE`.
const SOCKET_SNDBUF_HEADROOM_BYTES: usize = 4096;

fn read_socket_buf_bytes(fd: BorrowedFd<'_>, opt: libc::c_int) -> Option<usize> {
    let mut val: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&val) as libc::socklen_t;
    // SAFETY: `fd` is a valid open socket descriptor; `val` and `len` point to live storage.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            opt,
            (&raw mut val).cast(),
            &mut len,
        )
    };
    (rc == 0 && val > 0).then_some(val as usize)
}

/// Raises `SO_SNDBUF` and `SO_RCVBUF` on a renderer `SOCK_SEQPACKET` descriptor to at least
/// [`RENDERER_SOCKET_BUFFER_BYTES`] (never shrinking a larger system default). Kernel clamping
/// (e.g. `net.core.wmem_max`) or `setsockopt` refusal is tolerated because
/// [`SeqpacketEndpoint::max_payload_bytes`] reads back the effective `SO_SNDBUF` limit.
pub fn configure_seqpacket_buffers(fd: BorrowedFd<'_>) {
    let target = RENDERER_SOCKET_BUFFER_BYTES as usize;
    for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        if read_socket_buf_bytes(fd, opt).is_some_and(|cur| cur >= target) {
            continue;
        }
        let val = RENDERER_SOCKET_BUFFER_BYTES;
        // SAFETY: `fd` is a valid open socket descriptor; `val` lives across the syscall.
        let _ = unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&raw const val).cast(),
                std::mem::size_of_val(&val) as libc::socklen_t,
            )
        };
    }
}

/// Non-blocking AF_UNIX SOCK_SEQPACKET endpoint carrying RendererMessages and SCM_RIGHTS FDs; wraps
/// its FD in EndOnDrop to call shutdown(SHUT_RDWR) on drop even if a concurrent fork inherited a
/// copy.
#[derive(Debug)]
pub struct SeqpacketEndpoint {
    fd: EndOnDrop<OwnedFd>,
}

impl SeqpacketEndpoint {
    pub fn socketpair() -> Result<(Self, Self)> {
        let (a, b) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            None,
        )
        .context("create AF_UNIX SOCK_SEQPACKET socketpair")?;
        configure_seqpacket_buffers(a.as_fd());
        configure_seqpacket_buffers(b.as_fd());
        Ok((
            Self {
                fd: EndOnDrop::new(a),
            },
            Self {
                fd: EndOnDrop::new(b),
            },
        ))
    }

    /// Adopts an existing pre-connected `SOCK_SEQPACKET` descriptor (for example,
    /// passed across `exec` via `--seeddesk-renderer-fd`), ensuring `O_NONBLOCK`
    /// and `FD_CLOEXEC` are enabled and requesting enlarged socket buffers.
    pub fn from_owned_fd(fd: OwnedFd) -> Result<Self> {
        let raw = fd.as_raw_fd();
        let mut sock_type: libc::c_int = 0;
        let mut opt_len = std::mem::size_of_val(&sock_type) as libc::socklen_t;
        // SAFETY: `raw` is owned by `fd`; `sock_type` and `opt_len` point to live storage.
        if unsafe {
            libc::getsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut sock_type).cast(),
                &mut opt_len,
            )
        } != 0
        {
            return Err(io::Error::last_os_error())
                .context("verify renderer socket SO_TYPE via getsockopt");
        }
        ensure!(
            sock_type == libc::SOCK_SEQPACKET,
            "renderer IPC descriptor has SO_TYPE={sock_type}, expected SOCK_SEQPACKET ({})",
            libc::SOCK_SEQPACKET
        );

        // SAFETY: `raw` is a valid open socket descriptor owned by `fd`.
        let fl = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if fl < 0 {
            return Err(io::Error::last_os_error()).context("read renderer socket flags");
        }
        // SAFETY: `raw` is a valid open socket descriptor owned by `fd`.
        if unsafe { libc::fcntl(raw, libc::F_SETFL, fl | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error()).context("set O_NONBLOCK on renderer socket");
        }
        // SAFETY: `raw` is a valid open socket descriptor owned by `fd`.
        let fd_flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        if fd_flags < 0 {
            return Err(io::Error::last_os_error()).context("read renderer socket FD flags");
        }
        // SAFETY: `raw` is a valid open socket descriptor owned by `fd`.
        if unsafe { libc::fcntl(raw, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error()).context("set FD_CLOEXEC on renderer socket");
        }
        configure_seqpacket_buffers(fd.as_fd());

        Ok(Self {
            fd: EndOnDrop::new(fd),
        })
    }

    /// Effective maximum serialized JSON payload bytes this socket can deliver in one
    /// `SOCK_SEQPACKET` datagram without `EMSGSIZE`: the lesser of [`MAX_RENDERER_MESSAGE_BYTES`]
    /// and the kernel-enforced `SO_SNDBUF` minus framing and `sk_buff` headroom.
    #[must_use]
    pub fn max_payload_bytes(&self) -> usize {
        read_socket_buf_bytes(self.fd.as_fd(), libc::SO_SNDBUF).map_or(
            MAX_RENDERER_MESSAGE_BYTES,
            |sndbuf| {
                sndbuf
                    .saturating_sub(RENDERER_HEADER_BYTES + SOCKET_SNDBUF_HEADROOM_BYTES)
                    .min(MAX_RENDERER_MESSAGE_BYTES)
            },
        )
    }

    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn send_message(
        &self,
        seq: u64,
        msg: &RendererMessage,
        fds: &[BorrowedFd<'_>],
    ) -> Result<()> {
        ensure!(
            fds.len() <= MAX_RENDERER_MESSAGE_FDS,
            "cannot send {} FDs in one renderer message (limit {MAX_RENDERER_MESSAGE_FDS})",
            fds.len()
        );
        let frame = encode_renderer_frame(seq, msg)?;
        let bound = SEND_WATCHDOG.within(SEND_BACKPRESSURE_TIMEOUT);

        loop {
            let mut cmsg_space =
                [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_RENDERER_MESSAGE_FDS))];
            let mut ancillary = SendAncillaryBuffer::new(&mut cmsg_space);
            if !fds.is_empty() && !ancillary.push(SendAncillaryMessage::ScmRights(fds)) {
                bail!(
                    "failed to pack {} FDs into SCM_RIGHTS control buffer",
                    fds.len()
                );
            }

            match sendmsg(
                self.fd.as_fd(),
                &[IoSlice::new(&frame)],
                &mut ancillary,
                SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
            ) {
                Ok(sent) => {
                    ensure!(
                        sent == frame.len(),
                        "incomplete SOCK_SEQPACKET send: wrote {sent} of {} bytes",
                        frame.len()
                    );
                    return Ok(());
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => {
                    if !seeddesk_wait::ready(
                        self.fd.as_fd(),
                        seeddesk_wait::Interest::Writable,
                        &bound,
                    )
                    .context("wait for renderer socket writability")?
                    {
                        bail!("timed out waiting for renderer socket to become writable");
                    }
                }
                Err(err) => {
                    return Err(io::Error::from(err)).context("send renderer SOCK_SEQPACKET frame");
                }
            }
        }
    }

    /// Receives the next message and MSG_CMSG_CLOEXEC FDs until bound passes (under the test
    /// harness, only once a test advances that watchdog's clock). Returns Ok(None) on both timeout
    /// and clean peer EOF; use recv_event to distinguish them.
    pub fn recv_message(
        &self,
        bound: &impl seeddesk_wait::Bound,
    ) -> Result<Option<(u64, RendererMessage, Vec<OwnedFd>)>> {
        match self.recv_event(bound)? {
            RecvEvent::Message { seq, msg, fds, .. } => Ok(Some((seq, msg, fds))),
            RecvEvent::TimedOut | RecvEvent::PeerClosed => Ok(None),
        }
    }

    /// Receives the next message, distinguishing TimedOut (bound passed on its own clock) from
    /// PeerClosed; kernel wait timeouts only end one wait early, so bound is re-checked each time a
    /// wait returns.
    pub fn recv_event(&self, bound: &impl seeddesk_wait::Bound) -> Result<RecvEvent> {
        // Allocate on the heap: 256 KiB + 24 B should not live on thread stacks.
        let mut buf = vec![0u8; RENDERER_HEADER_BYTES + MAX_RENDERER_MESSAGE_BYTES];
        let mut cmsg_space =
            [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_RENDERER_MESSAGE_FDS))];

        loop {
            let mut ancillary = RecvAncillaryBuffer::new(&mut cmsg_space);
            match recvmsg(
                self.fd.as_fd(),
                &mut [IoSliceMut::new(&mut buf)],
                &mut ancillary,
                RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
            ) {
                Ok(received) => {
                    // Always drain every transferred descriptor into OwnedFd FIRST so
                    // no error path below can ever leak a file descriptor.
                    let mut fds = Vec::new();
                    let mut unexpected_cmsg = false;
                    for cmsg in ancillary.drain() {
                        match cmsg {
                            RecvAncillaryMessage::ScmRights(iter) => {
                                fds.extend(iter);
                            }
                            _ => {
                                unexpected_cmsg = true;
                            }
                        }
                    }

                    if received.flags.contains(ReturnFlags::CTRUNC) {
                        bail!(
                            "renderer message control data truncated (exceeded {MAX_RENDERER_MESSAGE_FDS} FDs)"
                        );
                    }
                    if unexpected_cmsg {
                        bail!("renderer message contained unsupported ancillary control message");
                    }
                    if fds.len() > MAX_RENDERER_MESSAGE_FDS {
                        bail!(
                            "renderer message carried {} FDs, exceeding limit {MAX_RENDERER_MESSAGE_FDS}",
                            fds.len()
                        );
                    }
                    if received.flags.contains(ReturnFlags::TRUNC) {
                        bail!(
                            "renderer message payload truncated (exceeded {MAX_RENDERER_MESSAGE_BYTES} bytes)"
                        );
                    }
                    if received.bytes == 0 {
                        if !fds.is_empty() {
                            bail!("renderer peer sent empty payload with attached FDs");
                        }
                        return Ok(RecvEvent::PeerClosed);
                    }

                    let (header, msg) = decode_renderer_frame_with_header(&buf[..received.bytes])?;
                    return Ok(RecvEvent::Message {
                        seq: header.seq,
                        proto_minor: header.proto_minor,
                        msg,
                        fds,
                    });
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => {
                    if !seeddesk_wait::ready(
                        self.fd.as_fd(),
                        seeddesk_wait::Interest::Readable,
                        bound,
                    )
                    .context("wait for a renderer SOCK_SEQPACKET frame")?
                    {
                        return Ok(RecvEvent::TimedOut);
                    }
                }
                Err(err) => {
                    return Err(io::Error::from(err))
                        .context("receive renderer SOCK_SEQPACKET frame");
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct SealedMemfd {
    fd: OwnedFd,
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `SealedMemfd` exclusively owns its process-local mmap range and `OwnedFd`;
// moving ownership across threads does not alias `&mut [u8]`.
unsafe impl Send for SealedMemfd {}

// SAFETY: Through `&SealedMemfd` the mapping can only be read, and the
// descriptor only borrowed or duplicated, which any thread may do.
unsafe impl Sync for SealedMemfd {}

impl SealedMemfd {
    /// Creates a new anonymous `memfd` of `len` bytes, optionally applying
    /// `F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`, and maps it read/write.
    pub fn create(name: &str, len: usize, seal: bool) -> Result<Self> {
        ensure!(
            len > 0 && len <= MAX_SEALED_MEMFD_BYTES,
            "SealedMemfd size {len} outside allowed range 1..={MAX_SEALED_MEMFD_BYTES}"
        );
        let c_name = CString::new(name).context("SealedMemfd name must not contain NUL bytes")?;
        let flags = if seal {
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING
        } else {
            MemfdFlags::CLOEXEC
        };
        let fd = memfd_create(&c_name, flags).context("memfd_create failed")?;
        ftruncate(&fd, len as u64).context("ftruncate memfd failed")?;
        if seal {
            fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)
                .context("seal memfd against size changes")?;
        }
        Self::map_validated_fd(fd, len)
    }

    pub fn map_fd(fd: OwnedFd, len: usize) -> Result<Self> {
        ensure!(
            len > 0 && len <= MAX_SEALED_MEMFD_BYTES,
            "SealedMemfd mapped size {len} outside allowed range 1..={MAX_SEALED_MEMFD_BYTES}"
        );
        let stat = fstat(&fd).context("fstat received memfd")?;
        ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
            "received memfd must be a regular file"
        );
        let actual_size =
            u64::try_from(stat.st_size).context("received memfd has negative st_size")?;
        ensure!(
            actual_size >= len as u64,
            "received memfd size {actual_size} is smaller than requested {len} bytes"
        );
        Self::map_validated_fd(fd, len)
    }

    fn map_validated_fd(fd: OwnedFd, len: usize) -> Result<Self> {
        // SAFETY: `fd` is an open regular/memfd descriptor with verified size >= `len`;
        // `len > 0`; `MAP_SHARED` with `PROT_READ | PROT_WRITE` creates a fresh mapping
        // owned by this struct and released in `Drop`.
        let raw_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if raw_ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mmap SealedMemfd failed");
        }
        let ptr = NonNull::new(raw_ptr.cast::<u8>())
            .ok_or_else(|| anyhow::anyhow!("mmap returned null pointer"))?;
        Ok(Self { fd, ptr, len })
    }

    #[must_use]
    pub fn is_size_sealed(&self) -> bool {
        fcntl_get_seals(&self.fd)
            .map(|seals| seals.contains(SealFlags::SHRINK | SealFlags::GROW))
            .unwrap_or(false)
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` is a valid non-null `mmap` allocation of `self.len` bytes
        // for the lifetime of `&self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Mutable view of the mapped bytes.
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is a valid non-null `mmap` allocation of `self.len` bytes
        // mapped `PROT_READ | PROT_WRITE`, uniquely borrowed via `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    #[must_use]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn try_clone_fd(&self) -> Result<OwnedFd> {
        fcntl_dupfd_cloexec(&self.fd, 0).context("dup SealedMemfd descriptor with CLOEXEC")
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for SealedMemfd {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from a successful `libc::mmap` call
        // in `map_validated_fd` and are unmapped exactly once here.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn assert_roundtrip(base_seq: u64, messages: &[RendererMessage]) {
        for (idx, msg) in messages.iter().enumerate() {
            let seq = base_seq + idx as u64;
            let encoded = encode_renderer_frame(seq, msg).unwrap();
            let (decoded_seq, decoded_msg) = decode_renderer_frame(&encoded).unwrap();
            assert_eq!(decoded_seq, seq);
            assert_eq!(&decoded_msg, msg);
        }
    }

    #[track_caller]
    fn assert_invalid(messages: &[RendererMessage]) {
        for msg in messages {
            assert!(
                encode_renderer_frame(1, msg).is_err(),
                "expected validation failure for {msg:?}"
            );
        }
    }

    fn viewport(origin_x: f32, scale_percent: u16) -> RendererMessage {
        RendererMessage::SetOutputViewport {
            output_id: 80,
            origin_x,
            origin_y: 0.0,
            scale_percent,
        }
    }

    fn raster_img(resource_id: u64, width: u32, height: u32, size_bytes: u64) -> RendererMessage {
        RendererMessage::RegisterRasterImage {
            resource_id,
            width,
            height,
            size_bytes,
            premultiplied: true,
        }
    }

    fn stage_theme(
        theme_name: &str,
        bundle_dir: Option<&str>,
        trust_mode: ThemeBundleTrustMode,
    ) -> RendererMessage {
        RendererMessage::StageThemeBundle {
            theme_name: theme_name.into(),
            bundle_dir: bundle_dir.map(str::to_owned),
            trust_mode,
        }
    }

    /// A broker names damage to a daemon that knows none and the other way
    /// round: each then takes the buffer as changed whole. More rectangles
    /// than a region holds are refused.
    #[test]
    fn client_buffer_damage_is_optional_and_bounded() {
        let message = |damage: Option<ClientBufferDamage>| RendererMessage::RegisterClientBuffer {
            buffer_id: 8,
            surface_id: 99,
            backing: ClientBufferBacking::MemfdShm {
                width: 4,
                height: 4,
                stride: 16,
                size_bytes: 64,
                fourcc: SHM_ARGB8888_FOURCC,
            },
            damage,
        };
        let damage = |count: usize| {
            Some(ClientBufferDamage {
                base_buffer_id: 7,
                rects: vec![PixelRect::new(1, 1, 1, 1); count],
            })
        };
        assert!(message(damage(MAX_PIXEL_RECTS)).validate().is_ok());
        assert!(message(damage(MAX_PIXEL_RECTS + 1)).validate().is_err());

        // What a broker before minor 7 sends.
        let plain = serde_json::to_value(message(None)).unwrap();
        assert!(plain["RegisterClientBuffer"].get("damage").is_none());
        assert_eq!(
            serde_json::from_value::<RendererMessage>(plain).unwrap(),
            message(None)
        );
        // What a daemon before minor 7 reads: the fields it knows, the others
        // passed over, as this one passes over a later version's.
        let mut later = serde_json::to_value(message(damage(1))).unwrap();
        later["RegisterClientBuffer"]["from_a_later_minor"] = serde_json::json!([1, 2]);
        assert_eq!(
            serde_json::from_value::<RendererMessage>(later).unwrap(),
            message(damage(1))
        );
    }

    #[test]
    fn each_tier_word_names_exactly_its_tier() {
        for tier in RendererBackendKind::ALL {
            assert_eq!(RendererBackendKind::from_word(tier.word()), Some(tier));
        }
        assert_eq!(
            RendererBackendKind::ALL.map(RendererBackendKind::word),
            ["vulkan", "gles", "cpu"]
        );
        for other in ["", "Gles", "gles3", "auto", "broker", " cpu"] {
            assert_eq!(RendererBackendKind::from_word(other), None, "{other:?}");
        }
    }

    #[test]
    fn completed_gpu_time_is_optional_on_the_wire() {
        let mut gpu = CompletedGpuFrames::default();
        gpu.add(2_000);
        gpu.add(500);
        let timings = RendererPassTimings {
            total_us: 350,
            completed_gpu: Some(gpu),
            ..RendererPassTimings::default()
        };
        let mut value = serde_json::to_value(timings).unwrap();
        assert_eq!(
            serde_json::from_value::<RendererPassTimings>(value.clone()).unwrap(),
            timings
        );
        value.as_object_mut().unwrap().remove("completed_gpu");
        let older = serde_json::from_value::<RendererPassTimings>(value).unwrap();
        assert_eq!((older.total_us, older.completed_gpu), (350, None));
        assert!(serde_json::to_value(older)
            .unwrap()
            .get("completed_gpu")
            .is_none());
    }

    #[test]
    fn the_shown_slot_is_optional_on_the_wire() {
        let frame = |shown_slot| RendererMessage::SubmitFrame {
            output_id: 1,
            target_present_ns: 2,
            swapchain_slot: 0,
            plane: ScenePlaneKind::Normal,
            ring_slice: RingSlice::EMPTY,
            background_rgba: [0.0; 4],
            pointer_pos: [0.0; 2],
            pointer_vel: [0.0; 2],
            reduce_motion: false,
            high_contrast: false,
            screen_effects_off: false,
            host_card_shown: false,
            shown_slot,
            particles_ring_slice: None,
            background_only: false,
        };
        let mut named = serde_json::to_value(frame(Some(2))).unwrap();
        assert_eq!(
            serde_json::from_value::<RendererMessage>(named.clone()).unwrap(),
            frame(Some(2))
        );
        let removed = named["SubmitFrame"]
            .as_object_mut()
            .unwrap()
            .remove("shown_slot");
        assert_eq!(removed, Some(serde_json::json!(2)));
        assert_eq!(
            serde_json::from_value::<RendererMessage>(named.clone()).unwrap(),
            frame(None)
        );
        assert_eq!(serde_json::to_value(frame(None)).unwrap(), named);
        // So is a whole frame's `background_only`.
        assert!(named["SubmitFrame"].get("background_only").is_none());
        // A daemon of an earlier minor skips a field it does not know.
        named["SubmitFrame"]["of_a_later_minor"] = serde_json::json!(7);
        assert_eq!(
            serde_json::from_value::<RendererMessage>(named).unwrap(),
            frame(None)
        );
    }

    #[test]
    fn submit_capture_composited_fields_omit_on_default_and_decode_from_older_minor() {
        let capture = |composite_desktop: bool| RendererMessage::SubmitCapture {
            output_id: 3,
            width: 320,
            height: 240,
            ring_slice: RingSlice::EMPTY,
            background_rgba: [0.0, 0.0, 0.0, 1.0],
            output_stride: 320 * 4,
            output_size_bytes: 320 * 240 * 4,
            target_present_ns: if composite_desktop { 42_000_000 } else { 0 },
            pointer_pos: if composite_desktop {
                [12.5, 24.0]
            } else {
                [0.0; 2]
            },
            reduce_motion: composite_desktop,
            high_contrast: false,
            screen_effects_off: false,
            host_card_shown: composite_desktop,
            composite_desktop,
        };
        let mut rich = serde_json::to_value(capture(true)).unwrap();
        assert_eq!(
            serde_json::from_value::<RendererMessage>(rich.clone()).unwrap(),
            capture(true)
        );
        let fields = rich["SubmitCapture"].as_object_mut().unwrap();
        for key in [
            "target_present_ns",
            "pointer_pos",
            "reduce_motion",
            "host_card_shown",
            "composite_desktop",
        ] {
            assert!(
                fields.remove(key).is_some(),
                "expected {key} on rich capture"
            );
        }
        assert_eq!(
            serde_json::from_value::<RendererMessage>(rich.clone()).unwrap(),
            capture(false)
        );
        assert_eq!(serde_json::to_value(capture(false)).unwrap(), rich);
        rich["SubmitCapture"]["of_a_later_minor"] = serde_json::json!(true);
        assert_eq!(
            serde_json::from_value::<RendererMessage>(rich).unwrap(),
            capture(false)
        );
    }

    #[test]
    fn header_encodes_exact_24_byte_little_endian_layout_and_validates() {
        let header = RendererMessageHeader::new(11, 0x0102_0304_0506_0708, 4096).unwrap();
        let bytes = header.to_le_bytes();
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[0..4], b"SDR1");
        assert_eq!(&bytes[4..6], &RENDERER_PROTOCOL_MAJOR.to_le_bytes());
        assert_eq!(&bytes[6..8], &RENDERER_PROTOCOL_MINOR.to_le_bytes());
        assert_eq!(&bytes[8..10], &11u16.to_le_bytes());
        assert_eq!(&bytes[10..12], &0u16.to_le_bytes());
        assert_eq!(&bytes[12..20], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(&bytes[20..24], &4096u32.to_le_bytes());
        assert_eq!(
            RendererMessageHeader::from_le_bytes(&bytes).unwrap(),
            header
        );

        let mut bad = bytes;
        bad[0] = b'X';
        assert!(RendererMessageHeader::from_le_bytes(&bad).is_err());

        for other_major in [RENDERER_PROTOCOL_MAJOR - 1, RENDERER_PROTOCOL_MAJOR + 1] {
            let mut bad_ver = bytes;
            bad_ver[4..6].copy_from_slice(&other_major.to_le_bytes());
            assert!(RendererMessageHeader::from_le_bytes(&bad_ver).is_err());
        }

        let mut bad_len = bytes;
        bad_len[20..24].copy_from_slice(&((MAX_RENDERER_MESSAGE_BYTES as u32) + 1).to_le_bytes());
        assert!(RendererMessageHeader::from_le_bytes(&bad_len).is_err());

        assert!(RendererMessageHeader::from_le_bytes(&bytes[..23]).is_err());
    }

    #[test]
    fn all_six_message_groups_round_trip_with_exact_float_fidelity() {
        assert_roundtrip(
            1,
            &[
                RendererMessage::RendererHello {
                    protocol_major: 1,
                    protocol_minor: 0,
                    preferred_transport: TransportKind::DmaBufSyncFile,
                    allow_software_vulkan: true,
                    color_managed: true,
                },
                RendererMessage::RendererReady {
                    backend: RendererBackendKind::Vulkan,
                    transport: TransportKind::DmaBufSyncFile,
                    device_identity: "0000:01:00.0".into(),
                    fp16_linear_verified: true,
                    importable_formats: vec![DrmFormatModifier {
                        fourcc: u32::from_le_bytes(*b"AB24"),
                        modifier: 0,
                        plane_count: 1,
                        renderable: true,
                        sampleable: Some(true),
                    }],
                    build_id: "test-build-id".into(),
                },
                RendererMessage::ConfigureOutputSwapchain {
                    output_id: 1,
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 144_000,
                    scale_percent: 125,
                    slots: vec![
                        SwapchainSlotDesc::MemfdShm {
                            width: 1920,
                            height: 1080,
                            stride: 1920 * 4,
                            size_bytes: 1920 * 1080 * 4,
                        },
                        SwapchainSlotDesc::DmaBuf {
                            width: 1920,
                            height: 1080,
                            fourcc: u32::from_le_bytes(*b"XR24"),
                            modifier: 0,
                            planes: vec![DmaBufPlaneDesc {
                                fd_index: 0,
                                offset: 0,
                                stride: 1920 * 4,
                            }],
                        },
                    ],
                },
                RendererMessage::OutputSwapchainReady {
                    output_id: 1,
                    slot_count: 3,
                    accepted_transport: TransportKind::MemfdShm,
                },
                RendererMessage::SetOutputColor {
                    output_id: 1,
                    linear_mode: true,
                    matrix_3x3: [[1.0, 0.125, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.999_999_94]],
                    lut_ring_slice: Some(RingSlice {
                        offset: 64,
                        len: 24,
                    }),
                    opacity: 0.75,
                },
                RendererMessage::SetSourceColorDescription {
                    description_id: 42,
                    matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                    lut_ring_slice: None,
                    premultiplied: true,
                },
                RendererMessage::DropSourceColorDescription { description_id: 42 },
                RendererMessage::RegisterClientBuffer {
                    buffer_id: 7,
                    surface_id: 99,
                    backing: ClientBufferBacking::DmaBuf {
                        width: 640,
                        height: 480,
                        fourcc: u32::from_le_bytes(*b"AB24"),
                        modifier: 0x0100_0000_0000_0001,
                        y_inverted: false,
                        planes: vec![DmaBufPlaneDesc {
                            fd_index: 0,
                            offset: 0,
                            stride: 640 * 4,
                        }],
                    },
                    damage: None,
                },
                RendererMessage::RegisterClientBuffer {
                    buffer_id: 8,
                    surface_id: 99,
                    backing: ClientBufferBacking::MemfdShm {
                        width: 640,
                        height: 480,
                        stride: 640 * 4,
                        size_bytes: 640 * 480 * 4,
                        fourcc: SHM_XRGB8888_FOURCC,
                    },
                    damage: Some(ClientBufferDamage {
                        base_buffer_id: 7,
                        rects: vec![PixelRect::new(10, 20, 30, 40)],
                    }),
                },
                RendererMessage::ClientBufferStatus {
                    buffer_id: 7,
                    ok: true,
                    error: None,
                    reading: vec![5, 6],
                },
                RendererMessage::ReleaseClientBuffer { buffer_id: 7 },
                RendererMessage::SubmitFrame {
                    output_id: 1,
                    target_present_ns: 123_456_789,
                    swapchain_slot: 2,
                    plane: ScenePlaneKind::Exclusive,
                    ring_slice: RingSlice {
                        offset: 128,
                        len: 512,
                    },
                    background_rgba: [0.1, 0.2, 0.3, 1.0],
                    pointer_pos: [320.5, 240.25],
                    pointer_vel: [-12.5, 4.75],
                    reduce_motion: true,
                    high_contrast: false,
                    screen_effects_off: true,
                    host_card_shown: true,
                    shown_slot: Some(1),
                    particles_ring_slice: Some(RingSlice {
                        offset: 640,
                        len: 64,
                    }),
                    background_only: true,
                },
                RendererMessage::FrameReady {
                    output_id: 1,
                    swapchain_slot: 2,
                    status: FrameStatus::Rendered,
                    damage: vec![DamageRectF {
                        x: 10.0,
                        y: 20.0,
                        width: 100.0,
                        height: 50.0,
                    }],
                    has_render_done_fence: true,
                    has_active_animations: true,
                    reused_idle_frame: false,
                    timings: RendererPassTimings {
                        shell_us: 120,
                        windows_us: 230,
                        total_us: 350,
                        ..RendererPassTimings::default()
                    },
                    theme_settled: false,
                    synth_voices: vec![WireSynthVoice {
                        waveform: 3,
                        frequency_hz: 440.0,
                        duration_ms: 250.0,
                        gain: 0.25,
                        attack_ms: 4.0,
                        decay_ms: 120.0,
                        brightness: 0.65,
                        pan: -0.25,
                        time_ms: 12_345.5,
                    }],
                    world_wake_after_ms: Some(16),
                    world_active: true,
                },
                RendererMessage::SubmitCapture {
                    output_id: 1,
                    width: 320,
                    height: 240,
                    ring_slice: RingSlice::EMPTY,
                    background_rgba: [0.0, 0.0, 0.0, 1.0],
                    output_stride: 320 * 4,
                    output_size_bytes: 320 * 240 * 4,
                    target_present_ns: 123_456,
                    pointer_pos: [16.0, 24.0],
                    reduce_motion: false,
                    high_contrast: false,
                    screen_effects_off: false,
                    host_card_shown: false,
                    composite_desktop: true,
                },
                RendererMessage::CaptureReady {
                    output_id: 1,
                    ok: true,
                    bytes_written: 320 * 240 * 4,
                    error: None,
                },
                RendererMessage::Ping { nonce: 0xDEAD_BEEF },
                RendererMessage::Pong { nonce: 0xDEAD_BEEF },
                RendererMessage::DrainAndExit,
            ],
        );
    }

    #[test]
    fn malformed_frames_and_bound_violations_are_rejected() {
        let mut frame = encode_renderer_frame(1, &RendererMessage::Ping { nonce: 1 }).unwrap();
        frame[8..10].copy_from_slice(&16u16.to_le_bytes()); // Pong tag on Ping body
        assert!(decode_renderer_frame(&frame).is_err());

        let mut with_trailer =
            encode_renderer_frame(1, &RendererMessage::Ping { nonce: 1 }).unwrap();
        with_trailer.push(0);
        assert!(decode_renderer_frame(&with_trailer).is_err());

        assert_invalid(&[
            RendererMessage::SetOutputColor {
                output_id: 1,
                linear_mode: false,
                matrix_3x3: [[f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                lut_ring_slice: None,
                opacity: 1.0,
            },
            RendererMessage::RendererReady {
                backend: RendererBackendKind::Cpu,
                transport: TransportKind::MemfdShm,
                device_identity: "x".repeat(MAX_RENDERER_MESSAGE_BYTES + 16),
                fp16_linear_verified: true,
                importable_formats: Vec::new(),
                build_id: "b".into(),
            },
        ]);
    }

    #[test]
    fn seqpacket_endpoint_transfers_messages_and_scm_rights_fds_and_rejects_excess_fds() {
        let (broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();

        assert!(daemon.recv_message(&seeddesk_wait::Now).unwrap().is_none());

        let mut memfd = SealedMemfd::create("test-ring", 4096, true).unwrap();
        assert!(memfd.is_size_sealed());
        memfd.as_mut_slice()[0..8].copy_from_slice(b"SEEN_FD!");

        let hello = RendererMessage::RendererHello {
            protocol_major: RENDERER_PROTOCOL_MAJOR,
            protocol_minor: RENDERER_PROTOCOL_MINOR,
            preferred_transport: TransportKind::MemfdShm,
            allow_software_vulkan: true,
            color_managed: false,
        };
        broker.send_message(42, &hello, &[memfd.fd()]).unwrap();

        let (seq, received_msg, received_fds) = daemon
            .recv_message(&seeddesk_wait::Forever)
            .unwrap()
            .expect("message arrived");
        assert_eq!(seq, 42);
        assert_eq!(received_msg, hello);
        assert_eq!(received_fds.len(), 1);

        // Verify FD_CLOEXEC was applied by MSG_CMSG_CLOEXEC.
        // SAFETY: `received_fds[0]` is a live OwnedFd.
        let flags = unsafe { libc::fcntl(received_fds[0].as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && (flags & libc::FD_CLOEXEC) != 0);

        let mut mapped =
            SealedMemfd::map_fd(received_fds.into_iter().next().unwrap(), 4096).unwrap();
        assert_eq!(&mapped.as_slice()[0..8], b"SEEN_FD!");
        mapped.as_mut_slice()[8..12].copy_from_slice(b"BACK");
        assert_eq!(&memfd.as_slice()[8..12], b"BACK");

        let too_many: Vec<BorrowedFd<'_>> =
            (0..=MAX_RENDERER_MESSAGE_FDS).map(|_| memfd.fd()).collect();
        assert!(broker
            .send_message(43, &RendererMessage::Ping { nonce: 1 }, &too_many)
            .is_err());

        drop(broker);
        assert!(matches!(
            daemon.recv_event(&seeddesk_wait::Forever).unwrap(),
            RecvEvent::PeerClosed
        ));
    }

    #[test]
    fn transfer_lut_blob_round_trips_and_rejects_non_monotonic_curves() {
        let r = [0u16, 16384, 32768, 65535];
        let g = [0u16, 65535];
        let b = [100u16, 200, 65000];
        let blob = encode_transfer_luts_blob(&[&r, &g, &b]).unwrap();
        let decoded = decode_transfer_luts_blob(&blob).unwrap();
        assert_eq!(decoded[0], r);
        assert_eq!(decoded[1], g);
        assert_eq!(decoded[2], b);

        assert!(encode_transfer_luts_blob(&[&[10, 5], &g, &b]).is_err());
        assert!(decode_transfer_luts_blob(&blob[..blob.len() - 1]).is_err());
    }

    #[test]
    fn group8_viewport_raster_and_frame_surface_messages_round_trip_and_validate() {
        let surface = |buffer_id, bounds, source_rect, clip, corner_radius, opacity| {
            CompositedSurfacePlacement {
                surface_id: 42,
                buffer_id,
                bounds,
                source_rect,
                clip,
                corner_radius,
                opacity,
                layer: CompositedSurfaceLayer::Window,
                above_shell: false,
                color_description_id: None,
                y_inverted: false,
                shows_host_card: false,
                deform: None,
                effect: None,
                chrome: None,
            }
        };
        let valid = [
            viewport(3440.0, 150),
            raster_img(0xABCD_1234, 64, 32, 64 * 32 * 4),
            RendererMessage::RasterImageStatus {
                resource_id: 0xABCD_1234,
                ok: true,
                error: None,
            },
            RendererMessage::ReleaseRasterImage {
                resource_id: 0xABCD_1234,
            },
            RendererMessage::SetFrameSurfaces {
                output_id: 80,
                plane: ScenePlaneKind::Normal,
                shell_above_clients: true,
                surfaces: vec![surface(
                    99,
                    [100.0, 50.0, 1280.0, 720.0],
                    [0.0, 0.0, 1280.0, 720.0],
                    Some([100.0, 50.0, 1280.0, 720.0]),
                    12.0,
                    0.95,
                )],
                deform_lattices: Vec::new(),
            },
            RendererMessage::SetFrameSurfaces {
                output_id: 80,
                plane: ScenePlaneKind::Exclusive,
                shell_above_clients: true,
                surfaces: Vec::new(),
                deform_lattices: Vec::new(),
            },
        ];

        assert_eq!(valid[0].msg_type(), 22);
        assert_eq!(valid[1].msg_type(), 23);
        assert_eq!(valid[2].msg_type(), 24);
        assert_eq!(valid[3].msg_type(), 25);
        assert_eq!(valid[4].msg_type(), 26);
        assert_roundtrip(200, &valid);

        assert_invalid(&[
            viewport(f32::NAN, 100),
            viewport(0.0, 40),
            raster_img(0, 4, 4, 64),
            raster_img(1, 4, 4, 32),
            RendererMessage::ReleaseRasterImage { resource_id: 0 },
            RendererMessage::SetFrameSurfaces {
                output_id: 80,
                plane: ScenePlaneKind::Exclusive,
                shell_above_clients: true,
                surfaces: vec![surface(
                    0,
                    [0.0, 0.0, 100.0, 100.0],
                    [0.0; 4],
                    None,
                    0.0,
                    1.0,
                )],
                deform_lattices: Vec::new(),
            },
            RendererMessage::ApplySceneDelta {
                plane: ScenePlaneKind::Normal,
                for_capture: false,
                ring_slice: RingSlice::EMPTY,
                expected_prev_sequence: None,
            },
            RendererMessage::ApplySceneDelta {
                plane: ScenePlaneKind::Exclusive,
                for_capture: true,
                ring_slice: RingSlice {
                    offset: 64,
                    len: 32,
                },
                expected_prev_sequence: None,
            },
        ]);
        assert_roundtrip(
            99,
            &[RendererMessage::ApplySceneDelta {
                plane: ScenePlaneKind::Normal,
                for_capture: false,
                ring_slice: RingSlice {
                    offset: 64,
                    len: 128,
                },
                expected_prev_sequence: Some(41),
            }],
        );

        let approved = ThemeBundleTrustMode::AssetRepoExternalApproved {
            module_sha256: [7; 32],
        };
        let base = "/home/user/.local/share/seeddesk/asset-themes/bundles/demo/ocean";
        assert_roundtrip(
            100,
            &[
                stage_theme("paper", None, ThemeBundleTrustMode::BuiltIn),
                stage_theme("original", None, ThemeBundleTrustMode::Clear),
                stage_theme(
                    "repository:demo:ocean",
                    Some(&format!("{base}/aaaa")),
                    ThemeBundleTrustMode::AssetRepoExternal,
                ),
                stage_theme(
                    "repository:demo:ocean",
                    Some(&format!("{base}/bbbb")),
                    ThemeBundleTrustMode::AssetRepoCoDevApproved,
                ),
                stage_theme(
                    "repository:demo:ocean",
                    Some(&format!("{base}/cccc")),
                    approved,
                ),
            ],
        );
        assert_invalid(&[
            stage_theme("", None, ThemeBundleTrustMode::Clear),
            stage_theme("Paper", None, ThemeBundleTrustMode::BuiltIn),
            stage_theme(
                "paper",
                Some("/tmp/unexpected"),
                ThemeBundleTrustMode::BuiltIn,
            ),
            stage_theme(
                "repository:demo:ocean",
                None,
                ThemeBundleTrustMode::AssetRepoExternal,
            ),
            stage_theme(
                "repository:demo:ocean",
                Some("relative/path"),
                ThemeBundleTrustMode::AssetRepoCoDevApproved,
            ),
            stage_theme("repository:demo:ocean", None, approved),
        ]);
    }

    #[test]
    fn an_external_approval_reaches_only_a_daemon_that_knows_it_and_an_unknown_trust_is_refused() {
        use ThemeBundleTrustMode::{AssetRepoCoDevApproved, AssetRepoExternal, BuiltIn, Clear};
        let approved = ThemeBundleTrustMode::AssetRepoExternalApproved {
            module_sha256: [7; 32],
        };
        let repository = ThemeBundleTrustMode::AssetRepoGranted {
            request_sha256: [5; 32],
            manifest_sha256: [6; 32],
            authority: ThemeRepositoryAuthority::External {
                module_sha256: Some([7; 32]),
            },
            permissions: ThemeBundlePermissions {
                run_module: true,
                ..Default::default()
            },
        };
        for mode in [
            approved,
            AssetRepoExternal,
            AssetRepoCoDevApproved,
            ThemeBundleTrustMode::AssetRepoExternalSighted {
                module_sha256: Some([7; 32]),
            },
            ThemeBundleTrustMode::AssetRepoExternalSighted {
                module_sha256: None,
            },
            repository,
        ] {
            for minor in 0..RENDERER_REPOSITORY_PERMISSIONS_MINOR {
                assert_eq!(mode.for_peer(minor), Clear, "minor {minor}");
            }
            for minor in [
                RENDERER_REPOSITORY_PERMISSIONS_MINOR,
                RENDERER_PROTOCOL_MINOR,
                u16::MAX,
            ] {
                assert_eq!(mode.for_peer(minor), mode);
            }
        }
        let unverified = ThemeBundleTrustMode::AssetRepoGranted {
            request_sha256: [5; 32],
            manifest_sha256: [6; 32],
            authority: ThemeRepositoryAuthority::External {
                module_sha256: None,
            },
            permissions: ThemeBundlePermissions {
                run_module: true,
                ..Default::default()
            },
        };
        let package = |mode| {
            stage_theme(
                "repository:demo:ocean",
                Some("/home/user/themes/demo/ocean/aaaa"),
                mode,
            )
        };
        assert!(package(unverified).validate().is_err());
        assert_roundtrip(101, &[package(repository)]);
        assert!(stage_theme("repository:demo:ocean", None, repository)
            .validate()
            .is_err());

        let granted = ThemeBundleTrustMode::BuiltInGranted {
            manifest_sha256: [7; 32],
            permissions: ThemeBundlePermissions {
                read_pointer: true,
                ..Default::default()
            },
        };
        for mode in [BuiltIn, granted] {
            assert_eq!(mode.for_peer(9), Clear);
            assert_eq!(mode.for_peer(RENDERER_PROTOCOL_MINOR), mode);
        }

        let message = stage_theme(
            "repository:demo:ocean",
            Some("/home/user/themes/demo/ocean/aaaa"),
            approved,
        );
        let written = serde_json::to_value(&message).unwrap();
        let decoded = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = written.clone();
            change(&mut value["StageThemeBundle"]);
            let payload = serde_json::to_vec(&value).unwrap();
            let mut frame = RendererMessageHeader::new(message.msg_type(), 1, payload.len())
                .unwrap()
                .to_le_bytes()
                .to_vec();
            frame.extend_from_slice(&payload);
            decode_renderer_frame(&frame)
        };
        assert_eq!(decoded(&|_| ()).unwrap().1, message);
        let digest = serde_json::json!(vec![7u8; 32]);
        let short = serde_json::json!(vec![7u8; 31]);
        for unknown in [
            serde_json::json!("AssetRepoExternalApproved"),
            serde_json::json!({ "AssetRepoExternalApproved": {} }),
            serde_json::json!({ "AssetRepoExternalApproved": true }),
            serde_json::json!({ "AssetRepoExternalApproved": { "module_sha256": short } }),
            serde_json::json!({ "AssetRepoExternalApproved": { "module_sha256": null } }),
            serde_json::json!({ "AssetRepoExternalApprovedLater": { "module_sha256": digest } }),
            serde_json::json!({ "assetrepoexternalapproved": { "module_sha256": digest } }),
            serde_json::json!(""),
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(4),
        ] {
            let refused = decoded(&|stage| stage["trust_mode"] = unknown.clone());
            assert!(refused.is_err(), "{unknown}");
        }
        assert!(decoded(&|stage| {
            stage.as_object_mut().unwrap().remove("trust_mode");
        })
        .is_err());
    }

    #[test]
    fn a_received_message_names_the_minor_version_its_sender_was_built_with() {
        let (broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();
        let message = RendererMessage::Ping { nonce: 3 };
        daemon.send_message(1, &message, &[]).unwrap();
        let mut older = encode_renderer_frame(2, &message).unwrap();
        older[6..8].copy_from_slice(&4u16.to_le_bytes());
        rustix::net::send(daemon.as_fd(), &older, SendFlags::empty()).unwrap();
        for expected in [RENDERER_PROTOCOL_MINOR, 4] {
            let RecvEvent::Message { proto_minor, .. } =
                broker.recv_event(&seeddesk_wait::Now).unwrap()
            else {
                panic!("a message arrives");
            };
            assert_eq!(proto_minor, expected);
        }
    }

    #[test]
    fn frame_particles_round_trip_validate_and_are_optional_on_the_wire() {
        let sample = vec![
            FrameParticle {
                layer: FrameParticleLayer::Desktop,
                sprite: 0,
                custom_sprite_id: 0,
                centre: [120.5, 84.25],
                axis: [1.0, 0.0],
                extent: [6.0, 4.5],
                flip: 1.0,
                colour: [0.9, 0.2, 0.1, 0.85],
                glow: 0.4,
                variant: 0.25,
            },
            FrameParticle {
                layer: FrameParticleLayer::Front,
                sprite: 11,
                custom_sprite_id: 0,
                centre: [1940.0, 32.0],
                axis: [0.0, 1.0],
                extent: [8.0, 8.0],
                flip: -0.5,
                colour: [1.0, 0.95, 0.8, 1.0],
                glow: 0.0,
                variant: 0.75,
            },
        ];
        let encoded = encode_frame_particles(&sample).unwrap();
        assert_eq!(decode_frame_particles(&encoded).unwrap(), sample);
        assert_eq!(
            decode_frame_particles(&encode_frame_particles(&[]).unwrap()).unwrap(),
            Vec::new()
        );

        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode_frame_particles(&bad_magic).is_err());

        let mut bad_layer = encoded.clone();
        bad_layer[8] = 3;
        assert!(decode_frame_particles(&bad_layer).is_err());

        let mut bad_sprite = encoded.clone();
        bad_sprite[9] = 12;
        assert!(decode_frame_particles(&bad_sprite).is_err());

        let mut bad_reserved = encoded.clone();
        bad_reserved[10] = 1;
        assert!(decode_frame_particles(&bad_reserved).is_err());

        assert!(decode_frame_particles(&encoded[..encoded.len() - 1]).is_err());

        let mut bad_extent = sample[0];
        bad_extent.extent[0] = 0.0;
        assert!(encode_frame_particles(&[bad_extent]).is_err());

        let mut bad_nan = sample[0];
        bad_nan.centre[0] = f32::NAN;
        assert!(encode_frame_particles(&[bad_nan]).is_err());

        let frame = |particles_ring_slice| RendererMessage::SubmitFrame {
            output_id: 1,
            target_present_ns: 2,
            swapchain_slot: 0,
            plane: ScenePlaneKind::Normal,
            ring_slice: RingSlice::EMPTY,
            background_rgba: [0.0; 4],
            pointer_pos: [0.0; 2],
            pointer_vel: [0.0; 2],
            reduce_motion: false,
            high_contrast: false,
            screen_effects_off: false,
            host_card_shown: false,
            shown_slot: None,
            particles_ring_slice,
            background_only: false,
        };
        let slice = RingSlice {
            offset: 64,
            len: encoded.len() as u32,
        };
        let mut with_particles = serde_json::to_value(frame(Some(slice))).unwrap();
        assert_eq!(
            serde_json::from_value::<RendererMessage>(with_particles.clone()).unwrap(),
            frame(Some(slice))
        );
        with_particles["SubmitFrame"]
            .as_object_mut()
            .unwrap()
            .remove("particles_ring_slice");
        assert_eq!(
            serde_json::from_value::<RendererMessage>(with_particles.clone()).unwrap(),
            frame(None)
        );
        assert_eq!(serde_json::to_value(frame(None)).unwrap(), with_particles);
    }

    #[test]
    fn frame_particles_sdp2_custom_sprites_round_trip_and_bounds() {
        let mut rgba = vec![0_u8; 8 * 8 * 4];
        for y in 1..7 {
            for x in 1..7 {
                let idx = (y * 8 + x) * 4;
                rgba[idx] = 220;
                rgba[idx + 1] = 30;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = 255;
            }
        }
        let sprite = FrameParticleSprite {
            id: 0x1234_5678_9ABC_DEF0,
            width: 8,
            height: 8,
            tumble_shade: true,
            rgba,
        };
        let custom = FrameParticle {
            layer: FrameParticleLayer::Windows,
            sprite: 0,
            custom_sprite_id: sprite.id,
            centre: [320.0, 200.0],
            axis: [0.6, 0.8],
            extent: [14.0, 10.0],
            flip: -0.6,
            colour: [0.85, 0.4, 0.2, 0.9],
            glow: 0.5,
            variant: 0.25,
        };
        let builtin = FrameParticle {
            custom_sprite_id: 0,
            sprite: 5,
            ..custom
        };

        // Built-in only uses compact SDP1; custom uses SDP2.
        let sdp1 = encode_frame_particles_with_sprites(&[builtin], &[]).unwrap();
        assert_eq!(&sdp1[0..4], b"SDP1");
        assert_eq!(
            decode_frame_particles_with_sprites(&sdp1).unwrap(),
            (Vec::new(), vec![builtin])
        );

        let sdp2 =
            encode_frame_particles_with_sprites(&[custom, builtin], std::slice::from_ref(&sprite))
                .unwrap();
        assert_eq!(&sdp2[0..4], b"SDP2");
        assert_eq!(
            decode_frame_particles_with_sprites(&sdp2).unwrap(),
            (vec![sprite.clone()], vec![custom, builtin])
        );

        // SDP1 refuses custom particles; SDP2 permits referencing previously uploaded cached
        // sprites with an empty bitmap table, while refusing duplicate IDs, bad flags, and bounds.
        assert!(encode_frame_particles(&[custom]).is_err());
        let cached_ref = encode_frame_particles_with_sprites(&[custom], &[]).unwrap();
        assert_eq!(&cached_ref[0..4], b"SDP2");
        assert_eq!(
            decode_frame_particles_with_sprites(&cached_ref).unwrap(),
            (Vec::new(), vec![custom])
        );
        assert!(
            encode_frame_particles_with_sprites(&[builtin], &[sprite.clone(), sprite.clone()])
                .is_err()
        );

        let mut bad_flags = sdp2.clone();
        bad_flags[12 + 16] = 0x02;
        assert!(decode_frame_particles_with_sprites(&bad_flags).is_err());

        let mut trailing = sdp2.clone();
        trailing.push(0);
        assert!(decode_frame_particles_with_sprites(&trailing).is_err());

        assert!(decode_frame_particles_with_sprites(&sdp2[..sdp2.len() - 1]).is_err());

        let mut bad_border = sprite;
        bad_border.rgba[3] = 255;
        assert!(encode_frame_particles_with_sprites(&[custom], &[bad_border]).is_err());
    }

    #[test]
    fn surface_deform_and_window_effect_placements_round_trip_and_validate() {
        let base = |id, deform, effect| CompositedSurfacePlacement {
            surface_id: id,
            buffer_id: id * 10,
            bounds: [10.0, 20.0, 100.0, 80.0],
            source_rect: [0.0; 4],
            clip: None,
            corner_radius: 0.0,
            opacity: 1.0,
            layer: CompositedSurfaceLayer::Window,
            above_shell: false,
            color_description_id: None,
            y_inverted: false,
            shows_host_card: false,
            deform,
            effect,
            chrome: None,
        };
        let valid_lattice = SurfaceDeformLattice {
            lattice: [3, 2],
            frame: [10.0, 20.0, 100.0, 80.0],
            smooth: false,
            offsets: [[0.0, 0.0], [4.0, -3.0], [0.0, 0.0]].repeat(2),
            shade: vec![0.0, 0.5, 0.0, 0.0, -0.4, 0.0],
        };
        let valid_deform = SurfaceDeform {
            lattice_index: 0,
            unbent_bounds: [10.0, 20.0, 100.0, 80.0],
            scale: [1.0, 1.0],
            pivot: [10.0, 20.0],
            translation: [0.0, 0.0],
        };
        let valid_effect = SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Builtin("wipe".to_owned()),
            uniforms: [0.0; 16],
            progress: 0.5,
            time_ms: Some(325),
            margin: [4.0, 6.0, 4.0, 4.0],
            unscaled_size: Some([120.0, 90.0]),
            morph_reach: Some([0.65, 0.85]),
            reads_backdrop: false,
            quality_cost: 0,
            frame: None,
        };
        let custom_effect = SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Custom(0x5eed_c001),
            uniforms: [0.0; 16],
            progress: 1.0,
            time_ms: None,
            margin: [8.0, 8.0, 8.0, 8.0],
            unscaled_size: None,
            morph_reach: None,
            reads_backdrop: true,
            quality_cost: 2,
            frame: None,
        };
        let msg = |surfaces, deform_lattices| RendererMessage::SetFrameSurfaces {
            output_id: 1,
            plane: ScenePlaneKind::Normal,
            shell_above_clients: false,
            surfaces,
            deform_lattices,
        };
        assert_roundtrip(
            300,
            &[
                msg(
                    vec![base(7, Some(valid_deform.clone()), None)],
                    vec![valid_lattice.clone()],
                ),
                msg(vec![base(7, None, Some(valid_effect.clone()))], Vec::new()),
                msg(
                    vec![base(
                        7,
                        Some(valid_deform.clone()),
                        Some(custom_effect.clone()),
                    )],
                    vec![valid_lattice.clone()],
                ),
                msg(
                    vec![base(
                        7,
                        None,
                        Some(SurfaceWindowEffect {
                            frame: Some([10.0, -12.0, 100.0, 112.0]),
                            ..custom_effect.clone()
                        }),
                    )],
                    Vec::new(),
                ),
                msg(vec![base(7, None, Some(custom_effect))], Vec::new()),
            ],
        );

        let plain_json = serde_json::to_value(base(7, None, None)).unwrap();
        assert!(plain_json.get("deform").is_none());
        assert!(plain_json.get("effect").is_none());

        // Regression test (M1): 512 bent placements sharing a shaded 9x9 lattice fit well under
        // the 256 KiB IPC message cap and round-trip cleanly without truncation or encoding failure.
        let shaded_9x9 = SurfaceDeformLattice {
            lattice: [9, 9],
            frame: [0.0, 0.0, 1280.0, 720.0],
            smooth: true,
            offsets: vec![[12.5, -8.25]; 81],
            shade: vec![0.35; 81],
        };
        let bent_512: Vec<_> = (1..=MAX_FRAME_SURFACES as u64)
            .map(|id| {
                base(
                    id,
                    Some(SurfaceDeform {
                        lattice_index: 0,
                        unbent_bounds: [10.0, 20.0, 100.0, 80.0],
                        scale: [1.0, 1.0],
                        pivot: [0.0, 0.0],
                        translation: [0.0, 0.0],
                    }),
                    None,
                )
            })
            .collect();
        let crowded = msg(bent_512, vec![shaded_9x9]);
        assert!(renderer_message_fits_wire_limit(&crowded).unwrap());
        let encoded = encode_renderer_frame(301, &crowded).unwrap();
        assert!(
            encoded.len() - RENDERER_HEADER_BYTES <= MAX_RENDERER_MESSAGE_BYTES,
            "512 bent placements must fit within MAX_RENDERER_MESSAGE_BYTES, got {}",
            encoded.len() - RENDERER_HEADER_BYTES
        );
        let (_, decoded) = decode_renderer_frame(&encoded).unwrap();
        assert_eq!(decoded, crowded);

        assert_invalid(&[
            // One half does not excuse the other
            msg(
                vec![base(
                    7,
                    Some(valid_deform.clone()),
                    Some(valid_effect.clone()),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    Some(valid_deform.clone()),
                    Some(SurfaceWindowEffect {
                        shader: SurfaceWindowEffectShader::Custom(0),
                        ..valid_effect.clone()
                    }),
                )],
                vec![valid_lattice.clone()],
            ),
            // Out-of-range lattice index
            msg(vec![base(7, Some(valid_deform.clone()), None)], Vec::new()),
            msg(
                vec![base(7, Some(valid_deform.clone()), None)],
                vec![SurfaceDeformLattice {
                    lattice: [1, 2],
                    offsets: vec![[0.0, 0.0]; 2],
                    shade: Vec::new(),
                    ..valid_lattice.clone()
                }],
            ),
            msg(
                vec![base(7, Some(valid_deform), None)],
                vec![SurfaceDeformLattice {
                    shade: vec![0.0, 1.5, 0.0, 0.0, 0.0, 0.0],
                    ..valid_lattice
                }],
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        shader: SurfaceWindowEffectShader::Custom(0),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        margin: [MAX_SURFACE_EFFECT_MARGIN + 1.0, 0.0, 0.0, 0.0],
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        frame: Some([0.0, 0.0, 0.0, 24.0]),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        frame: Some([f32::NAN, 0.0, 10.0, 24.0]),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        unscaled_size: Some([0.0, 80.0]),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        morph_reach: Some([-0.01, 1.0]),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        morph_reach: Some([0.5, 1.01]),
                        ..valid_effect.clone()
                    }),
                )],
                Vec::new(),
            ),
            msg(
                vec![base(
                    7,
                    None,
                    Some(SurfaceWindowEffect {
                        morph_reach: Some([f32::NAN, 0.5]),
                        ..valid_effect
                    }),
                )],
                Vec::new(),
            ),
        ]);
    }

    #[test]
    fn seqpacket_delivers_large_213_to_256_kib_frame_and_respects_clamped_sndbuf() {
        let (broker, daemon) = SeqpacketEndpoint::socketpair().unwrap();
        let max_payload = broker.max_payload_bytes();
        assert!(
            max_payload >= 230 * 1024,
            "raised SO_SNDBUF should accept >= 230 KiB payloads, got max_payload={max_payload}"
        );

        // Construct a crowded 512-surface SetFrameSurfaces message with production-sized u64 IDs
        // and several shared 9x9 shaded lattices landing squarely in the 213..=256 KiB zone
        // (which fails with EMSGSIZE under Linux's default 212,992-byte SO_SNDBUF).
        let lattices: Vec<_> = (0..12)
            .map(|i| SurfaceDeformLattice {
                lattice: [9, 9],
                frame: [i as f32 * 10.5, 20.25, 1280.5, 720.25],
                smooth: true,
                offsets: vec![[-12.3456, 8.9123]; 81],
                shade: vec![0.3456; 81],
            })
            .collect();
        let surfaces: Vec<_> = (0..MAX_FRAME_SURFACES as u64)
            .map(|i| CompositedSurfacePlacement {
                surface_id: 0x0010_0000_0000_0000 + i,
                buffer_id: 0x0020_0000_0000_0000 + i,
                bounds: [12.5 + i as f32, 24.5, 320.25, 240.75],
                source_rect: [0.0, 0.0, 640.0, 480.0],
                clip: Some([0.0, 0.0, 1920.0, 1080.0]),
                corner_radius: 12.0,
                opacity: 0.95,
                layer: CompositedSurfaceLayer::Window,
                above_shell: false,
                color_description_id: Some(0x0030_0000_0000_0000 + i),
                y_inverted: false,
                shows_host_card: false,
                deform: Some(SurfaceDeform {
                    lattice_index: (i % lattices.len() as u64) as u16,
                    unbent_bounds: [12.5 + i as f32, 24.5, 320.25, 240.75],
                    scale: [0.985, 0.985],
                    pivot: [160.0, 120.0],
                    translation: [1.5, -2.5],
                }),
                effect: None,
                chrome: None,
            })
            .collect();
        let large = RendererMessage::SetFrameSurfaces {
            output_id: 7,
            plane: ScenePlaneKind::Normal,
            shell_above_clients: false,
            surfaces: surfaces.clone(),
            deform_lattices: lattices.clone(),
        };
        let encoded_len = serde_json::to_vec(&large).unwrap().len();
        assert!(
            (215 * 1024..=MAX_RENDERER_MESSAGE_BYTES).contains(&encoded_len),
            "test fixture must sit in 215..=256 KiB band above Linux default SO_SNDBUF, got {encoded_len}"
        );
        assert!(renderer_message_fits_limit(&large, max_payload).unwrap());

        // Real kernel SOCK_SEQPACKET send + receive round-trip across the pair.
        broker.send_message(401, &large, &[]).unwrap();
        let bound = Watchdog::named("seqpacket.large_test").within(Duration::from_secs(2));
        let (seq, decoded, fds) = daemon
            .recv_message(&bound)
            .unwrap()
            .expect("daemon receives >213 KiB SetFrameSurfaces message");
        assert_eq!(seq, 401);
        assert!(fds.is_empty());
        assert_eq!(decoded, large);

        // Simulate a host whose kernel clamps SO_SNDBUF below 256 KiB (e.g. tight wmem_max):
        // max_payload_bytes() must shrink to match, allowing messages below it and flagging
        // messages above it before send.
        let small_buf: libc::c_int = 32 * 1024;
        // SAFETY: `broker` owns a valid open socket fd; `small_buf` lives across the syscall.
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    broker.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&raw const small_buf).cast(),
                    std::mem::size_of_val(&small_buf) as libc::socklen_t,
                )
            },
            0
        );
        let clamped_max = broker.max_payload_bytes();
        assert!(
            clamped_max < 100 * 1024,
            "clamped SO_SNDBUF must lower effective max_payload_bytes, got {clamped_max}"
        );
        assert!(
            !renderer_message_fits_limit(&large, clamped_max).unwrap(),
            "215+ KiB frame must be flagged over the clamped socket limit"
        );
        // A smaller subset fitting clamped_max delivers cleanly over the same clamped socket.
        let small = RendererMessage::SetFrameSurfaces {
            output_id: 7,
            plane: ScenePlaneKind::Normal,
            shell_above_clients: false,
            surfaces: surfaces[..32].to_vec(),
            deform_lattices: lattices.clone(),
        };
        assert!(renderer_message_fits_limit(&small, clamped_max).unwrap());
        broker.send_message(402, &small, &[]).unwrap();
        let (seq2, decoded2, _) = daemon
            .recv_message(&bound)
            .unwrap()
            .expect("daemon receives message within clamped SO_SNDBUF");
        assert_eq!(seq2, 402);
        assert_eq!(decoded2, small);
    }

    #[test]
    fn frame_surfaces_wire_upper_bound_exceeds_worst_case_serialized_json() {
        let ugly_f32 = -1.2345678e-35_f32;
        let big_f32 = 1.2345678e35_f32;
        let worst_lattice = SurfaceDeformLattice {
            lattice: [MAX_SURFACE_DEFORM_SIDE, MAX_SURFACE_DEFORM_SIDE],
            frame: [ugly_f32, ugly_f32, big_f32, big_f32],
            smooth: true,
            offsets: vec![
                [ugly_f32, -big_f32];
                usize::from(MAX_SURFACE_DEFORM_SIDE)
                    * usize::from(MAX_SURFACE_DEFORM_SIDE)
            ],
            shade: vec![
                -0.12345679;
                usize::from(MAX_SURFACE_DEFORM_SIDE) * usize::from(MAX_SURFACE_DEFORM_SIDE)
            ],
        };
        let base = |id: u64, deform, effect| CompositedSurfacePlacement {
            surface_id: id,
            buffer_id: u64::MAX - id,
            bounds: [ugly_f32, ugly_f32, big_f32, big_f32],
            source_rect: [ugly_f32, ugly_f32, big_f32, big_f32],
            clip: Some([ugly_f32, ugly_f32, big_f32, big_f32]),
            corner_radius: big_f32,
            opacity: 0.12345679,
            layer: CompositedSurfaceLayer::BelowWindows,
            above_shell: false,
            color_description_id: Some(u64::MAX),
            y_inverted: false,
            shows_host_card: false,
            deform,
            effect,
            chrome: None,
        };
        let worst_deform = SurfaceDeform {
            lattice_index: 0,
            unbent_bounds: [ugly_f32, ugly_f32, big_f32, big_f32],
            scale: [big_f32, big_f32],
            pivot: [ugly_f32, ugly_f32],
            translation: [ugly_f32, ugly_f32],
        };
        let worst_effect = SurfaceWindowEffect {
            shader: SurfaceWindowEffectShader::Builtin("a".repeat(64)),
            uniforms: [ugly_f32; 16],
            progress: 0.12345679,
            time_ms: Some(u32::MAX),
            margin: [123.45679; 4],
            unscaled_size: Some([big_f32, big_f32]),
            morph_reach: Some([0.12345679, 0.12345679]),
            reads_backdrop: false,
            quality_cost: u16::MAX,
            frame: None,
        };
        let worst_chrome = SurfaceWindowChrome {
            window: (1 << 54) - 1,
            frame: [ugly_f32, ugly_f32, big_f32, big_f32],
            scale: [0.12345679; 2],
            pivot: [ugly_f32; 2],
            translation: [ugly_f32; 2],
            clip: Some([ugly_f32, ugly_f32, big_f32, big_f32]),
            opacity: Some(0.12345679),
        };
        let mut carrying = base(u64::MAX - 4, None, None);
        let plain = serde_json::to_vec(&carrying).unwrap().len();
        carrying.chrome = Some(worst_chrome);
        let chrome_bytes = serde_json::to_vec(&carrying).unwrap().len() - plain;
        assert!(chrome_bytes <= 440, "{chrome_bytes}");
        let surfaces = vec![
            base(u64::MAX, None, None),
            base(u64::MAX - 1, Some(worst_deform.clone()), None),
            base(u64::MAX - 2, None, Some(worst_effect.clone())),
            base(u64::MAX - 3, Some(worst_deform), Some(worst_effect)),
        ];
        // A placement carrying both reserves room for each, so its own bound holds alone too.
        let reserved = |surfaces: &[CompositedSurfacePlacement]| {
            frame_surfaces_wire_upper_bound(surfaces, &[])
                - frame_surfaces_wire_upper_bound(&[], &[])
        };
        assert_eq!(
            reserved(&surfaces[3..]) + reserved(&surfaces[..1]),
            reserved(&surfaces[1..2]) + reserved(&surfaces[2..3])
        );
        assert!(serde_json::to_vec(&surfaces[3]).unwrap().len() <= reserved(&surfaces[3..]));
        let lattices = vec![worst_lattice];
        let upper = frame_surfaces_wire_upper_bound(&surfaces, &lattices);
        let msg = RendererMessage::SetFrameSurfaces {
            output_id: u32::MAX,
            plane: ScenePlaneKind::Normal,
            shell_above_clients: false,
            surfaces,
            deform_lattices: lattices,
        };
        msg.validate().unwrap();
        let actual = serde_json::to_vec(&msg).unwrap().len();
        assert!(
            actual <= upper,
            "conservative upper bound {upper} fell short of worst-case JSON {actual}"
        );
    }

    #[test]
    fn world_vm_minor_17_round_trips_and_stays_backwards_compatible_with_minor_16() {
        const {
            assert!(RENDERER_WORLD_VM_MINOR == 17);
            assert!(RENDERER_PROTOCOL_MINOR >= RENDERER_WORLD_VM_MINOR);
        }

        let step = RendererMessage::WorldStepInput {
            now_ms: Some(42_500.25),
            events: vec![
                WireWorldEvent::WindowMoved {
                    window_id: 11,
                    rect: [10.0, 20.0, 800.0, 600.0],
                    velocity: [4.5, -2.25],
                    timestamp_ms: 42_490.0,
                },
                WireWorldEvent::WindowOpened {
                    window_id: 12,
                    rect: [100.0, 50.0, 640.0, 480.0],
                    timestamp_ms: 42_491.0,
                },
                WireWorldEvent::WindowClosed {
                    window_id: 13,
                    timestamp_ms: 42_492.0,
                },
                WireWorldEvent::PointerMoved {
                    pos: [320.5, 240.75],
                    vel: [12.0, -6.0],
                    timestamp_ms: 42_493.0,
                },
                WireWorldEvent::PointerButton {
                    button: 272,
                    pressed: true,
                    pos: [320.5, 240.75],
                    timestamp_ms: 42_494.0,
                },
                WireWorldEvent::ControlStateChanged {
                    control_id: 77,
                    value: 0.75,
                },
                WireWorldEvent::DisplayLayoutChanged {
                    output_id: 2,
                    bounds: [1920.0, 0.0, 1920.0, 1080.0],
                    scale: 2.0,
                },
                WireWorldEvent::OverflowResync { dropped_count: 5 },
            ],
            windows: vec![
                WireWindowRect {
                    id: 11,
                    rect: [10.0, 20.0, 800.0, 600.0],
                    focused: true,
                    minimized: false,
                    workspace_idx: 0,
                },
                WireWindowRect {
                    id: 12,
                    rect: [100.0, 50.0, 640.0, 480.0],
                    focused: false,
                    minimized: true,
                    workspace_idx: 1,
                },
            ],
            lattice_requests: vec![WireWindowLatticeRequest {
                surface_id: 500,
                window_id_hash: 0xDEAD_BEEF,
                mode: WireWindowLatticeMode::Drag,
                progress: 0.5,
                lattice: [5, 5],
                toward: None,
            }],
            audio_enabled: true,
            allow_window_geometry: true,
            allow_window_deform: true,
            pointer_withheld: false,
            host_card_shown: false,
            chrome_slots: vec![chrome_slot()],
            allow_link_controls: true,
            allow_window_title_slots: false,
        };
        assert_eq!(step.msg_type(), 29);
        let frame = encode_renderer_frame(99, &step).unwrap();
        let (seq, decoded) = decode_renderer_frame(&frame).unwrap();
        assert_eq!(seq, 99);
        assert_eq!(decoded, step);

        let drop_output = RendererMessage::DropOutput { output_id: 7 };
        assert_eq!(drop_output.msg_type(), 30);
        let drop_frame = encode_renderer_frame(100, &drop_output).unwrap();
        let (drop_seq, drop_decoded) = decode_renderer_frame(&drop_frame).unwrap();
        assert_eq!(drop_seq, 100);
        assert_eq!(drop_decoded, drop_output);

        let clear_lockdown = RendererMessage::ClearOutputLockdown { output_id: 7 };
        assert_eq!(clear_lockdown.msg_type(), 31);
        let clear_frame = encode_renderer_frame(101, &clear_lockdown).unwrap();
        assert_eq!(
            decode_renderer_frame(&clear_frame).unwrap(),
            (101, clear_lockdown)
        );

        // All 5 waveforms round-trip cleanly on FrameReady alongside world_wake_after_ms.
        let voices: Vec<WireSynthVoice> = (0..=WIRE_SYNTH_MAX_WAVEFORM)
            .map(|waveform| WireSynthVoice {
                waveform,
                frequency_hz: 220.0 + f32::from(waveform) * 110.0,
                duration_ms: 150.0,
                gain: 0.3,
                attack_ms: 2.0,
                decay_ms: 80.0,
                brightness: 0.5,
                pan: (f32::from(waveform) - 2.0) * 0.4,
                time_ms: 42_500.25,
            })
            .collect();
        for wake in [Some(0), Some(16), Some(MAX_WORLD_WAKE_AFTER_MS), None] {
            let ready = RendererMessage::FrameReady {
                output_id: 1,
                swapchain_slot: 0,
                status: FrameStatus::Rendered,
                damage: Vec::new(),
                has_render_done_fence: false,
                has_active_animations: false,
                reused_idle_frame: false,
                timings: RendererPassTimings::default(),
                theme_settled: true,
                synth_voices: voices.clone(),
                world_wake_after_ms: wake,
                world_active: true,
            };
            let encoded = encode_renderer_frame(100, &ready).unwrap();
            let (_, back) = decode_renderer_frame(&encoded).unwrap();
            assert_eq!(back, ready);
        }

        // Minor <= 16 compatibility: empty synth_voices and None world_wake_after_ms omit both
        // keys on the wire, and a legacy JSON FrameReady lacking both keys decodes with defaults.
        let legacy_ready = RendererMessage::FrameReady {
            output_id: 1,
            swapchain_slot: 0,
            status: FrameStatus::ReusedIdle,
            damage: Vec::new(),
            has_render_done_fence: false,
            has_active_animations: false,
            reused_idle_frame: true,
            timings: RendererPassTimings::default(),
            theme_settled: true,
            synth_voices: Vec::new(),
            world_wake_after_ms: None,
            world_active: false,
        };
        let json = serde_json::to_string(&legacy_ready).unwrap();
        assert!(!json.contains("synth_voices"), "unexpected key in {json}");
        assert!(
            !json.contains("world_wake_after_ms"),
            "unexpected key in {json}"
        );
        assert!(!json.contains("world_active"), "unexpected key in {json}");
        let parsed: RendererMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, legacy_ready);
    }

    #[test]
    fn a_window_and_its_chrome_group_name_each_other_and_nothing_else() {
        for window in [0, 1, 77, (1 << 54) - 1] {
            for part in WindowChromePart::PAINTED {
                let id = window_chrome_group(window, part).unwrap();
                assert_eq!(window_chrome_of(id), Some((window, part)));
            }
        }
        assert_eq!(window_chrome_group(1 << 54, WindowChromePart::Bar), None);
        for id in [0, 5, (u64::from(WINDOW_CHROME_TAG) << 56) | 3, u64::MAX] {
            assert_eq!(window_chrome_of(id), None, "{id:#x}");
        }
    }

    #[test]
    fn window_chrome_is_shown_as_its_window_is_and_bounded_on_the_wire() {
        let chrome = SurfaceWindowChrome {
            window: 7,
            frame: [100.0, 50.0, 400.0, 300.0],
            scale: [0.5, 0.25],
            pivot: [300.0, 200.0],
            translation: [10.0, -20.0],
            clip: None,
            opacity: None,
        };
        chrome.validate().unwrap();
        assert!(!chrome.stands());
        assert_eq!(chrome.shown(chrome.frame), [210.0, 142.5, 200.0, 75.0]);
        let plain = serde_json::to_string(&chrome).unwrap();
        assert!(!plain.contains("clip") && !plain.contains("opacity"));
        assert_eq!(
            serde_json::from_str::<SurfaceWindowChrome>(&plain).unwrap(),
            chrome
        );
        let clipped = SurfaceWindowChrome {
            clip: Some([210.0, 142.5, 100.0, 40.0]),
            opacity: Some(0.0),
            ..chrome
        };
        clipped.validate().unwrap();
        let refused = [
            SurfaceWindowChrome {
                window: 1 << 60,
                ..chrome
            },
            SurfaceWindowChrome {
                frame: [0.0, 0.0, 0.0, 10.0],
                ..chrome
            },
            SurfaceWindowChrome {
                scale: [0.0, 1.0],
                ..chrome
            },
            SurfaceWindowChrome {
                translation: [f32::NAN, 0.0],
                ..chrome
            },
            SurfaceWindowChrome {
                frame: [f32::MAX; 4],
                scale: [8.0; 2],
                ..chrome
            },
            SurfaceWindowChrome {
                clip: Some([0.0, 0.0, -1.0, 10.0]),
                ..chrome
            },
            SurfaceWindowChrome {
                clip: Some([f32::NAN, 0.0, 10.0, 10.0]),
                ..chrome
            },
            SurfaceWindowChrome {
                opacity: Some(-0.1),
                ..chrome
            },
            SurfaceWindowChrome {
                opacity: Some(1.1),
                ..chrome
            },
            SurfaceWindowChrome {
                opacity: Some(f32::NAN),
                ..chrome
            },
        ];
        for chrome in refused {
            assert!(chrome.validate().is_err(), "{chrome:?}");
        }
    }

    /// What an older broker sends says nothing of either, and what an older
    /// daemon reads passes over both.
    #[test]
    fn a_transitions_target_is_optional_and_bounded_on_the_wire() {
        let request = WireWindowLatticeRequest {
            surface_id: 1,
            window_id_hash: 2,
            mode: WireWindowLatticeMode::Minimise,
            progress: 0.5,
            lattice: [9, 9],
            toward: None,
        };
        let plain = serde_json::to_string(&request).unwrap();
        assert!(!plain.contains("toward"));
        let read: WireWindowLatticeRequest = serde_json::from_str(&plain).unwrap();
        assert_eq!(read, request);
        for (toward, fits) in [
            ([-MAX_WINDOW_LATTICE_TARGET, 0.0], true),
            ([0.0, MAX_WINDOW_LATTICE_TARGET * 1.01], false),
            ([f32::NAN, 0.0], false),
        ] {
            let request = WireWindowLatticeRequest {
                toward: Some(toward),
                ..request
            };
            assert_eq!(request.validate().is_ok(), fits, "{toward:?}");
        }
    }

    #[test]
    fn world_vm_minor_17_rejects_over_limit_and_malformed_payloads() {
        let valid_voice = WireSynthVoice {
            waveform: 0,
            frequency_hz: 440.0,
            duration_ms: 100.0,
            gain: 0.25,
            attack_ms: 5.0,
            decay_ms: 50.0,
            brightness: 0.5,
            pan: 0.0,
            time_ms: 1000.0,
        };
        let valid_ready = |synth_voices, world_wake_after_ms| RendererMessage::FrameReady {
            output_id: 1,
            swapchain_slot: 0,
            status: FrameStatus::Rendered,
            damage: Vec::new(),
            has_render_done_fence: false,
            has_active_animations: false,
            reused_idle_frame: false,
            timings: RendererPassTimings::default(),
            theme_settled: true,
            synth_voices,
            world_wake_after_ms,
            world_active: true,
        };
        let valid_step =
            |now_ms, events, windows, lattice_requests| RendererMessage::WorldStepInput {
                now_ms,
                events,
                windows,
                lattice_requests,
                audio_enabled: false,
                allow_window_geometry: false,
                allow_window_deform: false,
                pointer_withheld: false,
                host_card_shown: false,
                chrome_slots: Vec::new(),
                allow_link_controls: false,
                allow_window_title_slots: false,
            };

        assert_invalid(&[
            // Over-limit event/window/lattice/voice counts.
            valid_step(
                None,
                vec![
                    WireWorldEvent::OverflowResync { dropped_count: 1 };
                    MAX_WORLD_STEP_EVENTS + 1
                ],
                Vec::new(),
                Vec::new(),
            ),
            valid_step(
                None,
                Vec::new(),
                vec![
                    WireWindowRect {
                        id: 1,
                        rect: [0.0, 0.0, 100.0, 100.0],
                        focused: false,
                        minimized: false,
                        workspace_idx: 0,
                    };
                    MAX_WORLD_STEP_WINDOWS + 1
                ],
                Vec::new(),
            ),
            valid_step(
                None,
                Vec::new(),
                Vec::new(),
                (1..=(MAX_WORLD_LATTICE_REQUESTS as u64 + 1))
                    .map(|id| WireWindowLatticeRequest {
                        surface_id: id,
                        window_id_hash: id as u32,
                        mode: WireWindowLatticeMode::Open,
                        progress: 0.5,
                        lattice: [3, 3],
                        toward: None,
                    })
                    .collect(),
            ),
            valid_ready(vec![valid_voice; MAX_WORLD_SYNTH_VOICES + 1], None),
            // Out-of-range wake delay.
            valid_ready(Vec::new(), Some(MAX_WORLD_WAKE_AFTER_MS + 1)),
            // Non-finite now_ms and malformed events/windows/lattice requests.
            valid_step(Some(f64::NAN), Vec::new(), Vec::new(), Vec::new()),
            valid_step(
                None,
                vec![WireWorldEvent::PointerMoved {
                    pos: [f32::INFINITY, 0.0],
                    vel: [0.0, 0.0],
                    timestamp_ms: 0.0,
                }],
                Vec::new(),
                Vec::new(),
            ),
            valid_step(
                None,
                vec![WireWorldEvent::DisplayLayoutChanged {
                    output_id: 1,
                    bounds: [0.0, 0.0, 100.0, 100.0],
                    scale: 0.0,
                }],
                Vec::new(),
                Vec::new(),
            ),
            valid_step(
                None,
                Vec::new(),
                vec![WireWindowRect {
                    id: 1,
                    rect: [0.0, 0.0, -10.0, 100.0],
                    focused: false,
                    minimized: false,
                    workspace_idx: 0,
                }],
                Vec::new(),
            ),
            valid_step(
                None,
                Vec::new(),
                Vec::new(),
                vec![WireWindowLatticeRequest {
                    surface_id: 0,
                    window_id_hash: 1,
                    mode: WireWindowLatticeMode::Open,
                    progress: 0.5,
                    lattice: [3, 3],
                    toward: None,
                }],
            ),
            valid_step(
                None,
                Vec::new(),
                Vec::new(),
                vec![WireWindowLatticeRequest {
                    surface_id: 10,
                    window_id_hash: 1,
                    mode: WireWindowLatticeMode::Drag,
                    progress: 1.5,
                    lattice: [3, 3],
                    toward: None,
                }],
            ),
            valid_step(
                None,
                Vec::new(),
                Vec::new(),
                vec![WireWindowLatticeRequest {
                    surface_id: 10,
                    window_id_hash: 1,
                    mode: WireWindowLatticeMode::Drag,
                    progress: 0.5,
                    lattice: [1, 3],
                    toward: None,
                }],
            ),
            valid_step(
                None,
                Vec::new(),
                Vec::new(),
                vec![
                    WireWindowLatticeRequest {
                        surface_id: 10,
                        window_id_hash: 1,
                        mode: WireWindowLatticeMode::Open,
                        progress: 0.5,
                        lattice: [3, 3],
                        toward: None,
                    },
                    WireWindowLatticeRequest {
                        surface_id: 10,
                        window_id_hash: 2,
                        mode: WireWindowLatticeMode::Close,
                        progress: 0.5,
                        lattice: [3, 3],
                        toward: None,
                    },
                ],
            ),
            // Malformed synth voices (bad waveform, frequency, gain, attack > duration, pan).
            valid_ready(
                vec![WireSynthVoice {
                    waveform: WIRE_SYNTH_MAX_WAVEFORM + 1,
                    ..valid_voice
                }],
                None,
            ),
            valid_ready(
                vec![WireSynthVoice {
                    frequency_hz: 19.0,
                    ..valid_voice
                }],
                None,
            ),
            valid_ready(
                vec![WireSynthVoice {
                    gain: WIRE_SYNTH_MAX_GAIN + 0.01,
                    ..valid_voice
                }],
                None,
            ),
            valid_ready(
                vec![WireSynthVoice {
                    attack_ms: 150.0,
                    ..valid_voice
                }],
                None,
            ),
            valid_ready(
                vec![WireSynthVoice {
                    pan: -1.5,
                    ..valid_voice
                }],
                None,
            ),
        ]);
    }

    fn chrome_slot() -> WireChromeSlot {
        WireChromeSlot {
            slot_id: 0x1_0000_0000,
            kind: WireChromeSlotKind::PanelBarSpare,
            output_id: 3,
            target_group_id: panel_bar_group(0),
            anonymized_target_id: 0,
            edge_flags: 0,
            bounds: [400.0, 1041.0, 300.0, 38.0],
            anchor: [120.0, 1077.0, 280.0, 3.0],
            visible_clips: vec![[400.0, 1041.0, 300.0, 38.0], [120.0, 1077.0, 280.0, 3.0]],
            linked_controls: vec![0x1234, 0x5678],
            active_control_index: Some(1),
        }
    }

    #[test]
    fn panel_bar_groups_name_their_output_and_never_a_window_chrome_group() {
        for index in [0, 1, 7, u32::MAX] {
            let id = panel_bar_group(index);
            assert_eq!(panel_bar_of(id), Some(index));
            assert_eq!(window_chrome_of(id), None);
        }
        let window = window_chrome_group(9, WindowChromePart::Bar).unwrap();
        assert_eq!(panel_bar_of(window), None);
        assert_eq!(panel_bar_of(panel_bar_group(2) | 1 << 40), None);
    }

    #[test]
    fn chrome_slots_round_trip_and_their_limits_are_enforced() {
        let step = |chrome_slots| RendererMessage::WorldStepInput {
            now_ms: None,
            events: Vec::new(),
            windows: Vec::new(),
            lattice_requests: Vec::new(),
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            pointer_withheld: true,
            host_card_shown: false,
            chrome_slots,
            allow_link_controls: true,
            allow_window_title_slots: true,
        };
        let valid = step(vec![chrome_slot()]);
        valid.validate().unwrap();
        assert_roundtrip(7, &[valid]);
        // A step without slots or grants writes none of the new fields, which an older daemon
        // would not know.
        let quiet = RendererMessage::WorldStepInput {
            now_ms: None,
            events: Vec::new(),
            windows: Vec::new(),
            lattice_requests: Vec::new(),
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            pointer_withheld: true,
            host_card_shown: false,
            chrome_slots: Vec::new(),
            allow_link_controls: false,
            allow_window_title_slots: false,
        };
        let written = serde_json::to_string(&quiet).unwrap();
        for field in [
            "chrome_slots",
            "allow_link_controls",
            "allow_window_title_slots",
        ] {
            assert!(!written.contains(field), "{written}");
        }
        let mut too_many = chrome_slot();
        too_many.visible_clips = vec![[0.0, 0.0, 1.0, 1.0]; MAX_CHROME_SLOT_CLIPS + 1];
        let mut too_many_controls = chrome_slot();
        too_many_controls.linked_controls = vec![1; MAX_CHROME_SLOT_CONTROLS + 1];
        let mut stray_active = chrome_slot();
        stray_active.active_control_index = Some(2);
        let mut broken = chrome_slot();
        broken.bounds[2] = f32::NAN;
        for slot in [too_many, too_many_controls, stray_active, broken] {
            assert!(step(vec![slot]).validate().is_err());
        }
        assert!(step(vec![chrome_slot(); MAX_WORLD_CHROME_SLOTS + 1])
            .validate()
            .is_err());
        assert!(step(vec![chrome_slot(); MAX_WORLD_CHROME_SLOTS])
            .validate()
            .is_ok());
    }

    #[test]
    fn a_daemon_before_chrome_slots_is_never_sent_the_grants_to_link_controls_or_react_to_windows()
    {
        let permissions = ThemeBundlePermissions {
            run_module: true,
            deform_windows: true,
            link_controls: true,
            react_to_windows: true,
            ..Default::default()
        };
        let built_in = ThemeBundleTrustMode::BuiltInGranted {
            manifest_sha256: [1; 32],
            permissions,
        };
        let repository = ThemeBundleTrustMode::AssetRepoGranted {
            request_sha256: [2; 32],
            manifest_sha256: [3; 32],
            authority: ThemeRepositoryAuthority::CoDev,
            permissions,
        };
        for mode in [built_in, repository] {
            assert_eq!(mode.for_peer(RENDERER_CHROME_SLOTS_MINOR), mode);
            let older = mode.for_peer(RENDERER_CHROME_SLOTS_MINOR - 1).permissions();
            assert_eq!(
                older,
                ThemeBundlePermissions {
                    run_module: true,
                    deform_windows: true,
                    ..Default::default()
                }
            );
        }
        const {
            assert!(RENDERER_CHROME_SLOTS_MINOR == 21);
            assert!(RENDERER_PROTOCOL_MINOR >= RENDERER_CHROME_SLOTS_MINOR);
        }
        // An older daemon's permissions still read: the new grants default to off.
        let old: ThemeBundlePermissions = serde_json::from_str(
            r#"{"run_module":true,"draw_overlay":false,"read_screen":false,"read_pointer":false}"#,
        )
        .unwrap();
        assert!(!old.link_controls && !old.react_to_windows);
    }
}
