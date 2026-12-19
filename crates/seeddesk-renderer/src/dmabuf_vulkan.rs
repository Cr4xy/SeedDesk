//! Vulkan DMA-BUF import (wgpu/wgpu-hal 30.0.1, ash 0.38) and sync_file sync via
//! VK_QUEUE_FAMILY_FOREIGN_EXT; validates single-buffer multi-plane client buffers against app-side
//! rules and falls back to TransportKind::MemfdShm on lavapipe or headless runners.

use std::ffi::CStr;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use ash::vk;
use rustix::io::fcntl_dupfd_cloexec;
use seeddesk_core::renderer_protocol::{DmaBufPlaneDesc, DrmFormatModifier, TransportKind};
use seeddesk_render::theme_bundle::preparation::VulkanShaderFacts;
use wgpu_hal::vulkan as vk_hal;

use crate::host_memory::{HostMemoryImporter, HOST_MEMORY_EXTENSION};

/// Standard DRM FourCCs queried during `RendererHello` capability discovery.
pub const PROBED_DRM_FOURCCS: &[u32] = &[
    drm_fourcc(*b"AB24"), // DRM_FORMAT_ABGR8888 -> R8G8B8A8_UNORM
    drm_fourcc(*b"XB24"), // DRM_FORMAT_XBGR8888 -> R8G8B8A8_UNORM
    drm_fourcc(*b"AR24"), // DRM_FORMAT_ARGB8888 -> B8G8R8A8_UNORM
    drm_fourcc(*b"XR24"), // DRM_FORMAT_XRGB8888 -> B8G8R8A8_UNORM
    drm_fourcc(*b"AB4H"), // DRM_FORMAT_ABGR16161616F -> R16G16B16A16_SFLOAT
    drm_fourcc(*b"XB4H"), // DRM_FORMAT_XBGR16161616F -> R16G16B16A16_SFLOAT
    drm_fourcc(*b"AB30"), // DRM_FORMAT_ABGR2101010 -> A2B10G10R10_UNORM_PACK32
];

const MAX_MODIFIERS_PER_FORMAT: usize = 256;
const MAX_DMABUF_PLANES: usize = 4;

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// `DRM_FORMAT_MOD_INVALID`: a buffer whose layout only its driver knows
/// (an implicit modifier), which an explicit-layout import cannot describe.
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Advertised DRM format modifier and its roles: format (DrmFormatModifier) carries broker-shared
/// renderability, while client sampleable stays renderer-local here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbedModifier {
    pub format: DrmFormatModifier,
    /// True when the device lists both SAMPLED_IMAGE and TRANSFER_SRC and the image-format query
    /// confirms DMA-BUF import with exact client usage and flags.
    pub sampleable: bool,
    /// The largest client image, `(width, height)`, the image-format query
    /// allows with this modifier. `Some` exactly when `sampleable` holds.
    pub client_max_extent: Option<(u32, u32)>,
}

/// Keep in sync with query_client_image_format (including any chained create structs).
fn client_image_flags() -> (vk::ImageUsageFlags, vk::ImageCreateFlags) {
    (
        vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC,
        vk::ImageCreateFlags::empty(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientImageFormatQuery {
    /// The device does not list `VK_EXT_external_memory_dma_buf`, whose
    /// handle type the query names, so no query ran.
    NotRun,
    /// `vkGetPhysicalDeviceImageFormatProperties2` refused the parameters.
    Refused,
    Answered {
        max_extent: vk::Extent3D,
        external_memory_features: vk::ExternalMemoryFeatureFlags,
        compatible_handle_types: vk::ExternalMemoryHandleTypeFlags,
    },
}

fn client_max_extent(query: ClientImageFormatQuery) -> Option<(u32, u32)> {
    match query {
        ClientImageFormatQuery::Answered {
            max_extent,
            external_memory_features,
            compatible_handle_types,
        } if external_memory_features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
            && compatible_handle_types.contains(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT) =>
        {
            Some((max_extent.width, max_extent.height))
        }
        ClientImageFormatQuery::NotRun
        | ClientImageFormatQuery::Refused
        | ClientImageFormatQuery::Answered { .. } => None,
    }
}

/// Validates Vulkan's app-side client buffer rules (2D/layout extent limits and linear row pitch >=
/// 1 row); tiled layout pitch is intentionally left to vkCreateImage.
fn check_client_buffer_description(
    info: &DrmFourccInfo,
    entry: &ProbedModifier,
    desc: &DmaBufImportDesc<'_>,
    max_texture_dimension: u32,
) -> Result<()> {
    let (max_width, max_height) = entry.client_max_extent.ok_or_else(|| {
        anyhow::anyhow!(
            "DMA-BUF modifier {:#018x} has no confirmed client image extent",
            desc.modifier
        )
    })?;
    let (width, height) = (desc.width, desc.height);
    ensure!(
        width <= max_texture_dimension && height <= max_texture_dimension,
        "client buffer {width}x{height} exceeds the device's {max_texture_dimension} texture limit"
    );
    ensure!(
        width <= max_width && height <= max_height,
        "client buffer {width}x{height} exceeds its layout's {max_width}x{max_height} maximum extent"
    );
    if desc.modifier == DRM_FORMAT_MOD_LINEAR {
        let row = u64::from(width) * u64::from(info.bytes_per_pixel);
        let stride = desc
            .planes
            .first()
            .map_or(0, |plane| u64::from(plane.stride));
        ensure!(
            stride >= row,
            "client buffer row pitch {stride} is shorter than its {row}-byte row"
        );
    }
    Ok(())
}

/// Requires all planes to share plane 0's DMA-BUF: mapped formats are single-plane in Vulkan (which
/// forbids DISJOINT), so multi-buffer planes fail while single-buffer offset planes (AMD DCC, Intel
/// CCS) succeed.
fn check_planes_in_one_buffer(planes: &[DmaBufPlaneDesc], fds: &[BorrowedFd<'_>]) -> Result<()> {
    let fd_of = |plane: &DmaBufPlaneDesc| {
        usize::try_from(plane.fd_index)
            .ok()
            .and_then(|index| fds.get(index).copied())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "DMA-BUF plane fd_index {} has no descriptor",
                    plane.fd_index
                )
            })
    };
    let Some(first) = planes.first() else {
        return Ok(());
    };
    let first = fd_of(first)?;
    for plane in &planes[1..] {
        ensure!(
            same_dmabuf(first, fd_of(plane)?),
            "DMA-BUF planes lie in more than one buffer"
        );
    }
    Ok(())
}

/// Verifies each vkGetImageSubresourceLayout plane fits within buffer_size (the real footprint,
/// unlike vkGetImageMemoryRequirements alignment padding which dedicated import must pass
/// unchanged).
fn check_plane_footprint(layouts: &[vk::SubresourceLayout], buffer_size: u64) -> Result<()> {
    for (index, layout) in layouts.iter().enumerate() {
        let end = layout.offset.checked_add(layout.size);
        ensure!(
            end.is_some_and(|end| end <= buffer_size),
            "DMA-BUF plane {index} at offset {} of {} bytes reaches past its {buffer_size}-byte buffer",
            layout.offset,
            layout.size
        );
    }
    Ok(())
}

/// Validates modifier, plane_count, and role features against advertised before vkCreateImage
/// (avoiding Vulkan UB; admits linear and tiled e.g. DRM_FORMAT_MOD_NVIDIA_*). Unadvertised fourccs
/// fail for client buffers but pass unchecked (None) for broker scanout targets.
pub fn check_advertised_modifier(
    advertised: &[ProbedModifier],
    fourcc: u32,
    modifier: u64,
    plane_count: usize,
    scanout_target: bool,
) -> Result<Option<&ProbedModifier>> {
    ensure!(
        modifier != DRM_FORMAT_MOD_INVALID,
        "DMA-BUF uses an implicit modifier (DRM_FORMAT_MOD_INVALID), which an explicit-layout import cannot describe"
    );
    if !advertised.iter().any(|entry| entry.format.fourcc == fourcc) {
        ensure!(
            scanout_target,
            "no client DMA-BUF modifier is advertised for DRM fourcc {fourcc:#010x}"
        );
        return Ok(None);
    }
    let probed = advertised
        .iter()
        .find(|entry| entry.format.fourcc == fourcc && entry.format.modifier == modifier)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "DMA-BUF modifier {modifier:#018x} is not advertised for DRM fourcc {fourcc:#010x}"
            )
        })?;
    let entry = &probed.format;
    ensure!(
        usize::try_from(entry.plane_count).is_ok_and(|count| count == plane_count),
        "DMA-BUF modifier {modifier:#018x} has {} memory planes, but {plane_count} were supplied",
        entry.plane_count
    );
    if scanout_target {
        ensure!(
            entry.renderable,
            "DMA-BUF modifier {modifier:#018x} cannot be rendered into for DRM fourcc {fourcc:#010x}"
        );
    } else {
        ensure!(
            probed.sampleable,
            "DMA-BUF modifier {modifier:#018x} cannot be sampled from for DRM fourcc {fourcc:#010x}"
        );
    }
    Ok(Some(probed))
}

/// Whether two descriptors name the same buffer (the same dma-buf inode),
/// as a client passing one descriptor per plane of a single buffer does.
fn same_dmabuf(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> bool {
    match (rustix::fs::fstat(a), rustix::fs::fstat(b)) {
        (Ok(a), Ok(b)) => a.st_dev == b.st_dev && a.st_ino == b.st_ino,
        _ => false,
    }
}

#[must_use]
pub const fn drm_fourcc(code: [u8; 4]) -> u32 {
    u32::from_le_bytes(code)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmFourccInfo {
    pub vk_format: vk::Format,
    pub wgpu_format: wgpu::TextureFormat,
    pub bgra_swizzle: bool,
    /// Whether the format carries no alpha channel (its fourth component is
    /// padding, as in `XR24`, `XB24` and `XB4H`), so every texel is sampled
    /// with alpha `1.0`.
    pub opaque: bool,
    pub bytes_per_pixel: u32,
}

#[must_use]
pub const fn drm_fourcc_info(fourcc: u32) -> Option<DrmFourccInfo> {
    const AB24: u32 = drm_fourcc(*b"AB24");
    const XB24: u32 = drm_fourcc(*b"XB24");
    const AR24: u32 = drm_fourcc(*b"AR24");
    const XR24: u32 = drm_fourcc(*b"XR24");
    const AB4H: u32 = drm_fourcc(*b"AB4H");
    const XB4H: u32 = drm_fourcc(*b"XB4H");
    const AB30: u32 = drm_fourcc(*b"AB30");

    match fourcc {
        AB24 => Some(DrmFourccInfo {
            vk_format: vk::Format::R8G8B8A8_UNORM,
            wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
            bgra_swizzle: false,
            opaque: false,
            bytes_per_pixel: 4,
        }),
        XB24 => Some(DrmFourccInfo {
            vk_format: vk::Format::R8G8B8A8_UNORM,
            wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
            bgra_swizzle: false,
            opaque: true,
            bytes_per_pixel: 4,
        }),
        AR24 => Some(DrmFourccInfo {
            vk_format: vk::Format::B8G8R8A8_UNORM,
            wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
            bgra_swizzle: true,
            opaque: false,
            bytes_per_pixel: 4,
        }),
        XR24 => Some(DrmFourccInfo {
            vk_format: vk::Format::B8G8R8A8_UNORM,
            wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
            bgra_swizzle: true,
            opaque: true,
            bytes_per_pixel: 4,
        }),
        AB4H => Some(DrmFourccInfo {
            vk_format: vk::Format::R16G16B16A16_SFLOAT,
            wgpu_format: wgpu::TextureFormat::Rgba16Float,
            bgra_swizzle: false,
            opaque: false,
            bytes_per_pixel: 8,
        }),
        XB4H => Some(DrmFourccInfo {
            vk_format: vk::Format::R16G16B16A16_SFLOAT,
            wgpu_format: wgpu::TextureFormat::Rgba16Float,
            bgra_swizzle: false,
            opaque: true,
            bytes_per_pixel: 8,
        }),
        AB30 => Some(DrmFourccInfo {
            vk_format: vk::Format::A2B10G10R10_UNORM_PACK32,
            wgpu_format: wgpu::TextureFormat::Rgb10a2Unorm,
            bgra_swizzle: false,
            opaque: false,
            bytes_per_pixel: 4,
        }),
        _ => None,
    }
}

#[must_use]
pub fn drm_fourcc_to_formats(fourcc: u32) -> Option<(vk::Format, wgpu::TextureFormat, bool)> {
    let info = drm_fourcc_info(fourcc)?;
    Some((info.vk_format, info.wgpu_format, info.bgra_swizzle))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VulkanDmaBufCapabilities {
    pub device_identity: String,
    pub has_external_memory_fd: bool,
    pub has_external_memory_dma_buf: bool,
    pub has_external_semaphore_fd: bool,
    pub has_queue_family_foreign: bool,
    pub has_physical_device_drm: bool,
    pub has_image_drm_format_modifier: bool,
    pub supports_dmabuf_sync_file: bool,
    pub drm_primary_device: Option<(i64, i64)>,
    pub drm_render_device: Option<(i64, i64)>,
    /// Every modifier the device advertised for a probed fourcc, sampleable
    /// or renderable or both.
    pub probed_modifiers: Vec<ProbedModifier>,
}

impl VulkanDmaBufCapabilities {
    /// The modifiers the broker is told the renderer imports.
    #[must_use]
    pub fn importable_formats(&self) -> Vec<DrmFormatModifier> {
        self.probed_modifiers
            .iter()
            .map(|probed| probed.format)
            .collect()
    }
}

pub struct VulkanDmaBufProbe {
    pub transport: TransportKind,
    pub capabilities: VulkanDmaBufCapabilities,
    pub context: Option<VulkanDmaBufContext>,
}

#[derive(Clone, Debug)]
pub struct DmaBufImportDesc<'a> {
    pub label: &'a str,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: &'a [DmaBufPlaneDesc],
    pub scanout_target: bool,
    pub y_inverted: bool,
}

pub struct ImportedDmaBufTexture {
    pub texture: Arc<wgpu::Texture>,
    pub view: Arc<wgpu::TextureView>,
    pub raw_image: vk::Image,
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub fourcc: u32,
    pub modifier: u64,
    pub bgra_swizzle: bool,
    pub opaque: bool,
    pub scanout_target: bool,
    pub y_inverted: bool,
}

pub struct VulkanDmaBufContext {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    raw_device: ash::Device,
    raw_instance: ash::Instance,
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
    external_memory_fd: ash::khr::external_memory_fd::Device,
    external_semaphore_fd: ash::khr::external_semaphore_fd::Device,
    capabilities: VulkanDmaBufCapabilities,
    shader_facts: VulkanShaderFacts,
    host_memory: Option<HostMemoryImporter>,
    pending_semaphores: Vec<(Arc<AtomicBool>, Vec<vk::Semaphore>)>,
    retired_semaphores: Vec<vk::Semaphore>,
}

impl VulkanDmaBufContext {
    #[must_use]
    pub fn capabilities(&self) -> &VulkanDmaBufCapabilities {
        &self.capabilities
    }

    /// What wgpu takes from this device when it compiles a material's WGSL,
    /// which a theme preparation child runs wgpu's passes with.
    #[must_use]
    pub fn shader_facts(&self) -> VulkanShaderFacts {
        self.shader_facts
    }

    #[must_use]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    #[must_use]
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Clones the shared `Arc<wgpu::Device>` so Tier 2 [`seeddesk_render::SceneRenderer`]
    /// renders on the exact same Vulkan logical device.
    #[must_use]
    pub fn shared_device(&self) -> Arc<wgpu::Device> {
        Arc::clone(&self.device)
    }

    /// Clones the shared `Arc<wgpu::Queue>` so Tier 2 [`seeddesk_render::SceneRenderer`]
    /// submits on the exact same Vulkan queue.
    #[must_use]
    pub fn shared_queue(&self) -> Arc<wgpu::Queue> {
        Arc::clone(&self.queue)
    }

    #[must_use]
    pub fn host_memory_importer(&self) -> Option<HostMemoryImporter> {
        self.host_memory.clone()
    }

    /// Imports a single-buffer DMA-BUF as a wgpu::Texture via VK_EXT_image_drm_format_modifier,
    /// rejecting multi-buffer planes and validating Vulkan's app-side rules for client buffers.
    pub fn import_dmabuf_texture(
        &self,
        desc: &DmaBufImportDesc<'_>,
        fds: &[BorrowedFd<'_>],
    ) -> Result<ImportedDmaBufTexture> {
        ensure!(
            desc.width > 0 && desc.height > 0,
            "DMA-BUF dimensions must be positive"
        );
        ensure!(
            !desc.planes.is_empty() && desc.planes.len() <= MAX_DMABUF_PLANES,
            "DMA-BUF plane count {} outside allowed range 1..={MAX_DMABUF_PLANES}",
            desc.planes.len()
        );
        let format_info = drm_fourcc_info(desc.fourcc).ok_or_else(|| {
            anyhow::anyhow!("unsupported DMA-BUF DRM fourcc {:#010x}", desc.fourcc)
        })?;
        let vk_format = format_info.vk_format;
        let wgpu_format = format_info.wgpu_format;
        let bgra_swizzle = format_info.bgra_swizzle;
        let opaque = format_info.opaque;

        let entry = check_advertised_modifier(
            &self.capabilities.probed_modifiers,
            desc.fourcc,
            desc.modifier,
            desc.planes.len(),
            desc.scanout_target,
        )?;
        if !desc.scanout_target {
            let entry = entry.ok_or_else(|| {
                anyhow::anyhow!(
                    "client DMA-BUF modifier {:#018x} is not advertised",
                    desc.modifier
                )
            })?;
            check_client_buffer_description(
                &format_info,
                entry,
                desc,
                self.device.limits().max_texture_dimension_2d,
            )?;
        }

        let mut plane_layouts = Vec::with_capacity(desc.planes.len());
        for plane in desc.planes {
            let idx = usize::try_from(plane.fd_index).context("DMA-BUF plane fd_index overflow")?;
            ensure!(
                idx < fds.len(),
                "DMA-BUF plane fd_index {idx} out of bounds for {} supplied FDs",
                fds.len()
            );
            ensure!(plane.stride > 0, "DMA-BUF plane stride must be positive");
            plane_layouts.push(vk::SubresourceLayout {
                offset: u64::from(plane.offset),
                size: 0,
                row_pitch: u64::from(plane.stride),
                array_pitch: 0,
                depth_pitch: 0,
            });
        }

        // Vulkan forbids DISJOINT images for single-plane formats, so all planes must share one
        // buffer.
        check_planes_in_one_buffer(desc.planes, fds)?;

        let (vk_usage, create_flags) = if desc.scanout_target {
            (
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::SAMPLED,
                vk::ImageCreateFlags::empty(),
            )
        } else {
            client_image_flags()
        };

        let mut external_image_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(desc.modifier)
            .plane_layouts(&plane_layouts);
        let image_create_info = vk::ImageCreateInfo::default()
            .flags(create_flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(vk::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk_usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external_image_info)
            .push_next(&mut drm_mod_info);

        // SAFETY: `image_create_info` and its chained structs remain live across the call,
        // and the device was opened with `VK_EXT_image_drm_format_modifier` and
        // `VK_EXT_external_memory_dma_buf`.
        let vk_image = unsafe { self.raw_device.create_image(&image_create_info, None) }
            .context("vkCreateImage for DMA-BUF failed")?;

        let checked = if desc.scanout_target {
            Ok(())
        } else {
            self.check_client_plane_footprint(
                vk_image,
                desc.planes.len(),
                fds[desc.planes[0].fd_index as usize],
            )
        };
        let memory =
            match checked.and_then(|()| self.bind_dmabuf_memory(vk_image, desc.planes, fds)) {
                Ok(memory) => memory,
                Err(err) => {
                    // SAFETY: `vk_image` was created above and has not been wrapped yet.
                    unsafe { self.raw_device.destroy_image(vk_image, None) };
                    return Err(err);
                }
            };

        let (hal_usage, wgpu_usage) = if desc.scanout_target {
            (
                wgpu::wgt::TextureUses::COLOR_TARGET
                    | wgpu::wgt::TextureUses::COPY_DST
                    | wgpu::wgt::TextureUses::RESOURCE,
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::TEXTURE_BINDING,
            )
        } else {
            (
                wgpu::wgt::TextureUses::RESOURCE | wgpu::wgt::TextureUses::COPY_SRC,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            )
        };

        let extent = wgpu::Extent3d {
            width: desc.width,
            height: desc.height,
            depth_or_array_layers: 1,
        };
        let hal_desc = wgpu_hal::TextureDescriptor {
            label: Some(desc.label),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_format,
            usage: hal_usage,
            memory_flags: wgpu_hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };

        // The one dedicated allocation transfers its ownership to the texture.
        let tex_memory = vk_hal::TextureMemory::Dedicated(memory);

        let hal_texture = {
            // SAFETY: `self.device` was created on the Vulkan HAL backend.
            let hal_device = unsafe { self.device.as_hal::<wgpu_hal::api::Vulkan>() }
                .ok_or_else(|| anyhow::anyhow!("Vulkan HAL device unexpectedly unavailable"))?;
            // SAFETY: `vk_image` was created from `self.raw_device` matching `hal_desc`
            // with bound memory matching `tex_memory`.
            unsafe { hal_device.texture_from_raw(vk_image, &hal_desc, None, tex_memory) }
        };

        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some(desc.label),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_format,
            usage: wgpu_usage,
            view_formats: &[],
        };
        // Must match post-acquire layout: RESOURCE (never UNINITIALIZED) prevents wgpu from
        // transitioning from UNDEFINED and discarding compressed DCC/CCS client data.
        let initial_state = if desc.scanout_target {
            wgpu::wgt::TextureUses::COLOR_TARGET
        } else {
            wgpu::wgt::TextureUses::RESOURCE
        };
        // SAFETY: `hal_texture` was just created from this device matching `wgpu_desc`,
        // and the `as_hal` guard above has already been dropped.
        let texture = Arc::new(unsafe {
            self.device
                .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                    hal_texture,
                    &wgpu_desc,
                    initial_state,
                )
        });
        let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));

        Ok(ImportedDmaBufTexture {
            texture,
            view,
            raw_image: vk_image,
            width: desc.width,
            height: desc.height,
            format: wgpu_format,
            fourcc: desc.fourcc,
            modifier: desc.modifier,
            bgra_swizzle,
            opaque,
            scanout_target: desc.scanout_target,
            y_inverted: desc.y_inverted,
        })
    }

    /// Checks that every memory plane of the client image `vk_image` lies
    /// inside the dma-buf `fd` names. The kernel allows a dma-buf exactly the
    /// two seeks that read its size and rewind it.
    fn check_client_plane_footprint(
        &self,
        vk_image: vk::Image,
        plane_count: usize,
        fd: BorrowedFd<'_>,
    ) -> Result<()> {
        let buffer_size = rustix::fs::seek(fd.as_fd(), rustix::fs::SeekFrom::End(0))
            .context("reading the client DMA-BUF's size")?;
        rustix::fs::seek(fd.as_fd(), rustix::fs::SeekFrom::Start(0))
            .context("rewinding the client DMA-BUF")?;
        let aspects = [
            vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
        ];
        let layouts: Vec<vk::SubresourceLayout> = aspects
            .iter()
            .take(plane_count)
            .map(|&aspect_mask| {
                // SAFETY: `vk_image` is a live `DRM_FORMAT_MODIFIER_EXT` image
                // of `self.raw_device` with `plane_count` memory planes.
                unsafe {
                    self.raw_device.get_image_subresource_layout(
                        vk_image,
                        vk::ImageSubresource {
                            aspect_mask,
                            mip_level: 0,
                            array_layer: 0,
                        },
                    )
                }
            })
            .collect();
        check_plane_footprint(&layouts, buffer_size)
    }

    /// Imports plane 0's buffer, which holds every plane, as the image's one
    /// dedicated allocation and binds it.
    fn bind_dmabuf_memory(
        &self,
        vk_image: vk::Image,
        planes: &[DmaBufPlaneDesc],
        fds: &[BorrowedFd<'_>],
    ) -> Result<vk::DeviceMemory> {
        let fd_idx = planes[0].fd_index as usize;
        // SAFETY: `vk_image` is a valid image created on `self.raw_device`.
        let reqs = unsafe { self.raw_device.get_image_memory_requirements(vk_image) };
        let memory = self.import_dmabuf_memory_fd(fds[fd_idx], vk_image, &reqs)?;
        // SAFETY: `memory` was allocated matching `reqs` and has not been bound yet.
        if let Err(err) = unsafe { self.raw_device.bind_image_memory(vk_image, memory, 0) } {
            // SAFETY: `memory` is owned locally and unused on bind failure.
            unsafe { self.raw_device.free_memory(memory, None) };
            return Err(err).context("vkBindImageMemory for DMA-BUF failed");
        }
        Ok(memory)
    }

    fn import_dmabuf_memory_fd(
        &self,
        borrowed_fd: BorrowedFd<'_>,
        vk_image: vk::Image,
        reqs: &vk::MemoryRequirements,
    ) -> Result<vk::DeviceMemory> {
        // Duplicate the FD with CLOEXEC so Vulkan consumes our owned duplicate only on
        // successful `vkAllocateMemory`; on any error before that, `OwnedFd::drop` closes it.
        let dup_fd =
            fcntl_dupfd_cloexec(borrowed_fd, 0).context("dup DMA-BUF FD for Vulkan import")?;
        let raw_fd = dup_fd.into_raw_fd();

        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: `raw_fd` is a valid open DMA-BUF descriptor owned locally until consumed.
        if let Err(err) = unsafe {
            self.external_memory_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                raw_fd,
                &mut fd_props,
            )
        } {
            // SAFETY: `raw_fd` was not consumed by Vulkan on error.
            let _ = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            return Err(err).context("vkGetMemoryFdPropertiesKHR failed for DMA-BUF");
        }

        let Some(memory_type_index) =
            self.find_memory_type_index(reqs.memory_type_bits & fd_props.memory_type_bits)
        else {
            // SAFETY: `raw_fd` was not consumed by Vulkan.
            let _ = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            bail!(
                "no compatible Vulkan memory type for DMA-BUF (image bits {:#x}, fd bits {:#x})",
                reqs.memory_type_bits,
                fd_props.memory_type_bits
            );
        };

        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(vk_image);
        let mut import_info = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(raw_fd);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(memory_type_index)
            .push_next(&mut import_info)
            .push_next(&mut dedicated);

        // SAFETY: `vkAllocateMemory` takes ownership of `raw_fd` iff it returns `Ok`.
        // On `Err`, we immediately wrap `raw_fd` in `OwnedFd` to close it without leaking.
        match unsafe { self.raw_device.allocate_memory(&alloc_info, None) } {
            Ok(memory) => Ok(memory),
            Err(err) => {
                // SAFETY: Vulkan did not consume `raw_fd` because `allocate_memory` failed.
                let _ = unsafe { OwnedFd::from_raw_fd(raw_fd) };
                Err(err).context("vkAllocateMemory for DMA-BUF failed")
            }
        }
    }

    fn find_memory_type_index(&self, type_bits: u32) -> Option<u32> {
        // SAFETY: `self.physical_device` belongs to `self.raw_instance`.
        let props = unsafe {
            self.raw_instance
                .get_physical_device_memory_properties(self.physical_device)
        };
        (0..props.memory_type_count).find(|&i| (type_bits & (1u32 << i)) != 0)
    }

    pub fn record_foreign_queue_acquire(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        image: vk::Image,
        old_layout: vk::ImageLayout,
        new_layout: vk::ImageLayout,
        dst_stage: vk::PipelineStageFlags,
        dst_access: vk::AccessFlags,
    ) -> Result<()> {
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(dst_access)
            .old_layout(old_layout)
            .new_layout(new_layout)
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(self.queue_family_index)
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });

        let raw_device = &self.raw_device;
        // SAFETY: `encoder` belongs to `self.device` (Vulkan backend); `as_hal_mut`
        // ensures the underlying `vk::CommandBuffer` is open in recording state.
        let recorded = unsafe {
            encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(|hal_enc| {
                let Some(hal_enc) = hal_enc else {
                    return false;
                };
                let cmd = hal_enc.raw_handle();
                raw_device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    dst_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                true
            })
        };
        ensure!(
            recorded,
            "failed to record VK_QUEUE_FAMILY_FOREIGN_EXT acquire barrier"
        );
        Ok(())
    }

    pub fn record_foreign_queue_release(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        image: vk::Image,
        old_layout: vk::ImageLayout,
        src_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
    ) -> Result<()> {
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(src_access)
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(old_layout)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(self.queue_family_index)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });

        let raw_device = &self.raw_device;
        // SAFETY: `encoder` belongs to `self.device` (Vulkan backend); `as_hal_mut`
        // ensures the underlying `vk::CommandBuffer` is open in recording state.
        let recorded = unsafe {
            encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(|hal_enc| {
                let Some(hal_enc) = hal_enc else {
                    return false;
                };
                let cmd = hal_enc.raw_handle();
                raw_device.cmd_pipeline_barrier(
                    cmd,
                    src_stage,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                true
            })
        };
        ensure!(
            recorded,
            "failed to record VK_QUEUE_FAMILY_FOREIGN_EXT release barrier"
        );
        Ok(())
    }

    fn create_export_signal_semaphore(&self) -> Result<vk::Semaphore> {
        let mut export_info = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let sem_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `export_info` stays live across `create_semaphore`.
        unsafe { self.raw_device.create_semaphore(&sem_info, None) }
            .context("vkCreateSemaphore for exportable sync_file failed")
    }

    /// Creates a `SYNC_FD`-exportable binary `vk::Semaphore` and stages it on the
    /// next queue submission via `wgpu_hal::vulkan::Queue::add_signal_semaphore`.
    pub fn attach_signal_sync_file(&mut self) -> Result<vk::Semaphore> {
        let semaphore = self.create_export_signal_semaphore()?;

        // SAFETY: `self.queue` is a Vulkan queue created by `self.device`.
        let hal_queue = unsafe { self.queue.as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| anyhow::anyhow!("Vulkan HAL queue unavailable"))?;
        hal_queue.add_signal_semaphore(semaphore, None);
        self.retired_semaphores.push(semaphore);
        Ok(semaphore)
    }

    /// Exports a Linux `sync_file` `OwnedFd` from a semaphore signaled by the
    /// immediately preceding `queue.submit(...)` call.
    pub fn export_signal_sync_file(&self, semaphore: vk::Semaphore) -> Result<Option<OwnedFd>> {
        let get_info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: `semaphore` was created with `SYNC_FD` export support and submitted as a
        // signal semaphore.
        let raw_fd = unsafe { self.external_semaphore_fd.get_semaphore_fd(&get_info) }
            .context("vkGetSemaphoreFdKHR for sync_file failed")?;
        if raw_fd < 0 {
            // Per Vulkan spec, exporting an already-signaled SYNC_FD may return -1.
            return Ok(None);
        }
        // SAFETY: Vulkan transferred ownership of this freshly created sync_file FD.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        // Ensure close-on-exec is set on the exported descriptor.
        // SAFETY: `owned` is a live descriptor.
        let flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
        if flags >= 0 {
            // SAFETY: `owned` is a live descriptor.
            let _ = unsafe { libc::fcntl(raw_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        }
        Ok(Some(owned))
    }

    /// Zero-copy DMA-BUF present: acquires/releases slot
    /// (UNDEFINED->COLOR_ATTACHMENT_OPTIMAL->GENERAL) and client_dmabuf_images
    /// (GENERAL->SHADER_READ_ONLY_OPTIMAL->GENERAL) around record_scene, then exports a SYNC_FD
    /// signal semaphore without blocking on device.poll(Wait).
    pub fn present_to_dmabuf_slot<T>(
        &mut self,
        slot: &ImportedDmaBufTexture,
        client_dmabuf_images: &[vk::Image],
        record_scene: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
        ) -> Result<T>,
    ) -> Result<(T, Option<OwnedFd>, u64)> {
        self.reap_completed_semaphores();

        // wgpu 30 forbids mixing as_hal_mut (EncodingApi::Raw) and wgpu render passes
        // (EncodingApi::Wgpu) on one CommandEncoder, so acquire, scene, and release use three
        // encoders submitted in one ordered queue.submit.
        let mut acquire_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer dmabuf foreign acquire"),
                });
        self.record_foreign_queue_acquire(
            &mut acquire_encoder,
            slot.raw_image,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        )?;
        for &client_image in client_dmabuf_images {
            self.record_foreign_queue_acquire(
                &mut acquire_encoder,
                client_image,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::SHADER_READ,
            )?;
        }

        let mut render_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer dmabuf scene render"),
                });
        let rendered = record_scene(&mut render_encoder, &slot.view, slot.format)?;

        let mut release_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer dmabuf foreign release"),
                });
        self.record_foreign_queue_release(
            &mut release_encoder,
            slot.raw_image,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        )?;
        for &client_image in client_dmabuf_images {
            self.record_foreign_queue_release(
                &mut release_encoder,
                client_image,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::SHADER_READ,
            )?;
        }

        let acquire_cmd = acquire_encoder.finish();
        let render_cmd = render_encoder.finish();
        let release_cmd = release_encoder.finish();

        // The broker hands over neither a slot KMS still shows nor a client
        // buffer still being drawn, so the submission waits on nothing; it
        // only signals the render-done semaphore the caller exports.
        let signal_sem = self.create_export_signal_semaphore()?;

        {
            // SAFETY: `self.queue` is a Vulkan queue created by `self.device`.
            let Some(hal_queue) = (unsafe { self.queue.as_hal::<wgpu_hal::api::Vulkan>() }) else {
                self.destroy_semaphores(std::iter::once(signal_sem));
                bail!("Vulkan HAL queue unavailable");
            };
            hal_queue.add_signal_semaphore(signal_sem, None);
        }

        let submitted_ns = crate::server::monotonic_ns();
        let _submission = self.queue.submit([acquire_cmd, render_cmd, release_cmd]);
        let frame_semaphores = vec![signal_sem];
        let done = Arc::new(AtomicBool::new(false));
        let done_flag = Arc::clone(&done);
        self.queue.on_submitted_work_done(move || {
            done_flag.store(true, Ordering::Release);
        });
        self.pending_semaphores.push((done, frame_semaphores));

        let sync_fd = self.export_signal_sync_file(signal_sem)?;
        Ok((rendered, sync_fd, submitted_ns))
    }

    /// Renders an offscreen canonical RGBA8 capture while bracketing `client_dmabuf_images` with
    /// `VK_QUEUE_FAMILY_FOREIGN_EXT` acquire/release barriers (`GENERAL -> SHADER_READ_ONLY_OPTIMAL
    /// -> GENERAL`) and reads the pixels straight into `dest` at `output_stride`.
    pub fn capture_with_dmabuf_clients<T>(
        &mut self,
        width: u32,
        height: u32,
        client_dmabuf_images: &[vk::Image],
        dest: &mut [u8],
        output_stride: u32,
        record_scene: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
        ) -> Result<T>,
    ) -> Result<T> {
        self.reap_completed_semaphores();
        ensure!(
            width > 0 && height > 0,
            "capture dimensions must be positive"
        );
        let row_bytes = width
            .checked_mul(4)
            .context("capture row byte count overflow")?;
        ensure!(
            output_stride >= row_bytes,
            "capture stride {output_stride} smaller than row bytes {row_bytes}"
        );
        let required_dest = usize::try_from(output_stride)
            .ok()
            .and_then(|s| s.checked_mul(usize::try_from(height).ok()?))
            .context("capture destination buffer size overflow")?;
        ensure!(
            dest.len() >= required_dest,
            "capture destination buffer too small ({} < {required_dest})",
            dest.len()
        );
        let padded_stride = row_bytes
            .checked_add(255)
            .context("capture padded stride overflow")?
            / 256
            * 256;
        let readback_bytes = u64::from(padded_stride)
            .checked_mul(u64::from(height))
            .context("capture readback buffer size overflow")?;

        let capture_texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("seeddesk-renderer dmabuf capture target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let capture_view = capture_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("seeddesk-renderer dmabuf capture readback"),
            size: readback_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut acquire_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer capture dmabuf foreign acquire"),
                });
        for &client_image in client_dmabuf_images {
            self.record_foreign_queue_acquire(
                &mut acquire_encoder,
                client_image,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::SHADER_READ,
            )?;
        }

        let mut render_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer capture dmabuf render"),
                });
        let rendered = record_scene(
            &mut render_encoder,
            &capture_view,
            wgpu::TextureFormat::Rgba8Unorm,
        )?;
        render_encoder.copy_texture_to_buffer(
            capture_texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_stride),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        let mut release_encoder =
            self.device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("seeddesk-renderer capture dmabuf foreign release"),
                });
        for &client_image in client_dmabuf_images {
            self.record_foreign_queue_release(
                &mut release_encoder,
                client_image,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::AccessFlags::SHADER_READ,
            )?;
        }

        let submission = self.queue.submit([
            acquire_encoder.finish(),
            render_encoder.finish(),
            release_encoder.finish(),
        ]);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(60)),
            })
            .context("Vulkan capture readback poll failed")?;
        rx.recv()
            .context("Vulkan capture readback callback dropped")?
            .context("Vulkan capture readback mapping failed")?;
        {
            let mapped = readback
                .slice(..)
                .get_mapped_range()
                .context("failed to access mapped Vulkan capture readback range")?;
            let row_len = row_bytes as usize;
            let src_stride = padded_stride as usize;
            let dst_stride = output_stride as usize;
            for y in 0..height as usize {
                let src_off = y * src_stride;
                let dst_off = y * dst_stride;
                dest[dst_off..dst_off + row_len]
                    .copy_from_slice(&mapped[src_off..src_off + row_len]);
            }
        }
        readback.unmap();
        Ok(rendered)
    }

    fn destroy_semaphores(&self, sems: impl IntoIterator<Item = vk::Semaphore>) {
        for sem in sems {
            // SAFETY: caller ensures `sem` is no longer referenced by any in-flight GPU work.
            unsafe { self.raw_device.destroy_semaphore(sem, None) };
        }
    }

    /// Frees what the GPU has finished with, as every present does: a frame
    /// that presents nothing calls it alone.
    pub(crate) fn reap_completed_semaphores(&mut self) {
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut idx = 0;
        while idx < self.pending_semaphores.len() {
            if self.pending_semaphores[idx].0.load(Ordering::Acquire) {
                let (_, sems) = self.pending_semaphores.swap_remove(idx);
                self.destroy_semaphores(sems);
            } else {
                idx += 1;
            }
        }
    }

    fn reap_all_semaphores(&mut self) {
        let pending = std::mem::take(&mut self.pending_semaphores);
        for (_, sems) in pending {
            self.destroy_semaphores(sems);
        }
        let retired = std::mem::take(&mut self.retired_semaphores);
        self.destroy_semaphores(retired);
    }
}

impl Drop for VulkanDmaBufContext {
    fn drop(&mut self) {
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(2)),
        });
        self.reap_all_semaphores();
    }
}

/// Probes the top Vulkan adapter for Tier 2 DMA-BUF + sync_file support and opens
/// VulkanDmaBufContext; missing /dev/dri, Vulkan, or lavapipe (lacks
/// VK_EXT_image_drm_format_modifier and VK_KHR_external_semaphore_fd) falls back to
/// TransportKind::MemfdShm.
pub fn probe_vulkan_dmabuf(allow_software_vulkan: bool) -> VulkanDmaBufProbe {
    let instance = seeddesk_gpu::instance();
    let adapters = seeddesk_gpu::candidates(&instance, allow_software_vulkan);
    let mut best_fallback_caps: Option<VulkanDmaBufCapabilities> = None;

    for adapter in adapters {
        let info = adapter.get_info();
        let identity = seeddesk_gpu::identity(&info);
        match try_open_adapter_for_dmabuf(&adapter, &identity) {
            Ok((caps, Some(ctx))) => {
                return VulkanDmaBufProbe {
                    transport: TransportKind::DmaBufSyncFile,
                    capabilities: caps,
                    context: Some(ctx),
                };
            }
            Ok((caps, None)) => {
                if best_fallback_caps.is_none() {
                    best_fallback_caps = Some(caps);
                }
            }
            Err(err) => {
                tracing::debug!(
                    adapter = %identity,
                    error = %err,
                    "Vulkan DMA-BUF probe declined adapter, falling back"
                );
                if best_fallback_caps.is_none() {
                    best_fallback_caps = Some(VulkanDmaBufCapabilities {
                        device_identity: identity,
                        ..VulkanDmaBufCapabilities::default()
                    });
                }
            }
        }
    }

    VulkanDmaBufProbe {
        transport: TransportKind::MemfdShm,
        capabilities: best_fallback_caps.unwrap_or_else(|| VulkanDmaBufCapabilities {
            device_identity: "cpu-software".to_owned(),
            ..VulkanDmaBufCapabilities::default()
        }),
        context: None,
    }
}

fn try_open_adapter_for_dmabuf(
    adapter: &wgpu::Adapter,
    device_identity: &str,
) -> Result<(VulkanDmaBufCapabilities, Option<VulkanDmaBufContext>)> {
    let (caps, opened) = {
        // SAFETY: `adapter` was enumerated from `wgpu::Backends::VULKAN`.
        let Some(hal_adapter) = (unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }) else {
            return Ok((
                VulkanDmaBufCapabilities {
                    device_identity: device_identity.to_owned(),
                    ..VulkanDmaBufCapabilities::default()
                },
                None,
            ));
        };

        let phys_caps = hal_adapter.physical_device_capabilities();
        let has_external_memory_fd = phys_caps.supports_extension(vk::KHR_EXTERNAL_MEMORY_FD_NAME);
        let has_external_memory_dma_buf =
            phys_caps.supports_extension(vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME);
        let has_external_semaphore_fd =
            phys_caps.supports_extension(vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME);
        let has_queue_family_foreign =
            phys_caps.supports_extension(vk::EXT_QUEUE_FAMILY_FOREIGN_NAME);
        let has_physical_device_drm =
            phys_caps.supports_extension(vk::EXT_PHYSICAL_DEVICE_DRM_NAME);
        let has_image_drm_format_modifier =
            phys_caps.supports_extension(vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME);

        let raw_instance = hal_adapter.shared_instance().raw_instance().clone();
        let physical_device = hal_adapter.raw_physical_device();

        let drm_nodes = if has_physical_device_drm {
            query_drm_device_ids(&raw_instance, physical_device)
        } else {
            DrmDeviceNodes::default()
        };
        let drm_primary_device = drm_nodes.primary;
        let drm_render_device = drm_nodes.render;

        let probed_modifiers = if has_image_drm_format_modifier {
            query_drm_format_modifiers(&raw_instance, physical_device, has_external_memory_dma_buf)
        } else {
            Vec::new()
        };

        let is_hardware_drm_adapter = adapter.get_info().device_type != wgpu::DeviceType::Cpu
            && (drm_primary_device.is_some() || drm_render_device.is_some());
        let supports_dmabuf_sync_file = is_hardware_drm_adapter
            && has_external_memory_fd
            && has_external_memory_dma_buf
            && has_external_semaphore_fd
            && has_queue_family_foreign
            && has_image_drm_format_modifier
            && !probed_modifiers.is_empty();

        let caps = VulkanDmaBufCapabilities {
            device_identity: device_identity.to_owned(),
            has_external_memory_fd,
            has_external_memory_dma_buf,
            has_external_semaphore_fd,
            has_queue_family_foreign,
            has_physical_device_drm,
            has_image_drm_format_modifier,
            supports_dmabuf_sync_file,
            drm_primary_device,
            drm_render_device,
            probed_modifiers,
        };

        if !supports_dmabuf_sync_file {
            return Ok((caps, None));
        }

        let mut extra_extensions: Vec<&'static CStr> = vec![
            vk::KHR_EXTERNAL_MEMORY_FD_NAME,
            vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME,
            vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME,
            vk::EXT_QUEUE_FAMILY_FOREIGN_NAME,
            vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME,
        ];
        if has_physical_device_drm {
            extra_extensions.push(vk::EXT_PHYSICAL_DEVICE_DRM_NAME);
        }
        let has_external_memory_host = phys_caps.supports_extension(HOST_MEMORY_EXTENSION);
        if has_external_memory_host {
            extra_extensions.push(HOST_MEMORY_EXTENSION);
        }

        let callback: Box<vk_hal::CreateDeviceCallback<'_>> = Box::new(move |args| {
            for ext in &extra_extensions {
                if !args.extensions.contains(ext) {
                    args.extensions.push(*ext);
                }
            }
        });

        // SAFETY: Every extension added by `callback` was checked with `supports_extension`
        // above; no wgpu-required extensions or features are removed.
        let open_device = unsafe {
            hal_adapter.open_with_callback(
                wgpu::Features::empty(),
                &wgpu::Limits::default(),
                &wgpu::MemoryHints::Performance,
                Some(callback),
            )
        }
        .map_err(|err| anyhow::anyhow!("open_with_callback failed for DMA-BUF device: {err:?}"))?;

        let raw_device = open_device.device.raw_device().clone();
        let queue_family_index = open_device.device.queue_family_index();

        (
            caps,
            (
                open_device,
                raw_instance,
                raw_device,
                physical_device,
                queue_family_index,
                has_external_memory_host,
            ),
        )
    };

    let (
        open_device,
        raw_instance,
        raw_device,
        physical_device,
        queue_family_index,
        has_external_memory_host,
    ) = opened;
    let desc = wgpu::DeviceDescriptor {
        label: Some("seeddesk-renderer vulkan dmabuf"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    };

    // SAFETY: `open_device` was just created from `adapter` matching `desc`, and the
    // `hal_adapter` lock guard was dropped before this call.
    let (device, queue) =
        unsafe { adapter.create_device_from_hal::<wgpu_hal::api::Vulkan>(open_device, &desc) }
            .context("create_device_from_hal failed for DMA-BUF device")?;

    let external_memory_fd = ash::khr::external_memory_fd::Device::new(&raw_instance, &raw_device);
    let external_semaphore_fd =
        ash::khr::external_semaphore_fd::Device::new(&raw_instance, &raw_device);

    let shader_facts = VulkanShaderFacts::of(&device, adapter);
    let device = Arc::new(device);
    let host_memory = has_external_memory_host
        .then(|| {
            // SAFETY: the device was opened above on this physical device
            // with the extension enabled.
            unsafe {
                HostMemoryImporter::new(
                    Arc::clone(&device),
                    &raw_instance,
                    physical_device,
                    raw_device.clone(),
                )
            }
        })
        .flatten();

    Ok((
        caps.clone(),
        Some(VulkanDmaBufContext {
            device,
            queue: Arc::new(queue),
            raw_device,
            raw_instance,
            physical_device,
            queue_family_index,
            external_memory_fd,
            external_semaphore_fd,
            capabilities: caps,
            shader_facts,
            host_memory,
            pending_semaphores: Vec::new(),
            retired_semaphores: Vec::new(),
        }),
    ))
}

#[derive(Default)]
struct DrmDeviceNodes {
    primary: Option<(i64, i64)>,
    render: Option<(i64, i64)>,
}

fn query_drm_device_ids(
    raw_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> DrmDeviceNodes {
    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
    // SAFETY: `physical_device` belongs to `raw_instance` and supports `VK_EXT_physical_device_drm`.
    unsafe {
        raw_instance.get_physical_device_properties2(physical_device, &mut props2);
    }
    let primary =
        (drm_props.has_primary != 0).then_some((drm_props.primary_major, drm_props.primary_minor));
    let render =
        (drm_props.has_render != 0).then_some((drm_props.render_major, drm_props.render_minor));
    DrmDeviceNodes { primary, render }
}

/// Queries modifiers per probed fourcc; a modifier stays sampleable only when
/// query_client_image_format confirms it (without VK_EXT_external_memory_dma_buf, no query runs and
/// none is confirmed).
fn query_drm_format_modifiers(
    raw_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    has_external_memory_dma_buf: bool,
) -> Vec<ProbedModifier> {
    let mut out = Vec::new();
    for &fourcc in PROBED_DRM_FOURCCS {
        let Some((vk_format, _, _)) = drm_fourcc_to_formats(fourcc) else {
            continue;
        };

        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut fmt_props2 = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: First query with null pointer retrieves `drm_format_modifier_count`.
        unsafe {
            raw_instance.get_physical_device_format_properties2(
                physical_device,
                vk_format,
                &mut fmt_props2,
            );
        }
        let count = (mod_list.drm_format_modifier_count as usize).min(MAX_MODIFIERS_PER_FORMAT);
        if count == 0 {
            continue;
        }

        let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut mod_list_filled = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut props);
        let mut fmt_props2_filled =
            vk::FormatProperties2::default().push_next(&mut mod_list_filled);
        // SAFETY: `props` has `count` initialized entries valid for the duration of the call.
        unsafe {
            raw_instance.get_physical_device_format_properties2(
                physical_device,
                vk_format,
                &mut fmt_props2_filled,
            );
        }

        let returned = (mod_list_filled.drm_format_modifier_count as usize).min(props.len());
        for entry in &props[..returned] {
            let (features_sampleable, renderable) =
                modifier_roles(entry.drm_format_modifier_tiling_features);
            let client_max_extent = if !features_sampleable {
                None
            } else if has_external_memory_dma_buf {
                client_max_extent(query_client_image_format(
                    raw_instance,
                    physical_device,
                    vk_format,
                    entry.drm_format_modifier,
                ))
            } else {
                client_max_extent(ClientImageFormatQuery::NotRun)
            };
            let sampleable = client_max_extent.is_some();
            if sampleable || renderable {
                out.push(ProbedModifier {
                    format: DrmFormatModifier {
                        fourcc,
                        modifier: entry.drm_format_modifier,
                        plane_count: entry.drm_format_modifier_plane_count,
                        renderable,
                        sampleable: Some(sampleable),
                    },
                    sampleable,
                    client_max_extent,
                });
            }
        }
    }
    out
}

/// Queries DMA-BUF importability using the exact client image parameters of
/// VulkanDmaBufContext::import_dmabuf_texture (requires VK_EXT_external_memory_dma_buf); gate
/// workers only have a CPU Vulkan device so real-device paths do not run in gates.
fn query_client_image_format(
    raw_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    vk_format: vk::Format,
    modifier: u64,
) -> ClientImageFormatQuery {
    let (usage, flags) = client_image_flags();
    let mut external_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let format_info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(vk_format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(usage)
        .flags(flags)
        .push_next(&mut external_info)
        .push_next(&mut modifier_info);
    let mut external_properties = vk::ExternalImageFormatProperties::default();
    let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external_properties);
    // SAFETY: `physical_device` belongs to `raw_instance`, which provides the
    // Vulkan 1.1 query; every chained structure outlives the call, and the
    // caller checked that the device lists `VK_EXT_external_memory_dma_buf`
    // and `VK_EXT_image_drm_format_modifier`.
    let answered = unsafe {
        raw_instance.get_physical_device_image_format_properties2(
            physical_device,
            &format_info,
            &mut properties,
        )
    };
    let max_extent = properties.image_format_properties.max_extent;
    if answered.is_err() {
        return ClientImageFormatQuery::Refused;
    }
    let memory = external_properties.external_memory_properties;
    ClientImageFormatQuery::Answered {
        max_extent,
        external_memory_features: memory.external_memory_features,
        compatible_handle_types: memory.compatible_handle_types,
    }
}

/// Returns (sampleable, renderable) matching VulkanDmaBufContext::import_dmabuf_texture usages
/// (SAMPLED_IMAGE|TRANSFER_SRC for clients; color-attachment|transfer-dst|sampled for scanout
/// targets) so unsupported modifiers are filtered before vkCreateImage.
fn modifier_roles(features: vk::FormatFeatureFlags) -> (bool, bool) {
    let sampleable = features
        .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::TRANSFER_SRC);
    let renderable = features.contains(
        vk::FormatFeatureFlags::COLOR_ATTACHMENT
            | vk::FormatFeatureFlags::TRANSFER_DST
            | vk::FormatFeatureFlags::SAMPLED_IMAGE,
    );
    (sampleable, renderable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renderable_modifier_needs_every_feature_a_scanout_target_uses() {
        use vk::FormatFeatureFlags as F;
        assert_eq!(
            modifier_roles(F::COLOR_ATTACHMENT | F::TRANSFER_DST | F::SAMPLED_IMAGE),
            (false, true)
        );
        assert_eq!(
            modifier_roles(
                F::COLOR_ATTACHMENT | F::TRANSFER_DST | F::SAMPLED_IMAGE | F::TRANSFER_SRC
            ),
            (true, true)
        );
        assert_eq!(modifier_roles(F::COLOR_ATTACHMENT), (false, false));
        assert_eq!(
            modifier_roles(F::COLOR_ATTACHMENT | F::SAMPLED_IMAGE),
            (false, false)
        );
        assert_eq!(
            modifier_roles(F::COLOR_ATTACHMENT | F::TRANSFER_DST),
            (false, false)
        );
        assert_eq!(modifier_roles(F::empty()), (false, false));
    }

    #[test]
    fn a_sampleable_modifier_needs_every_feature_a_client_buffer_uses() {
        use vk::FormatFeatureFlags as F;
        assert_eq!(
            modifier_roles(F::SAMPLED_IMAGE | F::TRANSFER_SRC),
            (true, false)
        );
        // A client buffer is created with transfer-source usage too.
        assert_eq!(modifier_roles(F::SAMPLED_IMAGE), (false, false));
        assert_eq!(modifier_roles(F::TRANSFER_SRC), (false, false));
    }

    #[test]
    fn advertised_modifiers_admit_linear_and_nvidia_block_linear_and_refuse_the_rest() {
        const LINEAR: u64 = 0;
        // DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D(compression 0, sector 1, kind 0xfe, gen 2, log2 height 4).
        const NVIDIA_BLOCK_LINEAR: u64 = 0x0300_0000_0060_6014;
        const AMD_DCC: u64 = 0x0200_0000_0001_0101;
        const RENDER_ONLY: u64 = 0x0200_0000_0000_0001;
        let ab24 = drm_fourcc(*b"AB24");
        let xr24 = drm_fourcc(*b"XR24");
        let probed = |fourcc, modifier, plane_count, renderable, sampleable| ProbedModifier {
            format: DrmFormatModifier {
                fourcc,
                modifier,
                plane_count,
                renderable,
                sampleable: Some(sampleable),
            },
            sampleable,
            client_max_extent: sampleable.then_some((8192, 8192)),
        };
        let advertised = [
            probed(ab24, LINEAR, 1, true, true),
            probed(ab24, NVIDIA_BLOCK_LINEAR, 1, true, true),
            probed(ab24, AMD_DCC, 2, false, true),
            // Renderable, but without `TRANSFER_SRC` a client buffer cannot use it.
            probed(ab24, RENDER_ONLY, 1, true, false),
        ];

        for modifier in [LINEAR, NVIDIA_BLOCK_LINEAR] {
            check_advertised_modifier(&advertised, ab24, modifier, 1, true).unwrap();
            check_advertised_modifier(&advertised, ab24, modifier, 1, false).unwrap();
        }
        // A multi-plane modifier imports with all of its memory planes, for sampling.
        check_advertised_modifier(&advertised, ab24, AMD_DCC, 2, false).unwrap();
        assert!(check_advertised_modifier(&advertised, ab24, AMD_DCC, 1, false).is_err());
        // A sampleable-only modifier is refused for a scanout target, and a
        // renderable-only one for a client buffer.
        assert!(check_advertised_modifier(&advertised, ab24, AMD_DCC, 2, true).is_err());
        check_advertised_modifier(&advertised, ab24, RENDER_ONLY, 1, true).unwrap();
        assert!(check_advertised_modifier(&advertised, ab24, RENDER_ONLY, 1, false).is_err());
        // A modifier the device never listed, and an implicit one, are refused.
        assert!(
            check_advertised_modifier(&advertised, ab24, 0x0300_0000_0000_0001, 1, false).is_err()
        );
        assert!(
            check_advertised_modifier(&advertised, ab24, DRM_FORMAT_MOD_INVALID, 1, false).is_err()
        );
        // A fourcc with nothing advertised is refused for a client buffer,
        // and left to the driver for the broker's own scanout target.
        assert!(check_advertised_modifier(&advertised, xr24, LINEAR, 1, false).is_err());
        assert_eq!(
            check_advertised_modifier(&advertised, xr24, NVIDIA_BLOCK_LINEAR, 1, true).unwrap(),
            None
        );
        assert!(
            check_advertised_modifier(&advertised, xr24, DRM_FORMAT_MOD_INVALID, 1, true).is_err()
        );
    }

    const AMD_TILED: u64 = 0x0200_0000_0001_0101;

    fn client_entry(fourcc: u32, modifier: u64, extent: (u32, u32)) -> ProbedModifier {
        ProbedModifier {
            format: DrmFormatModifier {
                fourcc,
                modifier,
                plane_count: 1,
                renderable: false,
                sampleable: Some(true),
            },
            sampleable: true,
            client_max_extent: Some(extent),
        }
    }

    fn client_desc<'a>(
        size: (u32, u32),
        modifier: u64,
        planes: &'a [DmaBufPlaneDesc],
    ) -> DmaBufImportDesc<'a> {
        DmaBufImportDesc {
            label: "client",
            width: size.0,
            height: size.1,
            fourcc: drm_fourcc(*b"AB24"),
            modifier,
            planes,
            scanout_target: false,
            y_inverted: false,
        }
    }

    fn plane(fd_index: u32, stride: u32) -> DmaBufPlaneDesc {
        DmaBufPlaneDesc {
            fd_index,
            offset: 0,
            stride,
        }
    }

    #[test]
    fn a_client_buffer_fits_the_device_limit_and_its_layout_s_extent() {
        let ab24 = drm_fourcc(*b"AB24");
        let info = drm_fourcc_info(ab24).unwrap();
        let wide = [plane(0, 64 * 1024)];
        let fits = |entry: &ProbedModifier, size: (u32, u32)| {
            check_client_buffer_description(
                &info,
                entry,
                &client_desc(size, AMD_TILED, &wide),
                8192,
            )
        };
        // The layout allows more than the device: the device's limit binds.
        let roomy = client_entry(ab24, AMD_TILED, (16_384, 16_384));
        fits(&roomy, (8192, 8192)).unwrap();
        assert!(fits(&roomy, (8193, 1)).is_err());
        assert!(fits(&roomy, (1, 8193)).is_err());
        // The layout allows less than the device: the layout's extent binds.
        let narrow = client_entry(ab24, AMD_TILED, (4096, 2048));
        fits(&narrow, (4096, 2048)).unwrap();
        assert!(fits(&narrow, (4097, 2048)).is_err());
        assert!(fits(&narrow, (4096, 2049)).is_err());
        // An entry with no confirmed extent admits nothing.
        let unconfirmed = ProbedModifier {
            client_max_extent: None,
            ..narrow
        };
        assert!(fits(&unconfirmed, (1, 1)).is_err());
    }

    #[test]
    fn a_linear_client_buffer_s_row_pitch_holds_a_row_of_pixels() {
        let check = |code: [u8; 4], stride: u32, modifier: u64| {
            let fourcc = drm_fourcc(code);
            let planes = [plane(0, stride)];
            check_client_buffer_description(
                &drm_fourcc_info(fourcc).unwrap(),
                &client_entry(fourcc, modifier, (8192, 8192)),
                &DmaBufImportDesc {
                    fourcc,
                    ..client_desc((100, 10), modifier, &planes)
                },
                8192,
            )
        };
        check(*b"AB24", 400, DRM_FORMAT_MOD_LINEAR).unwrap();
        assert!(check(*b"AB24", 399, DRM_FORMAT_MOD_LINEAR).is_err());
        check(*b"AB4H", 800, DRM_FORMAT_MOD_LINEAR).unwrap();
        assert!(check(*b"AB4H", 799, DRM_FORMAT_MOD_LINEAR).is_err());
        // A tiled layout's pitch is the driver's to check.
        check(*b"AB24", 4, AMD_TILED).unwrap();
    }

    #[test]
    fn every_plane_of_a_client_image_lies_inside_its_buffer() {
        let layout = |offset: u64, size: u64| vk::SubresourceLayout {
            offset,
            size,
            row_pitch: 0,
            array_pitch: 0,
            depth_pitch: 0,
        };
        check_plane_footprint(&[layout(0, 4096), layout(4096, 1024)], 5120).unwrap();
        assert!(check_plane_footprint(&[layout(0, 4096), layout(4096, 1025)], 5120).is_err());
        assert!(check_plane_footprint(&[layout(u64::MAX - 1, 4)], u64::MAX).is_err());
    }

    #[test]
    fn a_dma_buf_s_planes_must_lie_in_one_buffer() {
        let memfd = |name| {
            rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).expect("a memfd")
        };
        let first = memfd("first");
        let duplicate = fcntl_dupfd_cloexec(&first, 0).unwrap();
        let other = memfd("other");
        let planes = [plane(0, 256), plane(1, 64)];
        check_planes_in_one_buffer(&planes, &[first.as_fd(), duplicate.as_fd()]).unwrap();
        assert!(check_planes_in_one_buffer(&planes, &[first.as_fd(), other.as_fd()]).is_err());
        assert!(check_planes_in_one_buffer(&planes, &[first.as_fd()]).is_err());
    }

    #[test]
    fn only_a_confirmed_importable_dma_buf_layout_gets_a_client_extent() {
        let answered = |features, handles| ClientImageFormatQuery::Answered {
            max_extent: vk::Extent3D {
                width: 16_384,
                height: 8192,
                depth: 1,
            },
            external_memory_features: features,
            compatible_handle_types: handles,
        };
        use vk::ExternalMemoryFeatureFlags as Feature;
        use vk::ExternalMemoryHandleTypeFlags as Handle;
        assert_eq!(
            client_max_extent(answered(
                Feature::IMPORTABLE | Feature::DEDICATED_ONLY,
                Handle::DMA_BUF_EXT | Handle::OPAQUE_FD
            )),
            Some((16_384, 8192))
        );
        assert_eq!(
            client_max_extent(answered(Feature::EXPORTABLE, Handle::DMA_BUF_EXT)),
            None
        );
        assert_eq!(
            client_max_extent(answered(Feature::IMPORTABLE, Handle::OPAQUE_FD)),
            None
        );
        assert_eq!(client_max_extent(ClientImageFormatQuery::Refused), None);
        assert_eq!(client_max_extent(ClientImageFormatQuery::NotRun), None);
    }

    #[test]
    fn linear_rows_take_four_or_eight_bytes_a_pixel() {
        for code in [*b"AB24", *b"XB24", *b"AR24", *b"XR24", *b"AB30"] {
            assert_eq!(
                drm_fourcc_info(drm_fourcc(code)).unwrap().bytes_per_pixel,
                4
            );
        }
        for code in [*b"AB4H", *b"XB4H"] {
            assert_eq!(
                drm_fourcc_info(drm_fourcc(code)).unwrap().bytes_per_pixel,
                8
            );
        }
    }

    #[test]
    fn drm_fourcc_mapping_covers_standard_sdr_and_fp16_formats() {
        let ab24 = drm_fourcc_to_formats(drm_fourcc(*b"AB24")).unwrap();
        assert_eq!(
            ab24,
            (
                vk::Format::R8G8B8A8_UNORM,
                wgpu::TextureFormat::Rgba8Unorm,
                false
            )
        );

        let xr24 = drm_fourcc_to_formats(drm_fourcc(*b"XR24")).unwrap();
        assert_eq!(
            xr24,
            (
                vk::Format::B8G8R8A8_UNORM,
                wgpu::TextureFormat::Bgra8Unorm,
                true
            )
        );

        let ab4h = drm_fourcc_to_formats(drm_fourcc(*b"AB4H")).unwrap();
        assert_eq!(
            ab4h,
            (
                vk::Format::R16G16B16A16_SFLOAT,
                wgpu::TextureFormat::Rgba16Float,
                false
            )
        );
        assert!(drm_fourcc_to_formats(0).is_none());
    }

    #[test]
    fn drm_fourcc_info_classifies_every_probed_format_and_marks_x_formats_opaque() {
        for &fourcc in PROBED_DRM_FOURCCS {
            assert!(
                drm_fourcc_info(fourcc).is_some(),
                "probed fourcc {fourcc:#010x} must have a format mapping"
            );
        }
        for code in [*b"XR24", *b"XB24", *b"XB4H"] {
            let info = drm_fourcc_info(drm_fourcc(code)).unwrap();
            assert!(info.opaque, "{code:?} has no alpha channel");
        }
        for code in [*b"AR24", *b"AB24", *b"AB4H", *b"AB30"] {
            let info = drm_fourcc_info(drm_fourcc(code)).unwrap();
            assert!(!info.opaque, "{code:?} carries an alpha channel");
        }
        assert!(drm_fourcc_info(0).is_none());
    }

    /// Whatever the device's image-format query answered, a layout is
    /// sampleable exactly when it carries a confirmed client extent, and the
    /// broker's table says the same.
    #[track_caller]
    fn assert_sampleable_layouts_are_confirmed(capabilities: &VulkanDmaBufCapabilities) {
        for probed in &capabilities.probed_modifiers {
            assert_eq!(probed.sampleable, probed.client_max_extent.is_some());
            assert_eq!(probed.format.sampleable, Some(probed.sampleable));
            assert!(probed.sampleable || probed.format.renderable);
            if !capabilities.has_external_memory_dma_buf {
                assert!(!probed.sampleable);
            }
        }
    }

    #[test]
    fn vulkan_dmabuf_probe_gracefully_succeeds_or_falls_back_on_headless_runners() {
        let probe_hw = probe_vulkan_dmabuf(false);
        assert!(!probe_hw.capabilities.device_identity.is_empty());
        assert_sampleable_layouts_are_confirmed(&probe_hw.capabilities);
        if probe_hw.transport == TransportKind::DmaBufSyncFile {
            assert!(probe_hw.context.is_some());
            assert!(probe_hw.capabilities.supports_dmabuf_sync_file);
            assert!(!probe_hw.capabilities.probed_modifiers.is_empty());
        } else {
            assert_eq!(probe_hw.transport, TransportKind::MemfdShm);
            assert!(probe_hw.context.is_none());
        }

        // Software Vulkan (lavapipe) probe must also succeed cleanly without panicking.
        let probe_sw = probe_vulkan_dmabuf(true);
        assert!(!probe_sw.capabilities.device_identity.is_empty());
        assert_sampleable_layouts_are_confirmed(&probe_sw.capabilities);
        if probe_sw.transport == TransportKind::DmaBufSyncFile {
            let ctx = probe_sw
                .context
                .expect("DmaBufSyncFile transport must carry a VulkanDmaBufContext");
            let dev_a = ctx.shared_device();
            let dev_b = ctx.shared_device();
            let q_a = ctx.shared_queue();
            let q_b = ctx.shared_queue();
            assert!(Arc::ptr_eq(&dev_a, &dev_b));
            assert!(Arc::ptr_eq(&q_a, &q_b));
            let renderer = seeddesk_render::SceneRenderer::with_shared_vulkan(
                dev_a,
                q_a,
                seeddesk_render::SceneRendererConfig::default(),
            )
            .expect("SceneRenderer::with_shared_vulkan must accept VulkanDmaBufContext device");
            assert!(Arc::ptr_eq(
                renderer.shared_vulkan_device().unwrap(),
                &dev_b
            ));
            assert!(Arc::ptr_eq(renderer.shared_vulkan_queue().unwrap(), &q_b));
        } else {
            assert_eq!(probe_sw.transport, TransportKind::MemfdShm);
            assert!(probe_sw.context.is_none());
        }
    }
}
