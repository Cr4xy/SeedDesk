//! Overlays GPU frames with CPU-painted UI (`Painted`) or cached GPU textures (`Layer`). All images
//! must use premultiplied alpha (matching SeedDesk's canvas over transparent buffers); plain alpha
//! blending would dim soft edges.

use crate::{checked, wgpu, FrameError};

/// The format a painted image is uploaded in. `ARGB8888` little-endian is B,
/// G, R, A in memory, so the canvas's own bytes upload with no conversion.
pub const PAINTED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

const SHADER: &str = include_str!("layer.wgsl");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn whole(width: u32, height: u32) -> Self {
        Self::new(0, 0, width, height)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn intersect(self, other: Self) -> Self {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (u64::from(self.x) + u64::from(self.width))
            .min(u64::from(other.x) + u64::from(other.width));
        let bottom = (u64::from(self.y) + u64::from(self.height))
            .min(u64::from(other.y) + u64::from(other.height));
        // Both ends are one of the two boxes' own edges, which fit in a u32.
        let width = right.saturating_sub(u64::from(left)) as u32;
        let height = bottom.saturating_sub(u64::from(top)) as u32;
        Self::new(left, top, width, height)
    }
}

#[derive(Debug)]
pub struct Layers {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

#[derive(Debug)]
pub struct Layer {
    bindings: wgpu::BindGroup,
}

impl Layers {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("layer"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer bindings"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("layer"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let premultiplied = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("layer"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("layer_vertex"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("layer_fragment"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState {
                        color: premultiplied,
                        alpha: premultiplied,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("layer"),
            // Clamped, not repeated, and the nearest texel rather than a
            // blend of four: an image the size of its place lands on the
            // frame exactly, and its far edge never bleeds into the near one.
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..wgpu::SamplerDescriptor::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
        }
    }

    /// An image to lay: `view` must be a two-dimensional view of a texture
    /// that can be sampled as filterable floats, made with
    /// `TEXTURE_BINDING` among its usages.
    pub fn layer(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> Layer {
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("layer"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Layer { bindings }
    }

    /// Draws `layer` stretched across `place` in target pixels (1:1 if same size; empty box lays
    /// nothing). Leaves `pass`'s viewport and scissor set to `place`.
    pub fn lay(&self, pass: &mut wgpu::RenderPass<'_>, layer: &Layer, place: Area) {
        if place.is_empty() {
            return;
        }
        pass.set_viewport(
            place.x as f32,
            place.y as f32,
            place.width as f32,
            place.height as f32,
            0.0,
            1.0,
        );
        pass.set_scissor_rect(place.x, place.y, place.width, place.height);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &layer.bindings, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// An image the processor paints: one buffer of `ARGB8888` pixels, one row
/// every `stride` bytes.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub bytes: &'a [u8],
    pub stride: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Default)]
pub struct Painted {
    held: Option<Held>,
}

#[derive(Debug)]
struct Held {
    texture: wgpu::Texture,
    layer: Layer,
    width: u32,
    height: u32,
    /// Set when the texture was just made, so the next upload sends the
    /// whole image rather than only the part the app knows changed.
    fresh: bool,
}

impl Painted {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn needs_whole(&self, width: u32, height: u32) -> bool {
        self.held
            .as_ref()
            .is_none_or(|held| held.fresh || held.width != width || held.height != height)
    }

    /// Uploads `damage` (or the whole image while `needs_whole` is true), allocating on size change
    /// and skipping buffers too small for the box. On allocation failure, keeps any previously held
    /// image intact and returns `FrameError::Fatal` for software fallback.
    pub fn upload(
        &mut self,
        layers: &Layers,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: Image<'_>,
        damage: Area,
    ) -> Result<(), FrameError> {
        let (width, height) = (image.width, image.height);
        if width == 0 || height == 0 {
            self.held = None;
            return Ok(());
        }
        if self
            .held
            .as_ref()
            .is_none_or(|held| held.width != width || held.height != height)
        {
            let (texture, layer) = checked(device, || {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("painted layer"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: PAINTED_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let layer = layers.layer(device, &view);
                (texture, layer)
            })
            .map_err(|refusal| {
                FrameError::Fatal(format!(
                    "the GPU could not make room for a {width} by {height} painted layer: {refusal}"
                ))
            })?;
            self.held = Some(Held {
                layer,
                texture,
                width,
                height,
                fresh: true,
            });
        }
        let Some(held) = &mut self.held else {
            return Ok(());
        };
        let whole = Area::whole(width, height);
        let damage = if held.fresh {
            whole
        } else {
            damage.intersect(whole)
        };
        if damage.is_empty() {
            return Ok(());
        }
        let stride = u64::from(image.stride);
        let offset = u64::from(damage.y) * stride + u64::from(damage.x) * 4;
        let end = offset + stride * u64::from(damage.height - 1) + u64::from(damage.width) * 4;
        if stride < u64::from(width) * 4 || end > image.bytes.len() as u64 {
            return Ok(());
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &held.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: damage.x,
                    y: damage.y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            // Inside the image's bytes by the check above.
            &image.bytes[offset as usize..],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.stride),
                rows_per_image: Some(damage.height),
            },
            wgpu::Extent3d {
                width: damage.width,
                height: damage.height,
                depth_or_array_layers: 1,
            },
        );
        held.fresh = false;
        Ok(())
    }

    pub fn layer(&self) -> Option<&Layer> {
        self.held.as_ref().map(|held| &held.layer)
    }

    pub fn forget(&mut self) {
        self.held = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Area, Image, Layers, Painted};
    use crate::{vulkan_instance, wgpu, FrameError, Options, Presenter, SharedMemory};

    const WIDTH: u32 = 8;
    const HEIGHT: u32 = 6;

    fn presenter() -> Presenter {
        match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("layer test").prefer_srgb(false),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        }
    }

    fn frame(presenter: &mut Presenter, draw: impl FnOnce(&mut wgpu::RenderPass<'_>)) -> Vec<u32> {
        let frame = presenter
            .acquire(WIDTH, HEIGHT)
            .expect("acquire")
            .expect("a frame");
        let mut encoder =
            presenter
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("layer test"),
                });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("layer test"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: frame.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 1.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            draw(&mut pass);
        }
        let stride = WIDTH as usize * 4;
        let mut bytes = vec![0; stride * HEIGHT as usize];
        presenter
            .submit(frame, encoder, Some(SharedMemory::new(&mut bytes, stride)))
            .expect("the frame is read back");
        bytes
            .chunks_exact(4)
            .map(|pixel| u32::from_le_bytes(pixel.try_into().expect("four bytes")))
            .collect()
    }

    fn at(pixels: &[u32], x: u32, y: u32) -> u32 {
        pixels[(y * WIDTH + x) as usize] & 0x00ff_ffff
    }

    fn painted(colour: impl Fn(u32, u32) -> u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                bytes.extend_from_slice(&colour(x, y).to_le_bytes());
            }
        }
        bytes
    }

    fn image(bytes: &[u8]) -> Image<'_> {
        Image {
            bytes,
            stride: WIDTH * 4,
            width: WIDTH,
            height: HEIGHT,
        }
    }

    #[test]
    fn a_painted_image_is_laid_over_the_frame_as_premultiplied_colour() {
        let mut presenter = presenter();
        let layers = Layers::new(presenter.device(), presenter.format());
        let mut kept = Painted::new();
        assert!(kept.needs_whole(WIDTH, HEIGHT));
        assert!(kept.layer().is_none());
        let bytes = painted(|_, y| match y {
            0 => 0xffff_0000,
            1 => 0x8080_8080,
            _ => 0,
        });
        kept.upload(
            &layers,
            presenter.device(),
            presenter.queue(),
            image(&bytes),
            Area::default(),
        )
        .expect("the card makes room for the image");
        assert!(
            !kept.needs_whole(WIDTH, HEIGHT),
            "the first upload is whole"
        );
        let pixels = frame(&mut presenter, |pass| {
            layers.lay(
                pass,
                kept.layer().expect("uploaded"),
                Area::whole(WIDTH, HEIGHT),
            );
        });
        assert_eq!(at(&pixels, 3, 0), 0xff_0000);
        let half = at(&pixels, 3, 1);
        let [blue, green, red, _] = half.to_le_bytes();
        // 128 of white over 127 of blue: grey, a little bluer than it is red.
        assert!((red as i32 - 128).abs() <= 2, "{half:06x}");
        assert!((green as i32 - 128).abs() <= 2, "{half:06x}");
        assert!((blue as i32 - 255).abs() <= 2, "{half:06x}");
        assert_eq!(at(&pixels, 3, 4), 0x00_00ff, "the frame shows through");
    }

    #[test]
    fn only_the_damage_is_sent_again_and_a_place_holds_the_image() {
        let mut presenter = presenter();
        let layers = Layers::new(presenter.device(), presenter.format());
        let mut kept = Painted::new();
        let green = painted(|_, _| 0xff00_ff00);
        kept.upload(
            &layers,
            presenter.device(),
            presenter.queue(),
            image(&green),
            Area::default(),
        )
        .expect("the card makes room for the image");
        let red = painted(|_, _| 0xffff_0000);
        kept.upload(
            &layers,
            presenter.device(),
            presenter.queue(),
            image(&red),
            Area::new(2, 2, 1, 1),
        )
        .expect("the image is already held");
        let pixels = frame(&mut presenter, |pass| {
            layers.lay(
                pass,
                kept.layer().expect("uploaded"),
                Area::whole(WIDTH, HEIGHT),
            );
        });
        assert_eq!(at(&pixels, 2, 2), 0xff_0000, "the damage was sent");
        assert_eq!(at(&pixels, 3, 2), 0x00_ff00, "and nothing else");

        let pixels = frame(&mut presenter, |pass| {
            layers.lay(
                pass,
                kept.layer().expect("uploaded"),
                Area::new(WIDTH / 2, 0, WIDTH / 2, HEIGHT),
            );
        });
        assert_eq!(at(&pixels, 1, 1), 0x00_00ff, "the left half is untouched");
        assert_eq!(at(&pixels, WIDTH - 1, 1), 0x00_ff00);

        assert!(kept.needs_whole(WIDTH + 1, HEIGHT));
        kept.forget();
        assert!(kept.needs_whole(WIDTH, HEIGHT));
        assert!(kept.layer().is_none());
    }

    /// Uses an over-wide image (wider than the device limit) as a deterministic stand-in for GPU
    /// OOM: verifies `FrameError::Fatal` (software fallback) while keeping the previously held
    /// image intact.
    #[test]
    fn a_painted_image_the_card_refuses_is_answered_and_the_held_one_kept() {
        let mut presenter = presenter();
        let layers = Layers::new(presenter.device(), presenter.format());
        let mut kept = Painted::new();
        let green = painted(|_, _| 0xff00_ff00);
        kept.upload(
            &layers,
            presenter.device(),
            presenter.queue(),
            image(&green),
            Area::default(),
        )
        .expect("the card makes room for the image");
        let too_wide = presenter
            .device()
            .limits()
            .max_texture_dimension_2d
            .saturating_add(1);
        let refused = kept.upload(
            &layers,
            presenter.device(),
            presenter.queue(),
            Image {
                bytes: &[],
                stride: 0,
                width: too_wide,
                height: 1,
            },
            Area::default(),
        );
        assert!(
            matches!(&refused, Err(FrameError::Fatal(refusal)) if refusal.contains("could not make room")),
            "{refused:?}"
        );
        assert!(
            !kept.needs_whole(WIDTH, HEIGHT),
            "the image held before is kept"
        );
        let pixels = frame(&mut presenter, |pass| {
            layers.lay(
                pass,
                kept.layer().expect("still held"),
                Area::whole(WIDTH, HEIGHT),
            );
        });
        assert_eq!(at(&pixels, 3, 3), 0x00_ff00, "and laid as it was");
    }

    #[test]
    fn boxes_meet_where_they_overlap() {
        let whole = Area::whole(10, 10);
        assert_eq!(
            Area::new(8, 8, 5, 5).intersect(whole),
            Area::new(8, 8, 2, 2)
        );
        assert!(Area::new(12, 0, 5, 5).intersect(whole).is_empty());
        assert_eq!(
            Area::new(u32::MAX - 1, 0, 5, 1).intersect(Area::new(0, 0, u32::MAX, 1)),
            Area::new(u32::MAX - 1, 0, 1, 1)
        );
    }
}
