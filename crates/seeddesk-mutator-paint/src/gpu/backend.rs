use crate::{
    paint::gpu_scene::{Command, Image, Scene},
    DeviceRect,
};
use anyhow::{bail, Context, Result};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const ATLAS_SIZE: u32 = 2048;
const MAX_CACHE_BYTES: usize = 96 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    rect: [f32; 4],
    clip: [f32; 4],
    color: [f32; 4],
    source: [f32; 4],
    options: [f32; 4],
}
/// One box drawn by its own shape (`gpu_scene::Shape`), for the shape
/// pipeline. Kept apart from [`Instance`] so the glyphs and rectangles that
/// make up nearly every frame keep their smaller instances.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ShapeInstance {
    rect: [f32; 4],
    clip: [f32; 4],
    bounds: [f32; 4],
    corners: [f32; 4],
    fill: [f32; 4],
    fill_to: [f32; 4],
    gradient: [f32; 4],
    options: [f32; 4],
    edge: [f32; 4],
    glow: [f32; 4],
    glow_geometry: [f32; 4],
}

fn coordinates(rect: DeviceRect) -> [f32; 4] {
    [
        rect.left as f32,
        rect.top as f32,
        rect.right as f32,
        rect.bottom as f32,
    ]
}

struct Texture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    binding: wgpu::BindGroup,
}
struct CachedImage {
    // Holding the image prevents an allocator from reusing the pointer key.
    _image: Arc<Image>,
    texture: usize,
    source: [f32; 4],
}
struct Atlas {
    texture: usize,
    x: u32,
    y: u32,
    row: u32,
}

pub struct Core {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    shape_pipeline: wgpu::RenderPipeline,
    present_pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    screen: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    textures: Vec<Texture>,
    images: HashMap<usize, CachedImage>,
    atlas: Option<Atlas>,
    cache_bytes: usize,
    target: Option<Texture>,
    width: u32,
    height: u32,
    present_srgb: bool,
}

impl Core {
    pub fn new(
        adapter: &wgpu::Adapter,
        present_format: wgpu::TextureFormat,
        failed: Arc<AtomicBool>,
    ) -> Result<Self> {
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("Mutator canvas"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            }))?;
        let errors = failed.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            errors.store(true, Ordering::Release);
            eprintln!("mutator_renderer_error error={error}");
        }));
        device.set_device_lost_callback(move |reason, _| {
            failed.store(true, Ordering::Release);
            eprintln!("mutator_renderer_device_lost reason={reason:?}");
        });
        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Mutator dimensions"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Mutator images"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Mutator dimensions"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let screen = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &screen_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&screen_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Mutator canvas"),
            source: wgpu::ShaderSource::Wgsl(include_str!("canvas.wgsl").into()),
        });
        let pipeline = make_pipeline(&device, &layout, &shader, FORMAT);
        let shape_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&screen_layout)],
            immediate_size: 0,
        });
        let shape_pipeline = make_shape_pipeline(&device, &shape_layout, &shader, FORMAT);
        let present_pipeline = make_pipeline(&device, &layout, &shader, present_format);
        let mut core = Self {
            device,
            queue,
            pipeline,
            shape_pipeline,
            present_pipeline,
            uniform,
            screen,
            texture_layout,
            textures: vec![],
            images: HashMap::new(),
            atlas: None,
            cache_bytes: 0,
            target: None,
            width: 0,
            height: 0,
            present_srgb: present_format.is_srgb(),
        };
        core.clear_cache();
        Ok(core)
    }

    pub fn validate_size(&self, width: u32, height: u32) -> Result<()> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0
            || height == 0
            || width > limit
            || height > limit
            || u64::from(width) * u64::from(height) > 32 * 1024 * 1024
        {
            bail!("the window is too large for this graphics device");
        }
        Ok(())
    }

    fn texture(&self, width: u32, height: u32) -> Texture {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Mutator retained pixels"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let binding = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        Texture {
            texture,
            view,
            binding,
        }
    }

    fn clear_cache(&mut self) {
        self.images.clear();
        self.atlas = None;
        self.textures.clear();
        self.cache_bytes = 4;
        self.textures.push(self.texture(1, 1));
    }

    fn upload(&mut self, image: &Arc<Image>) -> Result<(usize, [f32; 4])> {
        let key = Arc::as_ptr(image) as usize;
        if let Some(cached) = self.images.get(&key) {
            return Ok((cached.texture, cached.source));
        }
        self.validate_size(image.width, image.height)?;
        if image.rgba.len() != image.width as usize * image.height as usize * 4 {
            bail!("invalid canvas image");
        }
        let (index, x, y) = if image.width <= 128 && image.height <= 128 {
            if let Some(atlas) = &mut self.atlas {
                if atlas.x + image.width > ATLAS_SIZE {
                    atlas.x = 0;
                    atlas.y += atlas.row;
                    atlas.row = 0;
                }
                if atlas.y + image.height > ATLAS_SIZE {
                    self.atlas = None;
                }
            }
            if self.atlas.is_none() {
                self.cache_bytes += (ATLAS_SIZE * ATLAS_SIZE * 4) as usize;
                if self.cache_bytes > MAX_CACHE_BYTES {
                    bail!("the graphics image cache is full");
                }
                let index = self.textures.len();
                self.textures.push(self.texture(ATLAS_SIZE, ATLAS_SIZE));
                self.atlas = Some(Atlas {
                    texture: index,
                    x: 0,
                    y: 0,
                    row: 0,
                });
            }
            let atlas = self.atlas.as_mut().expect("created above");
            let place = (atlas.texture, atlas.x, atlas.y);
            atlas.x += image.width;
            atlas.row = atlas.row.max(image.height);
            place
        } else {
            self.cache_bytes += image.rgba.len();
            if self.cache_bytes > MAX_CACHE_BYTES {
                bail!("the graphics image cache is full");
            }
            let index = self.textures.len();
            self.textures.push(self.texture(image.width, image.height));
            (index, 0, 0)
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.textures[index].texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: Some(image.height),
            },
            wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            },
        );
        let source = [x as f32, y as f32, image.width as f32, image.height as f32];
        self.images.insert(
            key,
            CachedImage {
                _image: image.clone(),
                texture: index,
                source,
            },
        );
        Ok((index, source))
    }

    pub fn render(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        surface: Option<&wgpu::TextureView>,
    ) -> Result<wgpu::CommandBuffer> {
        self.validate_size(width, height)?;
        if scene.overflowed {
            bail!("the view exceeds the graphics command budget");
        }
        // Retire the old working set only between frames. Encoders retain
        // their resources until the GPU has finished using them.
        if self.images.len() > 4096 || self.cache_bytes > MAX_CACHE_BYTES / 2 {
            self.clear_cache();
        }
        if self.width != width || self.height != height {
            self.target = Some(self.texture(width, height));
            self.width = width;
            self.height = height;
        }
        self.queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::cast_slice(&[width as f32, height as f32, 0., 0.]),
        );
        let bounds = DeviceRect::new(0, 0, width as i32, height as i32);
        let mut instances = Vec::new();
        let mut shapes = Vec::new();
        let mut batches = Vec::new();
        enum Action {
            Draw {
                first: u32,
                end: u32,
                texture: usize,
            },
            Shapes {
                first: u32,
                end: u32,
            },
            Save(DeviceRect),
            Restore(u8),
        }
        for command in &scene.commands {
            match command {
                Command::Draw(quad) => {
                    if quad.rect.clamped(quad.clip).clamped(bounds).is_empty() {
                        continue;
                    }
                    let (texture, source) = if let Some(image) = &quad.image {
                        self.upload(image)?
                    } else {
                        (0, [0.; 4])
                    };
                    let instance = Instance {
                        rect: coordinates(quad.rect),
                        clip: coordinates(quad.clip.clamped(bounds)),
                        color: quad.color,
                        source,
                        options: [
                            if quad.image.is_some() { 1. } else { 0. },
                            quad.radius,
                            0.,
                            0.,
                        ],
                    };
                    let first = instances.len() as u32;
                    instances.push(instance);
                    if let Some(Action::Draw {
                        end,
                        texture: previous,
                        ..
                    }) = batches.last_mut()
                    {
                        if *previous == texture {
                            *end = first + 1;
                            continue;
                        }
                    }
                    batches.push(Action::Draw {
                        first,
                        end: first + 1,
                        texture,
                    });
                }
                Command::Shape(shape) => {
                    if shape.rect.clamped(shape.clip).clamped(bounds).is_empty() {
                        continue;
                    }
                    let first = shapes.len() as u32;
                    shapes.push(ShapeInstance {
                        rect: coordinates(shape.rect),
                        clip: coordinates(shape.clip.clamped(bounds)),
                        bounds: shape.bounds,
                        corners: shape.corners,
                        fill: shape.fill[0],
                        fill_to: shape.fill[1],
                        gradient: shape.gradient,
                        options: shape.options,
                        edge: shape.edge,
                        glow: shape.glow,
                        glow_geometry: shape.glow_geometry,
                    });
                    if let Some(Action::Shapes { end, .. }) = batches.last_mut() {
                        *end = first + 1;
                        continue;
                    }
                    batches.push(Action::Shapes {
                        first,
                        end: first + 1,
                    });
                }
                Command::Save(rect) => batches.push(Action::Save(rect.clamped(bounds))),
                Command::Restore(alpha) => batches.push(Action::Restore(*alpha)),
            }
        }
        let vertices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Mutator drawing commands"),
                contents: bytemuck::cast_slice(&instances),
                usage: wgpu::BufferUsages::VERTEX,
            });
        // A frame of Original draws no shaped box, and an empty buffer is
        // never bound.
        let shape_vertices = (!shapes.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Mutator shaped boxes"),
                    contents: bytemuck::cast_slice(&shapes),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Mutator frame"),
            });
        let target = self.target.as_ref().context("missing canvas target")?;
        // Start with an opaque background, including empty and clipped views.
        drop(pass(
            &mut encoder,
            &target.view,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
        ));
        let mut saved = Vec::new();
        let mut cursor = 0;
        while cursor < batches.len() {
            match batches[cursor] {
                Action::Draw { .. } | Action::Shapes { .. } => {
                    let mut pass = pass(&mut encoder, &target.view, wgpu::LoadOp::Load);
                    pass.set_bind_group(0, &self.screen, &[]);
                    // Which pipeline the pass is drawing with: rectangles,
                    // glyphs and pictures, or shaped boxes, in the order the
                    // frame asked for them.
                    let mut shaping = None;
                    loop {
                        match batches.get(cursor) {
                            Some(Action::Draw {
                                first,
                                end,
                                texture,
                            }) => {
                                if shaping != Some(false) {
                                    pass.set_pipeline(&self.pipeline);
                                    pass.set_vertex_buffer(0, vertices.slice(..));
                                    shaping = Some(false);
                                }
                                pass.set_bind_group(1, &self.textures[*texture].binding, &[]);
                                pass.draw(0..6, *first..*end);
                            }
                            Some(Action::Shapes { first, end }) => {
                                let Some(shape_vertices) = &shape_vertices else {
                                    bail!("a shaped box without its instances");
                                };
                                if shaping != Some(true) {
                                    pass.set_pipeline(&self.shape_pipeline);
                                    pass.set_vertex_buffer(0, shape_vertices.slice(..));
                                    shaping = Some(true);
                                }
                                pass.draw(0..6, *first..*end);
                            }
                            _ => break,
                        }
                        cursor += 1;
                    }
                }
                Action::Save(rect) => {
                    if saved.len() >= 8 {
                        bail!("too many nested graphics layers");
                    }
                    let copy =
                        self.texture(rect.width().max(1) as u32, rect.height().max(1) as u32);
                    if !rect.is_empty() {
                        encoder.copy_texture_to_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &target.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d {
                                    x: rect.left as u32,
                                    y: rect.top as u32,
                                    z: 0,
                                },
                                aspect: wgpu::TextureAspect::All,
                            },
                            copy.texture.as_image_copy(),
                            wgpu::Extent3d {
                                width: rect.width() as u32,
                                height: rect.height() as u32,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    saved.push((rect, copy));
                    cursor += 1;
                }
                Action::Restore(alpha) => {
                    let (rect, copy) = saved.pop().context("unbalanced graphics layer")?;
                    if !rect.is_empty() {
                        self.blit(
                            &mut encoder,
                            &target.view,
                            &copy.binding,
                            rect,
                            f32::from(255 - alpha) / 255.,
                            false,
                            &self.pipeline,
                        );
                    }
                    cursor += 1;
                }
            }
        }
        if !saved.is_empty() {
            bail!("unfinished graphics layer");
        }
        if let Some(surface) = surface {
            self.blit(
                &mut encoder,
                surface,
                &target.binding,
                bounds,
                1.,
                self.present_srgb,
                &self.present_pipeline,
            );
        }
        Ok(encoder.finish())
    }

    #[allow(clippy::too_many_arguments)]
    fn blit(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        binding: &wgpu::BindGroup,
        rect: DeviceRect,
        alpha: f32,
        srgb: bool,
        pipeline: &wgpu::RenderPipeline,
    ) {
        let instance = Instance {
            rect: coordinates(rect),
            clip: coordinates(rect),
            color: [1., 1., 1., alpha],
            source: [0., 0., rect.width() as f32, rect.height() as f32],
            options: [1., 0., if srgb { 1. } else { 0. }, 0.],
        };
        let vertices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(&instance),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let mut pass = pass(encoder, view, wgpu::LoadOp::Load);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.screen, &[]);
        pass.set_bind_group(1, binding, &[]);
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.draw(0..6, 0..1);
    }
}

fn pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Mutator canvas"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}
fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Mutator canvas"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Instance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &ATTRIBUTES,
            })],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn make_shape_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const ATTRIBUTES: [wgpu::VertexAttribute; 11] = wgpu::vertex_attr_array![
        0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
        4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4,
        8 => Float32x4, 9 => Float32x4, 10 => Float32x4
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Mutator shaped boxes"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("shape_vertex"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<ShapeInstance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &ATTRIBUTES,
            })],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("shape_fragment"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub struct PendingReadback {
    buffer: wgpu::Buffer,
    stride: usize,
    width: usize,
    height: usize,
    completion: crate::events::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    ready: bool,
}
impl PendingReadback {
    pub fn poll_ready(&mut self) -> Result<bool> {
        if !self.ready {
            match self.completion.try_recv() {
                Ok(result) => {
                    result?;
                    self.ready = true;
                }
                Err(crate::events::mpsc::TryRecvError::Empty) => {}
                Err(crate::events::mpsc::TryRecvError::Disconnected) => {
                    anyhow::bail!("the graphics readback completion disconnected")
                }
            }
        }
        Ok(self.ready)
    }
    pub fn copy_bgra(&self, pixels: &mut [u8]) -> Result<()> {
        anyhow::ensure!(self.ready, "the graphics pixels are not ready");
        anyhow::ensure!(
            pixels.len() == self.width * self.height * 4,
            "graphics readback dimensions changed"
        );
        let mapped = self.buffer.slice(..).get_mapped_range()?;
        for (source, target) in mapped
            .chunks_exact(self.stride)
            .zip(pixels.chunks_exact_mut(self.width * 4))
        {
            for (rgba, bgra) in source[..self.width * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(target.as_chunks_mut::<4>().0.iter_mut())
            {
                bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
            }
        }
        Ok(())
    }
}
impl Drop for PendingReadback {
    fn drop(&mut self) {
        // wgpu 30's unmap resets mapping state and cancels the pending
        // callback in buffer_unmap. It does not poll or wait for submission.
        self.buffer.unmap();
    }
}
impl Core {
    pub fn begin_readback(&self) -> Result<PendingReadback> {
        let texture = &self.target.as_ref().context("missing target")?.texture;
        self.validate_size(texture.width(), texture.height())?;
        let stride = texture
            .width()
            .checked_mul(4)
            .and_then(|row| row.checked_add(255))
            .map(|row| row / 256 * 256)
            .context("graphics readback stride exceeds u32")?;
        let bytes = u64::from(stride)
            .checked_mul(u64::from(texture.height()))
            .context("graphics readback exceeds u64")?;
        anyhow::ensure!(
            bytes <= self.device.limits().max_buffer_size,
            "graphics readback exceeds the device buffer limit"
        );
        let _ = usize::try_from(bytes).context("graphics readback exceeds address space")?;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Mutator pending frame"),
            size: bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(texture.height()),
                },
            },
            wgpu::Extent3d {
                width: texture.width(),
                height: texture.height(),
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        let (sender, completion) = crate::events::mpsc::sync_channel(1);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.try_send(result);
            });
        Ok(PendingReadback {
            buffer: readback,
            stride: stride as usize,
            width: texture.width() as usize,
            height: texture.height() as usize,
            completion,
            ready: false,
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Core {
    pub fn read_pixels(&self) -> Result<Vec<u8>> {
        self.read_texture(&self.target.as_ref().context("missing target")?.texture)
    }

    pub fn read_texture(&self, texture: &wgpu::Texture) -> Result<Vec<u8>> {
        let stride = (texture.width() * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Mutator pixel oracle"),
            size: u64::from(stride) * u64::from(texture.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(texture.height()),
                },
            },
            wgpu::Extent3d {
                width: texture.width(),
                height: texture.height(),
                depth_or_array_layers: 1,
            },
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (sender, receiver) = crate::events::mpsc::sync_channel(1);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(60)),
        })?;
        receiver.recv()??;
        let mapped = readback.slice(..).get_mapped_range()?;
        let mut pixels = Vec::new();
        for row in mapped.chunks_exact(stride as usize) {
            pixels.extend_from_slice(&row[..texture.width() as usize * 4]);
        }
        drop(mapped);
        readback.unmap();
        Ok(pixels)
    }
}
