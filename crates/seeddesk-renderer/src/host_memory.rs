//! Zero-copy client pixel import via VK_EXT_external_memory_host: once wgpu finishes all reading
//! submissions, freeing the wgpu::Buffer destroys the Vulkan buffer, frees the imported memory, and
//! drops the backing mapping in that exact order.

use std::ffi::CStr;
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use ash::vk;
use seeddesk_core::pixel_region::PixelRect;
use wgpu_hal::vulkan as vk_hal;

pub const HOST_MEMORY_EXTENSION: &CStr = vk::EXT_EXTERNAL_MEMORY_HOST_NAME;

const HANDLE_TYPE: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT;

/// Memory the importer may hand to the GPU: it stays mapped, readable and
/// writable, at one address and of one length for as long as the value lives.
pub trait HostMemory: Send + Sync + 'static {
    /// The first byte, at the start of a page.
    fn as_ptr(&self) -> *const u8;
    /// How many bytes are mapped; the rest of the last page is mapped too.
    fn byte_len(&self) -> usize;
}

#[derive(Clone)]
pub struct HostMemoryImporter {
    device: Arc<wgpu::Device>,
    raw_device: ash::Device,
    host_fns: ash::ext::external_memory_host::Device,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    /// `minImportedHostPointerAlignment`: imported addresses and sizes are
    /// multiples of it.
    alignment: usize,
    page_size: usize,
}

impl HostMemoryImporter {
    /// The importer of `device`, or `None` when its driver cannot import host
    /// memory into a buffer copied from.
    ///
    /// # Safety
    ///
    /// `raw_device` is the Vulkan device behind `device`, opened on
    /// `physical_device` of `raw_instance` with [`HOST_MEMORY_EXTENSION`]
    /// enabled.
    #[must_use]
    pub unsafe fn new(
        device: Arc<wgpu::Device>,
        raw_instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        raw_device: ash::Device,
    ) -> Option<Self> {
        let mut host_properties = vk::PhysicalDeviceExternalMemoryHostPropertiesEXT::default();
        let mut properties =
            vk::PhysicalDeviceProperties2::default().push_next(&mut host_properties);
        // SAFETY: `physical_device` belongs to `raw_instance` and supports
        // the extension, as the caller promises.
        unsafe {
            raw_instance.get_physical_device_properties2(physical_device, &mut properties);
        }
        let alignment =
            usize::try_from(host_properties.min_imported_host_pointer_alignment).ok()?;

        let buffer_info = vk::PhysicalDeviceExternalBufferInfo::default()
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .handle_type(HANDLE_TYPE);
        let mut buffer_properties = vk::ExternalBufferProperties::default();
        // SAFETY: as above; the query is core in Vulkan 1.1, which the
        // extension requires.
        let memory_properties = unsafe {
            raw_instance.get_physical_device_external_buffer_properties(
                physical_device,
                &buffer_info,
                &mut buffer_properties,
            );
            raw_instance.get_physical_device_memory_properties(physical_device)
        };
        let importable = buffer_properties
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE);
        // SAFETY: `sysconf` only reads a constant of the running system.
        let page_size = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        if !importable || !alignment.is_power_of_two() || !page_size.is_power_of_two() {
            return None;
        }
        Some(Self {
            host_fns: ash::ext::external_memory_host::Device::new(raw_instance, &raw_device),
            device,
            raw_device,
            memory_properties,
            alignment,
            page_size,
        })
    }

    /// Wraps `memory` as a buffer the GPU copies from, without copying it.
    /// The buffer holds `memory` until the GPU is done with it.
    pub fn import<M: HostMemory>(&self, memory: Arc<M>) -> Result<wgpu::Buffer> {
        let pointer = memory.as_ptr();
        let size = import_size(
            pointer as usize,
            memory.byte_len(),
            self.alignment,
            self.page_size,
        )?;

        let mut pointer_properties = vk::MemoryHostPointerPropertiesEXT::default();
        // SAFETY: `pointer` is the aligned start of live mapped memory, and
        // the device was opened with the extension.
        unsafe {
            (self.host_fns.fp().get_memory_host_pointer_properties_ext)(
                self.raw_device.handle(),
                HANDLE_TYPE,
                pointer.cast(),
                &mut pointer_properties,
            )
        }
        .result()
        .context("vkGetMemoryHostPointerPropertiesEXT")?;

        let mut external_info =
            vk::ExternalMemoryBufferCreateInfo::default().handle_types(HANDLE_TYPE);
        let buffer_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external_info);
        // SAFETY: `buffer_info` and its chained struct outlive the call.
        let raw_buffer = unsafe { self.raw_device.create_buffer(&buffer_info, None) }
            .context("vkCreateBuffer for host memory")?;
        let raw_memory = match self.bind_host_memory(raw_buffer, size, pointer, &pointer_properties)
        {
            Ok(raw_memory) => raw_memory,
            Err(error) => {
                // SAFETY: the buffer was created above and nothing uses it.
                unsafe { self.raw_device.destroy_buffer(raw_buffer, None) };
                return Err(error);
            }
        };

        let raw_device = self.raw_device.clone();
        let release: wgpu_hal::DropCallback = Box::new(move || {
            // SAFETY: `wgpu` drops the buffer once no submission uses it, with
            // its device still alive, and leaves both handles to this callback.
            unsafe {
                raw_device.destroy_buffer(raw_buffer, None);
                raw_device.free_memory(raw_memory, None);
            }
            // Only now may the mapping go.
            drop(memory);
        });
        // SAFETY: the buffer belongs to this device, has the descriptor's
        // size and usage, is bound to initialized memory, and is destroyed by
        // nobody but the callback.
        Ok(unsafe {
            let hal_buffer = vk_hal::Buffer::from_raw_externally_owned(raw_buffer, release);
            self.device.create_buffer_from_hal::<wgpu_hal::api::Vulkan>(
                hal_buffer,
                &wgpu::BufferDescriptor {
                    label: Some("seeddesk-renderer client pixels"),
                    size,
                    usage: wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            )
        })
    }

    fn bind_host_memory(
        &self,
        raw_buffer: vk::Buffer,
        size: u64,
        pointer: *const u8,
        pointer_properties: &vk::MemoryHostPointerPropertiesEXT<'_>,
    ) -> Result<vk::DeviceMemory> {
        // SAFETY: `raw_buffer` is a live buffer of this device.
        let requirements = unsafe { self.raw_device.get_buffer_memory_requirements(raw_buffer) };
        ensure!(
            requirements.size <= size,
            "the buffer needs {} bytes of {size} imported ones",
            requirements.size
        );
        let memory_type = coherent_memory_type(
            &self.memory_properties,
            requirements.memory_type_bits & pointer_properties.memory_type_bits,
        )
        .context("no host-coherent memory type takes this memory")?;
        let mut import_info = vk::ImportMemoryHostPointerInfoEXT::default()
            .handle_type(HANDLE_TYPE)
            .host_pointer(pointer.cast_mut().cast());
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(size)
            .memory_type_index(memory_type)
            .push_next(&mut import_info);
        // SAFETY: `pointer` starts `size` mapped bytes, both multiples of the
        // import alignment, and the memory type is one the driver named.
        let raw_memory = unsafe { self.raw_device.allocate_memory(&allocate_info, None) }
            .context("vkAllocateMemory importing host memory")?;
        // SAFETY: both handles are fresh and the allocation covers the buffer.
        if let Err(error) = unsafe {
            self.raw_device
                .bind_buffer_memory(raw_buffer, raw_memory, 0)
        } {
            // SAFETY: the allocation is bound to nothing.
            unsafe { self.raw_device.free_memory(raw_memory, None) };
            return Err(error).context("vkBindBufferMemory for host memory");
        }
        Ok(raw_memory)
    }

    /// Records [transitions, copies] command buffers to submit in order, copying each HostCopy rect
    /// to the same coordinates in its texture while keeping wgpu aware of the destination texture
    /// layout.
    pub fn record_copies(&self, copies: &[HostCopy<'_>]) -> Result<[wgpu::CommandBuffer; 2]> {
        // Transitions and raw commands may not share one encoder.
        let mut transitions = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("seeddesk-renderer client pixel transitions"),
            });
        transitions.transition_resources(
            copies.iter().map(|copy| wgpu::wgt::BufferTransition {
                buffer: copy.buffer,
                state: wgpu::wgt::BufferUses::COPY_SRC,
            }),
            copies.iter().map(|copy| wgpu::wgt::TextureTransition {
                texture: copy.texture,
                selector: None,
                state: wgpu::wgt::TextureUses::COPY_DST,
            }),
        );

        let mut raw_copies = Vec::with_capacity(copies.len());
        for copy in copies {
            ensure!(
                copy.stride.is_multiple_of(4),
                "rows {} bytes apart start within a pixel",
                copy.stride
            );
            // SAFETY: only the raw handles are read; buffer and texture are
            // kept alive by the transitions submitted before the copy.
            let (buffer, image) = unsafe {
                let buffer = copy
                    .buffer
                    .as_hal::<wgpu_hal::api::Vulkan>()
                    .context("the imported buffer is no Vulkan buffer")?
                    .raw_handle();
                let image = copy
                    .texture
                    .as_hal::<wgpu_hal::api::Vulkan>()
                    .context("the client texture is no Vulkan texture")?
                    .raw_handle();
                (buffer, image)
            };
            let size = copy.texture.size();
            let regions = copy
                .rects
                .iter()
                .map(|rect| {
                    ensure!(
                        u64::from(rect.x) + u64::from(rect.width) <= u64::from(size.width)
                            && u64::from(rect.y) + u64::from(rect.height) <= u64::from(size.height),
                        "{rect:?} reaches past the {}x{} texture",
                        size.width,
                        size.height
                    );
                    Ok(vk::BufferImageCopy::default()
                        .buffer_offset(
                            u64::from(rect.y) * u64::from(copy.stride) + u64::from(rect.x) * 4,
                        )
                        .buffer_row_length(copy.stride / 4)
                        .buffer_image_height(rect.height)
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_offset(vk::Offset3D {
                            x: i32::try_from(rect.x)?,
                            y: i32::try_from(rect.y)?,
                            z: 0,
                        })
                        .image_extent(vk::Extent3D {
                            width: rect.width,
                            height: rect.height,
                            depth: 1,
                        }))
                })
                .collect::<Result<Vec<_>>>()?;
            raw_copies.push((buffer, image, regions));
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("seeddesk-renderer client pixel copies"),
            });
        let raw_device = &self.raw_device;
        // SAFETY: the encoder belongs to this device and is recording; every
        // buffer holds the rows its regions name, which lie inside the image
        // and do not overlap, every image is in the
        // transfer-destination layout the transitions above put it in, and
        // what the broker wrote before its message is visible to commands
        // submitted after it.
        let recorded = unsafe {
            encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(|hal_encoder| {
                let Some(hal_encoder) = hal_encoder else {
                    return false;
                };
                let commands = hal_encoder.raw_handle();
                for (buffer, image, regions) in &raw_copies {
                    raw_device.cmd_copy_buffer_to_image(
                        commands,
                        *buffer,
                        *image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        regions,
                    );
                }
                true
            })
        };
        if !recorded {
            bail!("the copy encoder is no Vulkan encoder");
        }
        Ok([transitions.finish(), encoder.finish()])
    }
}

/// A copy out of an imported buffer, whose rows start `stride` bytes apart,
/// into the texture it is all the pixels of.
pub struct HostCopy<'a> {
    pub buffer: &'a wgpu::Buffer,
    pub texture: &'a wgpu::Texture,
    pub stride: u32,
    /// What to copy: rectangles inside the texture that do not overlap.
    pub rects: &'a [PixelRect],
}

/// How many bytes to import for `len` mapped bytes at `address`: the length
/// rounded up to `alignment`, as far as the mapping's last page reaches.
fn import_size(address: usize, len: usize, alignment: usize, page_size: usize) -> Result<u64> {
    ensure!(len > 0, "nothing is mapped");
    ensure!(
        address.is_multiple_of(alignment),
        "the mapping is not aligned to the {alignment} bytes the driver imports at"
    );
    let size = len
        .checked_next_multiple_of(alignment)
        .context("host memory size overflow")?;
    let mapped = len
        .checked_next_multiple_of(page_size)
        .context("host memory size overflow")?;
    ensure!(
        size <= mapped,
        "the driver imports {alignment} bytes at a time, past the end of the mapping"
    );
    u64::try_from(size).context("host memory size overflow")
}

fn coherent_memory_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    let needed = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    (0..properties.memory_type_count).find(|&index| {
        type_bits & (1 << index) != 0
            && properties.memory_types[index as usize]
                .property_flags
                .contains(needed)
    })
}

/// A Vulkan device of this machine with the extension enabled, and its
/// importer. A test that proves the import proves nothing without one, so a
/// machine that cannot open it fails the test instead of passing it by.
#[cfg(test)]
pub(crate) fn open_importing_device_for_tests(
) -> (Arc<wgpu::Device>, Arc<wgpu::Queue>, HostMemoryImporter) {
    let instance = seeddesk_gpu::instance();
    let adapter = seeddesk_gpu::candidates(&instance, true)
        .into_iter()
        .next()
        .expect("a Vulkan adapter (hardware or lavapipe) must be available");
    // SAFETY: the adapter was enumerated from the Vulkan backend, the
    // extension is checked before it is enabled, and nothing wgpu asked for
    // is taken away.
    unsafe {
        let (open_device, raw_instance, physical_device) = {
            let hal_adapter = adapter
                .as_hal::<wgpu_hal::api::Vulkan>()
                .expect("a Vulkan adapter");
            assert!(
                hal_adapter
                    .physical_device_capabilities()
                    .supports_extension(HOST_MEMORY_EXTENSION),
                "{} lacks VK_EXT_external_memory_host",
                adapter.get_info().name
            );
            let open_device = hal_adapter
                .open_with_callback(
                    wgpu::Features::empty(),
                    &wgpu::Limits::default(),
                    &wgpu::MemoryHints::Performance,
                    Some(Box::new(|args| {
                        args.extensions.push(HOST_MEMORY_EXTENSION);
                    })),
                )
                .expect("open a Vulkan device importing host memory");
            (
                open_device,
                hal_adapter.shared_instance().raw_instance().clone(),
                hal_adapter.raw_physical_device(),
            )
        };
        let raw_device = open_device.device.raw_device().clone();
        let (device, queue) = adapter
            .create_device_from_hal::<wgpu_hal::api::Vulkan>(
                open_device,
                &wgpu::DeviceDescriptor {
                    label: Some("seeddesk-renderer host memory test"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::Performance,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(),
                },
            )
            .expect("wrap the Vulkan device");
        let device = Arc::new(device);
        let importer = HostMemoryImporter::new(
            Arc::clone(&device),
            &raw_instance,
            physical_device,
            raw_device,
        )
        .expect("the device imports host memory");
        (device, Arc::new(queue), importer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_is_aligned_and_never_reaches_past_the_mapping() {
        assert_eq!(import_size(0x1000, 4096, 4096, 4096).unwrap(), 4096);
        assert_eq!(import_size(0x1000, 4097, 4096, 4096).unwrap(), 8192);
        assert_eq!(import_size(0x1000, 100, 64, 4096).unwrap(), 128);
        // A pointer the driver's alignment refuses.
        assert!(import_size(0x1000, 65_536, 65_536, 4096).is_err());
        // An alignment reaching past the mapping's last page.
        assert!(import_size(0x10000, 4096, 65_536, 4096).is_err());
        assert_eq!(import_size(0x10000, 65_536, 65_536, 4096).unwrap(), 65_536);
        assert!(import_size(0x1000, 0, 4096, 4096).is_err());
        assert!(import_size(0x1000, usize::MAX, 4096, 4096).is_err());
    }

    #[test]
    fn only_coherent_memory_is_imported() {
        let mut properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 3,
            ..Default::default()
        };
        properties.memory_types[0].property_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        properties.memory_types[1].property_flags = vk::MemoryPropertyFlags::HOST_VISIBLE;
        properties.memory_types[2].property_flags =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        assert_eq!(coherent_memory_type(&properties, 0b111), Some(2));
        assert_eq!(coherent_memory_type(&properties, 0b011), None);
        // Types past the device's count are never read.
        assert_eq!(coherent_memory_type(&properties, 0b1000), None);
    }
}
