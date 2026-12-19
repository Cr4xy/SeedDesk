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
/// particle snapshots (RENDERER_FRAME_PARTICLES_MINOR).
pub const RENDERER_PROTOCOL_MINOR: u16 = 13;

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

    /// A peer that cannot enforce this source's permissions draws Original.
    #[must_use]
    pub const fn for_peer(self, minor: u16) -> Self {
        match self {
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
/// sRGB RGBA (`0.0..=1.0`), and `sprite` (`0..=11`) matches `ParticleSprite::number`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameParticle {
    pub layer: FrameParticleLayer,
    pub sprite: u8,
    pub centre: [f32; 2],
    pub axis: [f32; 2],
    pub extent: [f32; 2],
    pub flip: f32,
    pub colour: [f32; 4],
    pub glow: f32,
    pub variant: f32,
}

const FRAME_PARTICLES_MAGIC: [u8; 4] = *b"SDP1";
const FRAME_PARTICLES_HEADER_BYTES: usize = 8;
const FRAME_PARTICLE_RECORD_BYTES: usize = 56;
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

/// Encodes front-to-back broker-simulated particles into a compact little-endian `SceneRing`
/// payload (`b"SDP1"` + `u32` count + 56-byte records).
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
    Ok(out)
}

/// Decodes and validates a `SubmitFrame::particles_ring_slice` payload.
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
            centre: [f(0), f(1)],
            axis: [f(2), f(3)],
            extent: [f(4), f(5)],
            flip: f(6),
            colour: [f(7), f(8), f(9), f(10)],
            glow: f(11),
            variant: f(12),
        };
        particle.validate()?;
        particles.push(particle);
    }
    Ok(particles)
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
            Self::FrameReady { damage, .. } => {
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
                plane, surfaces, ..
            } => {
                ensure!(
                    surfaces.len() <= MAX_FRAME_SURFACES,
                    "SetFrameSurfaces count {} exceeds MAX_FRAME_SURFACES ({MAX_FRAME_SURFACES})",
                    surfaces.len()
                );
                ensure!(
                    *plane != ScenePlaneKind::Exclusive || surfaces.is_empty(),
                    "SetFrameSurfaces on Exclusive plane must be empty"
                );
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
    /// and `FD_CLOEXEC` are enabled.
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

        Ok(Self {
            fd: EndOnDrop::new(fd),
        })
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
            },
            RendererMessage::SetFrameSurfaces {
                output_id: 80,
                plane: ScenePlaneKind::Exclusive,
                shell_above_clients: true,
                surfaces: Vec::new(),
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
}
