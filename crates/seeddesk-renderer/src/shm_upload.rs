//! Shared-memory client buffers on Tier 2 Vulkan.
//!
//! Each surface has one GPU texture in its buffers' own byte order, which the
//! renderer samples as it samples a client's DMA-BUF: nothing is swizzled and
//! nothing is packed. A commit is copied into it when a frame first draws the
//! surface, by the GPU straight out of the broker's upload memfd where the
//! driver imports it (`VK_EXT_external_memory_host`), otherwise through
//! `wgpu`'s staging memory. What every commit since the last copy changed is
//! copied and no more; each memfd holds its whole buffer, so the newest one
//! has all of it.
//!
//! The memfds of a surface are mapped and imported once and kept by their
//! identity, because the broker hands the same few over again and again. They
//! go with the surface, and a size or format change starts afresh; memory the
//! GPU still copies from is freed only once it is done
//! ([`crate::host_memory`]). While it copies, the broker must not write:
//! [`ShmUploads::reading`] names those buffers in every registration's answer.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::pixel_region::PixelRegion;
use seeddesk_core::renderer_protocol::{ClientBufferDamage, SealedMemfd, MAX_SHM_UPLOAD_SLOTS};
use seeddesk_render::{SceneRenderer, SurfaceAlpha};
use seeddesk_scene::SurfaceId;
use wgpu_hal::Device as _;

use crate::host_memory::{HostCopy, HostMemory, HostMemoryImporter};

/// How a client's shared-memory pixels sit in memory, four bytes each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShmLayout {
    /// Blue comes first and red third (`ARGB8888`/`XRGB8888`), the reverse
    /// of RGBA8.
    pub(crate) red_third: bool,
    /// The fourth byte is padding (`XRGB8888`/`XBGR8888`): every pixel is
    /// opaque, whatever the byte holds.
    pub(crate) opaque: bool,
}

impl ShmLayout {
    pub(crate) fn of(fourcc: u32) -> Result<Self> {
        use seeddesk_core::renderer_protocol::{
            SHM_ABGR8888_FOURCC, SHM_ARGB8888_FOURCC, SHM_XBGR8888_FOURCC, SHM_XRGB8888_FOURCC,
        };
        let (red_third, opaque) = match fourcc {
            SHM_ARGB8888_FOURCC => (true, false),
            SHM_XRGB8888_FOURCC => (true, true),
            SHM_ABGR8888_FOURCC => (false, false),
            SHM_XBGR8888_FOURCC => (false, true),
            other => bail!("shared-memory client buffers in DRM fourcc {other:#010x} are not read"),
        };
        Ok(Self { red_third, opaque })
    }

    fn texture_format(self) -> wgpu::TextureFormat {
        if self.red_third {
            wgpu::TextureFormat::Bgra8Unorm
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        }
    }
}

/// A checked shared-memory client buffer: rows of `width` four-byte pixels,
/// `stride >= width * 4` bytes apart, `height` of them within `len` bytes, no
/// larger than a texture of the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShmBuffer {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: u32,
    pub(crate) len: usize,
    pub(crate) layout: ShmLayout,
}

/// What is mapped and imported now, for every surface together.
#[derive(Debug, Default)]
struct LiveCounts {
    mappings: AtomicUsize,
    imports: AtomicUsize,
}

struct Mapping {
    memfd: SealedMemfd,
    counts: Arc<LiveCounts>,
}

impl Mapping {
    fn new(memfd: SealedMemfd, counts: &Arc<LiveCounts>) -> Self {
        counts.mappings.fetch_add(1, Ordering::Relaxed);
        Self {
            memfd,
            counts: Arc::clone(counts),
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        self.counts.mappings.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What an imported buffer holds: the mapping, counted as an import until the
/// Vulkan buffer over it is gone.
struct ImportedMapping(Arc<Mapping>);

impl ImportedMapping {
    fn new(mapping: &Arc<Mapping>) -> Self {
        mapping.counts.imports.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(mapping))
    }
}

impl Drop for ImportedMapping {
    fn drop(&mut self) {
        self.0.counts.imports.fetch_sub(1, Ordering::Relaxed);
    }
}

impl HostMemory for ImportedMapping {
    fn as_ptr(&self) -> *const u8 {
        self.0.memfd.as_slice().as_ptr()
    }

    fn byte_len(&self) -> usize {
        self.0.memfd.len()
    }
}

struct Backing {
    /// The file's identity. The mapping keeps the file open, so no other file
    /// can come by it meanwhile.
    id: (u64, u64),
    mapping: Arc<Mapping>,
    import: Option<wgpu::Buffer>,
}

struct ShmSurface {
    buffer: ShmBuffer,
    texture: Arc<wgpu::Texture>,
    view: Arc<wgpu::TextureView>,
    /// Mapped memfds, the most recently registered one last: the active
    /// buffer's pixels.
    backings: Vec<Backing>,
    buffer_id: u64,
    /// What of the active buffer the texture does not hold yet.
    pending: PixelRegion,
}

/// A copy out of a buffer's memory the GPU was given.
struct InFlight {
    surface_id: SurfaceId,
    buffer_id: u64,
    done: Arc<AtomicBool>,
}

pub(crate) struct ShmUploads {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    importer: Option<HostMemoryImporter>,
    /// Draws opaque alpha over a texture, its colour untouched.
    opaque_bgra8: wgpu::RenderPipeline,
    opaque_rgba8: wgpu::RenderPipeline,
    surfaces: BTreeMap<SurfaceId, ShmSurface>,
    /// Copies not seen finished, kept after their surface is gone: its memory
    /// may come back with the next buffer of the same surface.
    in_flight: Vec<InFlight>,
    counts: Arc<LiveCounts>,
    import_refusal_reported: bool,
    #[cfg(test)]
    copied_bytes: u64,
    /// Fails the next copy in place, as a device that cannot record it would.
    #[cfg(test)]
    fail_next_copy: bool,
}

impl ShmUploads {
    pub(crate) fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        importer: Option<HostMemoryImporter>,
    ) -> Self {
        Self {
            opaque_bgra8: make_opaque_pipeline(&device, wgpu::TextureFormat::Bgra8Unorm),
            opaque_rgba8: make_opaque_pipeline(&device, wgpu::TextureFormat::Rgba8Unorm),
            device,
            queue,
            importer,
            surfaces: BTreeMap::new(),
            in_flight: Vec::new(),
            counts: Arc::new(LiveCounts::default()),
            import_refusal_reported: false,
            #[cfg(test)]
            copied_bytes: 0,
            #[cfg(test)]
            fail_next_copy: false,
        }
    }

    /// Registers `buffer_id` in a size-sealed memfd for `surface_id`; missing or mismatched-base
    /// `damage` marks the whole buffer dirty, and an error leaves the surface unchanged.
    pub(crate) fn register(
        &mut self,
        renderer: &mut SceneRenderer,
        surface_id: SurfaceId,
        buffer_id: u64,
        buffer: ShmBuffer,
        damage: Option<&ClientBufferDamage>,
        fd: OwnedFd,
    ) -> Result<()> {
        let stat = rustix::fs::fstat(&fd).context("fstat MemfdShm client buffer")?;
        let id = (stat.st_dev, stat.st_ino);
        let known = self
            .surfaces
            .get(&surface_id)
            .filter(|surface| surface.buffer.len == buffer.len)
            .and_then(|surface| surface.backings.iter().position(|b| b.id == id));
        let mapped = match known {
            Some(_) => None,
            None => Some(self.map(id, fd, buffer.len)?),
        };
        let reusable = self
            .surfaces
            .get(&surface_id)
            .filter(|surface| fits(&surface.texture, buffer))
            .map(|surface| (Arc::clone(&surface.texture), Arc::clone(&surface.view)));
        let (texture, view) = match reusable {
            Some(reusable) => reusable,
            None => {
                let texture = Arc::new(self.create_texture(buffer)?);
                let view = Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
                (texture, view)
            }
        };

        let mut pending = PixelRegion::full(buffer.width, buffer.height);
        let mut backings = match self.surfaces.remove(&surface_id) {
            Some(surface) if surface.buffer == buffer => {
                // The texture is the same, and behind by what it missed before
                // and what is new.
                if let Some(damage) =
                    damage.filter(|damage| damage.base_buffer_id == surface.buffer_id)
                {
                    pending = surface.pending;
                    damage.rects.iter().for_each(|&rect| pending.add(rect));
                }
                surface.backings
            }
            Some(mut surface) => {
                // Another size, stride or format: nothing of the old one is
                // kept but memory handed over again in this same message.
                surface
                    .backings
                    .retain(|backing| mapped.is_none() && backing.id == id);
                surface.backings
            }
            None => Vec::new(),
        };
        // The active buffer's memory comes last.
        match mapped {
            Some(backing) => backings.push(backing),
            None => backings.sort_by_key(|backing| backing.id == id),
        }
        while backings.len() > MAX_SHM_UPLOAD_SLOTS {
            backings.remove(0);
        }
        renderer.register_external_gpu_texture(
            surface_id,
            Arc::clone(&texture),
            Arc::clone(&view),
            buffer.width,
            buffer.height,
            false,
            if buffer.layout.opaque {
                SurfaceAlpha::Opaque
            } else {
                // A Wayland buffer is premultiplied unless its colour
                // description says otherwise (`apply_source_alpha`).
                SurfaceAlpha::Premultiplied
            },
        );
        self.surfaces.insert(
            surface_id,
            ShmSurface {
                buffer,
                texture,
                view,
                backings,
                buffer_id,
                pending,
            },
        );
        Ok(())
    }

    /// Samples `surface_id` the way up `y_inverted` says; its pixels stay.
    /// Answers whether the surface is one of these.
    pub(crate) fn set_orientation(
        &self,
        renderer: &mut SceneRenderer,
        surface_id: SurfaceId,
        y_inverted: bool,
    ) -> bool {
        let Some(surface) = self.surfaces.get(&surface_id) else {
            return false;
        };
        let alpha = if surface.buffer.layout.opaque {
            SurfaceAlpha::Opaque
        } else {
            renderer
                .external_surface_alpha(surface_id)
                .unwrap_or(SurfaceAlpha::Premultiplied)
        };
        renderer.register_external_gpu_texture(
            surface_id,
            Arc::clone(&surface.texture),
            Arc::clone(&surface.view),
            surface.buffer.width,
            surface.buffer.height,
            y_inverted,
            alpha,
        );
        true
    }

    pub(crate) fn forget(&mut self, surface_id: SurfaceId) {
        self.surfaces.remove(&surface_id);
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.surfaces
            .values()
            .any(|surface| !surface.pending.is_empty())
    }

    /// Copies the pending pixels of every surface `shown` picks into its
    /// texture, ahead of the frame about to draw it. They stay pending until
    /// they were. Answers whether any texture got new pixels.
    pub(crate) fn flush(&mut self, shown: impl Fn(SurfaceId) -> bool) -> bool {
        let mut copied: Vec<(SurfaceId, u64)> = Vec::new();
        let mut copies: Vec<HostCopy<'_>> = Vec::new();
        let mut staged: Vec<SurfaceId> = Vec::new();
        for (&surface_id, surface) in &self.surfaces {
            if surface.pending.is_empty() || !shown(surface_id) {
                continue;
            }
            let import = surface
                .backings
                .last()
                .and_then(|backing| backing.import.as_ref());
            match import {
                Some(import) if surface.buffer.stride.is_multiple_of(4) => {
                    copied.push((surface_id, surface.buffer_id));
                    copies.push(HostCopy {
                        buffer: import,
                        texture: &surface.texture,
                        stride: surface.buffer.stride,
                        rects: surface.pending.rects(),
                    });
                }
                _ => staged.push(surface_id),
            }
        }
        if copied.is_empty() && staged.is_empty() {
            return false;
        }

        let mut commands: Vec<wgpu::CommandBuffer> = Vec::new();
        if let Some(importer) = self.importer.as_ref().filter(|_| !copies.is_empty()) {
            #[cfg(test)]
            let recorded = if std::mem::take(&mut self.fail_next_copy) {
                Err(anyhow::anyhow!("a test fails this copy"))
            } else {
                importer.record_copies(&copies)
            };
            #[cfg(not(test))]
            let recorded = importer.record_copies(&copies);
            match recorded {
                Ok(recorded) => commands.extend(recorded),
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "could not copy client pixels in place; staging them"
                    );
                    staged.extend(copied.drain(..).map(|(surface_id, _)| surface_id));
                }
            }
        }
        for surface_id in &staged {
            if let Some(surface) = self.surfaces.get(surface_id) {
                stage(&self.queue, surface);
            }
        }
        let opaque: Vec<&ShmSurface> = copied
            .iter()
            .map(|(surface_id, _)| surface_id)
            .chain(&staged)
            .filter_map(|surface_id| self.surfaces.get(surface_id))
            .filter(|surface| surface.buffer.layout.opaque)
            .collect();
        if !opaque.is_empty() {
            commands.push(self.record_opaque(&opaque));
        }
        if !commands.is_empty() {
            self.queue.submit(commands);
        }
        if !copied.is_empty() {
            let done = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&done);
            self.queue
                .on_submitted_work_done(move || flag.store(true, Ordering::Release));
            self.in_flight
                .extend(copied.iter().map(|&(surface_id, buffer_id)| InFlight {
                    surface_id,
                    buffer_id,
                    done: Arc::clone(&done),
                }));
        }
        for surface_id in copied
            .iter()
            .map(|(surface_id, _)| surface_id)
            .chain(&staged)
        {
            if let Some(surface) = self.surfaces.get_mut(surface_id) {
                #[cfg(test)]
                {
                    self.copied_bytes += surface
                        .pending
                        .rects()
                        .iter()
                        .map(|rect| rect.area() * 4)
                        .sum::<u64>();
                }
                surface.pending.clear();
            }
        }
        true
    }

    /// The buffers of `surface_id` whose memory the GPU may still read.
    pub(crate) fn reading(&mut self, surface_id: SurfaceId) -> Vec<u64> {
        if self.in_flight.is_empty() {
            return Vec::new();
        }
        let _ = self.device.poll(wgpu::PollType::Poll);
        self.in_flight
            .retain(|copy| !copy.done.load(Ordering::Acquire));
        let mut reading: Vec<u64> = self
            .in_flight
            .iter()
            .filter(|copy| copy.surface_id == surface_id)
            .map(|copy| copy.buffer_id)
            .collect();
        reading.sort_unstable();
        reading.dedup();
        reading
    }

    fn map(&mut self, id: (u64, u64), fd: OwnedFd, len: usize) -> Result<Backing> {
        let memfd = SealedMemfd::map_fd(fd, len).context("map MemfdShm client buffer")?;
        // The mapping is read, and by the GPU, long after this message; a
        // file that could still shrink would leave it over unbacked pages.
        ensure!(
            memfd.is_size_sealed(),
            "MemfdShm client buffer must be sealed against shrinking and growing"
        );
        let mapping = Arc::new(Mapping::new(memfd, &self.counts));
        let import = self.importer.as_ref().and_then(|importer| {
            match importer.import(Arc::new(ImportedMapping::new(&mapping))) {
                Ok(buffer) => Some(buffer),
                Err(error) => {
                    // Said once: the next memfd is refused the same way.
                    if !std::mem::replace(&mut self.import_refusal_reported, true) {
                        tracing::info!(
                            error = %format!("{error:#}"),
                            "the GPU cannot read client pixels in place; staging them"
                        );
                    }
                    None
                }
            }
        });
        Ok(Backing {
            id,
            mapping,
            import,
        })
    }

    /// A texture for `buffer`; a device out of memory refuses this buffer and
    /// nothing else. Its contents are undefined until the
    /// first flush, which comes before anything draws it.
    fn create_texture(&self, buffer: ShmBuffer) -> Result<wgpu::Texture> {
        let label = Some("seeddesk-renderer client pixels");
        let format = buffer.layout.texture_format();
        let size = wgpu::Extent3d {
            width: buffer.width,
            height: buffer.height,
            depth_or_array_layers: 1,
        };
        // Created below `wgpu`, which would otherwise clear a texture it has
        // not itself seen written when it is first drawn: after the copy.
        // SAFETY: the device is the Vulkan device of this renderer, and the
        // descriptors describe one and the same texture.
        unsafe {
            let hal_texture = self
                .device
                .as_hal::<wgpu_hal::api::Vulkan>()
                .context("the shared device is no Vulkan device")?
                .create_texture(&wgpu_hal::TextureDescriptor {
                    label,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::wgt::TextureUses::RESOURCE
                        | wgpu::wgt::TextureUses::COPY_DST
                        | wgpu::wgt::TextureUses::COPY_SRC
                        | wgpu::wgt::TextureUses::COLOR_TARGET,
                    memory_flags: wgpu_hal::MemoryFlags::empty(),
                    view_formats: Vec::new(),
                })
                .context("create a client pixel texture")?;
            Ok(self
                .device
                .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                    hal_texture,
                    &wgpu::TextureDescriptor {
                        label,
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING
                            | wgpu::TextureUsages::COPY_DST
                            | wgpu::TextureUsages::COPY_SRC
                            | wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    },
                    wgpu::wgt::TextureUses::UNINITIALIZED,
                ))
        }
    }

    /// Fills the alpha of `surfaces`, whose fourth byte is padding, where they
    /// are pending. `wgpu` has no view that reads alpha as one, and every way a
    /// surface is drawn reads the texture, so it is set there, once per copy.
    fn record_opaque(&self, surfaces: &[&ShmSurface]) -> wgpu::CommandBuffer {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("seeddesk-renderer opaque client pixels"),
            });
        for surface in surfaces {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("seeddesk-renderer opaque client pixels"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(if surface.buffer.layout.red_third {
                &self.opaque_bgra8
            } else {
                &self.opaque_rgba8
            });
            for rect in surface.pending.rects() {
                pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
                pass.draw(0..3, 0..1);
            }
        }
        encoder.finish()
    }

    /// `(mappings, imported buffers)` alive now.
    #[cfg(test)]
    pub(crate) fn live(&self) -> (usize, usize) {
        (
            self.counts.mappings.load(Ordering::Relaxed),
            self.counts.imports.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn copied_bytes(&self) -> u64 {
        self.copied_bytes
    }

    #[cfg(test)]
    pub(crate) fn fail_next_copy(&mut self) {
        self.fail_next_copy = true;
    }

    #[cfg(test)]
    pub(crate) fn texture(&self, surface_id: SurfaceId) -> Option<Arc<wgpu::Texture>> {
        self.surfaces
            .get(&surface_id)
            .map(|surface| Arc::clone(&surface.texture))
    }

    #[cfg(test)]
    pub(crate) fn wait_idle(&self) {
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("wait for the GPU");
    }
}

fn fits(texture: &wgpu::Texture, buffer: ShmBuffer) -> bool {
    texture.width() == buffer.width
        && texture.height() == buffer.height
        && texture.format() == buffer.layout.texture_format()
}

/// Copies `surface`'s pending pixels through `wgpu`'s staging memory, which is
/// done reading them when this returns.
fn stage(queue: &wgpu::Queue, surface: &ShmSurface) {
    let Some(backing) = surface.backings.last() else {
        return;
    };
    let buffer = surface.buffer;
    let bytes = backing.mapping.memfd.as_slice();
    for rect in surface.pending.rects() {
        let start = rect.y as usize * buffer.stride as usize + rect.x as usize * 4;
        let Some(pixels) = bytes.get(start..) else {
            continue;
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &surface.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: rect.x,
                    y: rect.y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(buffer.stride),
                rows_per_image: Some(rect.height),
            },
            wgpu::Extent3d {
                width: rect.width,
                height: rect.height,
                depth_or_array_layers: 1,
            },
        );
    }
}

/// A pipeline writing alpha one over the whole target, and nothing else.
fn make_opaque_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("seeddesk-renderer opaque client pixels"),
        source: wgpu::ShaderSource::Wgsl(OPAQUE_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor::default());
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("seeddesk-renderer opaque client pixels"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_opaque"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_opaque"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALPHA,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

const OPAQUE_WGSL: &str = r"
@vertex
fn vs_opaque(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_opaque() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
";

#[cfg(test)]
mod tests {
    use ash::vk;
    use seeddesk_core::pixel_region::PixelRect;
    use seeddesk_render::SceneRendererConfig;

    use super::*;

    const BUFFER: ShmBuffer = ShmBuffer {
        width: 8,
        height: 4,
        stride: 32,
        len: 128,
        layout: ShmLayout {
            red_third: true,
            opaque: true,
        },
    };

    fn memfd() -> SealedMemfd {
        SealedMemfd::create("client-buffer", BUFFER.len, true).unwrap()
    }

    /// What holds the GPU back: a timeline semaphore submissions wait for.
    /// It opens when the test ends, however it ends, so that the device can
    /// be taken down.
    struct Gate {
        device: Arc<wgpu::Device>,
        raw_device: ash::Device,
        semaphore: vk::Semaphore,
        open: bool,
    }

    impl Gate {
        fn new(device: &Arc<wgpu::Device>) -> Self {
            let mut timeline = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            // SAFETY: the raw device is the wgpu device's own, which lives as
            // long as the gate.
            unsafe {
                let raw_device = device
                    .as_hal::<wgpu_hal::api::Vulkan>()
                    .unwrap()
                    .raw_device()
                    .clone();
                let semaphore = raw_device
                    .create_semaphore(
                        &vk::SemaphoreCreateInfo::default().push_next(&mut timeline),
                        None,
                    )
                    .unwrap();
                Self {
                    device: Arc::clone(device),
                    raw_device,
                    semaphore,
                    open: false,
                }
            }
        }

        fn open(&mut self) {
            if std::mem::replace(&mut self.open, true) {
                return;
            }
            let signal = vk::SemaphoreSignalInfo::default()
                .semaphore(self.semaphore)
                .value(1);
            // SAFETY: the semaphore is a timeline semaphore still at zero.
            unsafe { self.raw_device.signal_semaphore(&signal).unwrap() };
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            self.open();
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            // SAFETY: the GPU is done with every submission that waited.
            unsafe { self.raw_device.destroy_semaphore(self.semaphore, None) };
        }
    }

    /// Unfinished GPU copies stay reported and keep their mappings/imports alive past surface
    /// removal until done; a test-signaled semaphore holds the GPU back so nothing races.
    #[test]
    fn copies_a_lagging_gpu_has_not_finished_are_reported_and_kept() {
        let (device, queue, importer) = crate::host_memory::open_importing_device_for_tests();
        let mut renderer = SceneRenderer::with_shared_vulkan(
            Arc::clone(&device),
            Arc::clone(&queue),
            SceneRendererConfig::default(),
        )
        .unwrap();
        let mut uploads = ShmUploads::new(Arc::clone(&device), Arc::clone(&queue), Some(importer));
        let surface = SurfaceId(7);
        let other = SurfaceId(8);

        let mut gate = Gate::new(&device);
        // SAFETY: the queue is the Vulkan queue of this device.
        unsafe {
            queue
                .as_hal::<wgpu_hal::api::Vulkan>()
                .unwrap()
                .add_wait_semaphore(
                    gate.semaphore,
                    Some(1),
                    vk::PipelineStageFlags::ALL_COMMANDS,
                );
        }

        // One held submission copies two surfaces' first buffers. Software
        // Vulkan takes no second one while the first waits.
        let memfds: Vec<SealedMemfd> = (0..5).map(|_| memfd()).collect();
        let mut register = |uploads: &mut ShmUploads, surface, buffer_id, memfd: usize| {
            let fd = memfds[memfd].try_clone_fd().unwrap();
            uploads
                .register(&mut renderer, surface, buffer_id, BUFFER, None, fd)
                .unwrap();
        };
        register(&mut uploads, surface, 1, 0);
        register(&mut uploads, other, 100, 1);
        // Nothing reads a buffer no frame has drawn, and a frame that shows
        // neither surface copies neither.
        uploads.flush(|_| false);
        assert!(uploads.has_pending());
        assert_eq!(uploads.reading(surface), [0u64; 0]);
        uploads.flush(|_| true);
        assert!(!uploads.has_pending());

        // The surface commits on while the GPU has not finished its first
        // copy: every answer names that buffer, and no buffer a frame never
        // drew, also once its memfd made room for newer ones.
        for (buffer_id, memfd) in [(2, 2), (3, 3), (4, 4), (5, 2), (6, 3)] {
            register(&mut uploads, surface, buffer_id, memfd);
            assert_eq!(uploads.reading(surface), [1]);
            assert_eq!(uploads.reading(other), [100]);
        }
        // Both held copies keep their memory beside the surface's three memfds.
        assert_eq!(uploads.live(), (5, 5));

        // With the surfaces gone only what the GPU reads is left, and it is
        // still named to a next buffer of the same surface.
        uploads.forget(surface);
        uploads.forget(other);
        assert_eq!(uploads.live(), (2, 2));
        register(&mut uploads, surface, 7, 4);
        assert_eq!(uploads.reading(surface), [1]);
        uploads.forget(surface);
        renderer.unregister_external_surface(surface);
        renderer.unregister_external_surface(other);

        gate.open();
        uploads.wait_idle();
        assert_eq!(uploads.reading(surface), [0u64; 0]);
        assert_eq!(uploads.reading(other), [0u64; 0]);
        assert_eq!(uploads.live(), (0, 0));
    }

    #[test]
    fn a_texture_fits_only_its_own_size_and_byte_order() {
        let (device, queue, importer) = crate::host_memory::open_importing_device_for_tests();
        let uploads = ShmUploads::new(device, queue, Some(importer));
        let texture = uploads.create_texture(BUFFER).unwrap();
        assert!(fits(&texture, BUFFER));
        let layout = |red_third, opaque| ShmBuffer {
            layout: ShmLayout { red_third, opaque },
            ..BUFFER
        };
        assert!(fits(&texture, layout(true, false)));
        assert!(!fits(&texture, layout(false, true)));
        assert!(!fits(&texture, ShmBuffer { width: 7, ..BUFFER }));
        assert!(!fits(
            &texture,
            ShmBuffer {
                height: 5,
                ..BUFFER
            }
        ));
    }

    #[test]
    fn a_memfd_that_can_shrink_is_refused() {
        let (device, queue, importer) = crate::host_memory::open_importing_device_for_tests();
        let mut renderer = SceneRenderer::with_shared_vulkan(
            Arc::clone(&device),
            Arc::clone(&queue),
            SceneRendererConfig::default(),
        )
        .unwrap();
        let mut uploads = ShmUploads::new(device, queue, Some(importer));
        let unsealed = SealedMemfd::create("unsealed", BUFFER.len, false).unwrap();
        assert!(uploads
            .register(
                &mut renderer,
                SurfaceId(7),
                1,
                BUFFER,
                None,
                unsealed.try_clone_fd().unwrap(),
            )
            .is_err());
        assert_eq!(uploads.live(), (0, 0));
        assert!(uploads.texture(SurfaceId(7)).is_none());
    }

    fn read_texture(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
    ) -> Vec<u8> {
        let size = texture.size();
        let row = size.width * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(padded * size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(size.height),
                },
            },
            size,
        );
        queue.submit([encoder.finish()]);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, |mapped| mapped.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = buffer.slice(..).get_mapped_range().unwrap();
        mapped
            .chunks(padded as usize)
            .flat_map(|chunk| chunk[..row as usize].to_vec())
            .collect()
    }

    /// One surface committed to as the broker commits to it: what a client
    /// draws, copied into memfds nothing reads, registered with its damage.
    struct Client {
        buffer: ShmBuffer,
        pixels: Vec<u8>,
        slots: Vec<(SealedMemfd, Option<u64>)>,
        newest: u64,
    }

    impl Client {
        const SURFACE: SurfaceId = SurfaceId(7);

        fn new(buffer: ShmBuffer) -> Self {
            Self {
                pixels: vec![0x11; buffer.len],
                buffer,
                slots: Vec::new(),
                newest: 0,
            }
        }

        fn draw(&mut self, rect: PixelRect, value: u8) {
            for y in rect.y..rect.y + rect.height {
                let start = (y * self.buffer.stride + rect.x * 4) as usize;
                self.pixels[start..start + rect.width as usize * 4].fill(value);
            }
        }

        /// Puts the pixels in a free memfd other than the first `busy` ones,
        /// and registers that with `damage` counted from the newest commit.
        fn commit(
            &mut self,
            uploads: &mut ShmUploads,
            renderer: &mut SceneRenderer,
            damage: Option<&[PixelRect]>,
            busy: usize,
        ) {
            let damage = damage.map(|rects| ClientBufferDamage {
                base_buffer_id: self.newest,
                rects: rects.to_vec(),
            });
            let free = self
                .slots
                .iter()
                .skip(busy)
                .position(|(_, held)| held.is_none());
            let index = match free {
                Some(index) => busy + index,
                None => {
                    if self.slots.len() == MAX_SHM_UPLOAD_SLOTS {
                        self.slots.remove(0);
                    }
                    let memfd = SealedMemfd::create("client", self.buffer.len, true).unwrap();
                    self.slots.push((memfd, None));
                    self.slots.len() - 1
                }
            };
            self.newest += 1;
            let (memfd, held) = &mut self.slots[index];
            memfd.as_mut_slice().copy_from_slice(&self.pixels);
            *held = Some(self.newest);
            let fd = memfd.try_clone_fd().unwrap();
            uploads
                .register(
                    renderer,
                    Self::SURFACE,
                    self.newest,
                    self.buffer,
                    damage.as_ref(),
                    fd,
                )
                .unwrap();
            let reading = uploads.reading(Self::SURFACE);
            for (_, held) in &mut self.slots {
                *held = held.filter(|id| *id == self.newest || reading.contains(id));
            }
        }

        fn expected(&self) -> Vec<u8> {
            let mut bytes: Vec<u8> = self
                .pixels
                .chunks(self.buffer.stride as usize)
                .flat_map(|row| row[..self.buffer.width as usize * 4].to_vec())
                .collect();
            if self.buffer.layout.opaque {
                bytes
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|pixel| pixel[3] = 255);
            }
            bytes
        }
    }

    fn shm_buffer(width: u32, height: u32, stride: u32, opaque: bool) -> ShmBuffer {
        ShmBuffer {
            width,
            height,
            stride,
            len: (stride * height) as usize,
            layout: ShmLayout {
                red_third: true,
                opaque,
            },
        }
    }

    struct Rig {
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        renderer: SceneRenderer,
        importer: HostMemoryImporter,
        uploads: ShmUploads,
    }

    impl Rig {
        fn new(imports: bool) -> Self {
            let (device, queue, importer) = crate::host_memory::open_importing_device_for_tests();
            let renderer = SceneRenderer::with_shared_vulkan(
                Arc::clone(&device),
                Arc::clone(&queue),
                SceneRendererConfig::default(),
            )
            .unwrap();
            let uploads = ShmUploads::new(
                Arc::clone(&device),
                Arc::clone(&queue),
                imports.then(|| importer.clone()),
            );
            Self {
                device,
                queue,
                renderer,
                importer,
                uploads,
            }
        }

        /// Another daemon's uploads, which holds nothing yet.
        fn restart(&mut self, imports: bool) {
            self.uploads = ShmUploads::new(
                Arc::clone(&self.device),
                Arc::clone(&self.queue),
                imports.then(|| self.importer.clone()),
            );
        }

        fn texture(&self) -> Vec<u8> {
            let texture = self.uploads.texture(Client::SURFACE).unwrap();
            read_texture(&self.device, &self.queue, &texture)
        }
    }

    /// What two commits changed reaches the texture although no frame drew the
    /// first one and the two came in different memfds. The texture stays the
    /// surface's and only the changed bytes are copied.
    #[test]
    fn changes_of_commits_no_frame_drew_are_all_copied() {
        for (imports, opaque) in [(true, false), (true, true), (false, false), (false, true)] {
            let mut rig = Rig::new(imports);
            let mut client = Client::new(shm_buffer(64, 32, 64 * 4, opaque));
            client.commit(&mut rig.uploads, &mut rig.renderer, None, 0);
            rig.uploads.flush(|_| true);
            assert_eq!(rig.uploads.copied_bytes(), 64 * 32 * 4);
            assert_eq!(rig.texture(), client.expected());
            let texture = rig.uploads.texture(Client::SURFACE).unwrap();

            let first = PixelRect::new(1, 2, 5, 3);
            let second = PixelRect::new(50, 20, 4, 6);
            client.draw(first, 0x80);
            client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[first]), 0);
            client.draw(second, 0x90);
            client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[second]), 0);
            assert!(rig.uploads.has_pending());
            rig.uploads.flush(|_| true);
            assert!(!rig.uploads.has_pending());
            assert_eq!(rig.texture(), client.expected());
            assert_eq!(
                rig.uploads.copied_bytes(),
                (64 * 32 + first.area() + second.area()) * 4
            );
            assert!(Arc::ptr_eq(
                &texture,
                &rig.uploads.texture(Client::SURFACE).unwrap()
            ));
        }
    }

    /// Damage counted from a buffer the daemon does not hold says nothing of
    /// the texture: a daemon that missed one, or never held any, copies all.
    #[test]
    fn damage_counted_from_another_buffer_is_everything() {
        let mut rig = Rig::new(true);
        let mut client = Client::new(shm_buffer(16, 16, 64, true));
        client.commit(&mut rig.uploads, &mut rig.renderer, None, 0);
        rig.uploads.flush(|_| true);

        // A commit this daemon was never given.
        client.draw(PixelRect::new(0, 0, 4, 4), 0x40);
        client.newest += 1;
        let rect = PixelRect::new(8, 8, 2, 2);
        client.draw(rect, 0x50);
        client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[rect]), 0);
        rig.uploads.flush(|_| true);
        assert_eq!(rig.texture(), client.expected());

        rig.restart(true);
        client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[rect]), 0);
        client.draw(rect, 0x60);
        client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[rect]), 0);
        rig.uploads.flush(|_| true);
        assert_eq!(rig.texture(), client.expected());
        assert_eq!(rig.uploads.copied_bytes(), 16 * 16 * 4);

        // Damage reaching past the buffer is copied up to its edges.
        client.draw(PixelRect::new(10, 10, 6, 6), 0x70);
        let past = PixelRect::new(10, 10, u32::MAX, u32::MAX);
        client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[past]), 0);
        rig.uploads.flush(|_| true);
        assert_eq!(rig.texture(), client.expected());

        // Another layout of the same size is another picture.
        client.buffer.layout.opaque = false;
        client.draw(PixelRect::new(0, 0, 16, 16), 0x33);
        client.commit(&mut rig.uploads, &mut rig.renderer, Some(&[rect]), 0);
        rig.uploads.flush(|_| true);
        assert_eq!(rig.texture(), client.expected());
    }

    /// Randomized run mixing un-drawn/hidden commits, failed in-place copies, GPU lag, and daemon
    /// restarts; verifies the texture always matches a full upload.
    #[test]
    fn any_run_of_commits_ends_at_the_pixels_of_a_whole_upload() {
        const SIZE: [u32; 2] = [40, 24];
        for imports in [true, false] {
            let mut rig = Rig::new(imports);
            // Packed, whole pixels apart, and starting within a pixel.
            for (seed, (pad, opaque)) in [(0, false), (0, true), (8, true), (6, false), (6, true)]
                .into_iter()
                .enumerate()
            {
                rig.restart(imports);
                let mut state = seed as u32 + 1;
                let mut random = |below: u32| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 8) % below
                };
                let stride = SIZE[0] * 4 + pad;
                let mut client = Client::new(shm_buffer(SIZE[0], SIZE[1], stride, opaque));
                client.commit(&mut rig.uploads, &mut rig.renderer, None, 0);
                for step in 0..120u32 {
                    let mut damage = Vec::new();
                    for _ in 0..1 + random(3) {
                        let (x, y) = (random(SIZE[0]), random(SIZE[1]));
                        let rect = PixelRect::new(
                            x,
                            y,
                            (1 + random(9)).min(SIZE[0] - x),
                            (1 + random(9)).min(SIZE[1] - y),
                        );
                        client.draw(rect, random(256) as u8);
                        damage.push(rect);
                    }
                    let whole = random(20) == 0;
                    if random(30) == 0 {
                        rig.restart(imports);
                    }
                    client.commit(
                        &mut rig.uploads,
                        &mut rig.renderer,
                        (!whole).then_some(&damage[..]),
                        random(3) as usize,
                    );
                    if random(10) == 0 {
                        rig.uploads.fail_next_copy();
                    }
                    match random(4) {
                        0 => {}
                        1 => assert!(!rig.uploads.flush(|_| false)),
                        _ => {
                            assert!(rig.uploads.flush(|_| true));
                            assert!(!rig.uploads.has_pending());
                            assert!(
                                rig.texture() == client.expected(),
                                "step {step}, imports {imports}, pad {pad}, opaque {opaque}"
                            );
                        }
                    }
                }
                rig.uploads.flush(|_| true);
                assert!(rig.texture() == client.expected());
                assert!(
                    rig.uploads.copied_bytes() < 120 * u64::from(SIZE[0] * SIZE[1] * 4) / 2,
                    "most commits were copied whole"
                );
                rig.uploads.forget(Client::SURFACE);
                rig.renderer.unregister_external_surface(Client::SURFACE);
            }
        }
    }
}
