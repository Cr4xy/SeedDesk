//! GPU shader renders the plot texture and shared layers composite the CPU-painted UI over it
//! (falling back to readback + CPU overlay when direct presentation is unavailable).
//! Long renders draft whole at coarse resolution first and refine in row bands with bounded
//! per-frame GPU work so fast drags stay coherent and one window never stalls the compositor.

use std::sync::Arc;

use seeddesk_app_gpu::layer::{Area, Image, Layer, Layers, Painted};
#[cfg(test)]
use seeddesk_app_gpu::InitError;
use seeddesk_app_gpu::{
    checked, wgpu, Frame, FrameError, Options, Presenter, ReadyFrame, SharedMemory,
};
use seeddesk_app_widgets::zoom_pan::Placed;

use crate::analysis::Drawing;
use crate::app::App;
use crate::geom::Rect;
use crate::plot;
use crate::preparation::{Prepares, Programs};
use crate::shader::{Precision, Program};
use crate::theme;

/// What a picture of the plane is kept in: one byte a channel, written as
/// the processor would have written its pixels.
const PICTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// How much of a picture one frame works out: samples, each counted as many
/// times as the steps it may take. A card a desktop is drawn on works this
/// through in a few milliseconds, which is how long one window may hold it.
const FRAME_WORK: u64 = 1 << 29;

/// Leaves f32 ~4 mantissa bits to distinguish 4 sub-pixel samples.
const SINGLE_PRECISION_STEP: f64 = 1.0 / (1u64 << 20) as f64;

/// The samples one pixel is worked out from, pass by pass: an escape is drawn
/// at once from the point in the middle of each pixel, and then smoothed
/// from four points inside it, as the processor's last level is.
const QUICK: u32 = 1;
const SMOOTH: u32 = 4;

pub struct Renderer {
    presenter: Presenter,
    layers: Layers,
    /// What lays a draft into a picture, in the picture's own format.
    drafts: Layers,
    precision: Precision,
    interface: Painted,
    pipeline_layout: wgpu::PipelineLayout,
    quick: Uniforms,
    smooth: Uniforms,
    rough: Uniforms,
    /// How much of a picture one frame works out: [`FRAME_WORK`], or less
    /// in a test that wants a picture to take several frames.
    frame_work: u64,
    /// Last prepared pipeline and program; analysis revisions are only unique within one window's
    /// App, so a Renderer serves one window (like crate::plot::Backdrop).
    prepared: Option<Prepared>,
    space: SpaceBindings,
    clock: Option<Clock>,
    /// How long the card should spend on a picture each frame, in
    /// nanoseconds, as the frames' own pace has set it ([`Renderer::pace`]).
    frame_time: f64,
    /// When the last frame that only went on with the picture was drawn,
    /// while the frames before it did the same.
    steady_since: Option<std::time::Instant>,
    picture: Option<Picture>,
    /// The last draft worked out, kept for the next one of its size.
    draft: Option<Draft>,
    wanted: Option<Wanted>,
    /// A frame read back through shared memory, handed to the presenter's
    /// own worker and not taken back yet: what it shows, and whether its
    /// picture had more to be worked out after it.
    bridged: Option<(Shows, bool)>,
    /// The latest such frame taken back, kept to be shown under the
    /// interface for as long as it is still a picture of exactly what the
    /// window shows, while the next one is finished.
    shown: Option<(Shows, ReadyFrame)>,
    /// Whether the picture in [`Renderer::shown`] has more to be worked out.
    more: bool,
    /// Whether every picture is worked out whole in the frame that asks for
    /// it ([`Renderer::work_out_whole`]): the footage recorder's build.
    whole: bool,
}

/// Exact rendered state (picture key and window size) of a readback frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shows {
    key: Key,
    size: (u32, u32),
}

struct Uniforms {
    buffer: wgpu::Buffer,
    bindings: wgpu::BindGroup,
}

struct Picture {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    layer: Layer,
    width: u32,
    height: u32,
    key: Option<Key>,
    /// The blocks across and down of the draft still to be laid into it
    /// before its passes, when one frame cannot work out a sample a pixel.
    draft: Option<(u32, u32)>,
    /// The passes still to be worked out, and the first row of the one under
    /// way.
    passes: &'static [u32],
    row: u32,
    /// Whether nothing has been drawn into it yet.
    fresh: bool,
}

/// A rough picture of the plane, one sample a block, stretched over a
/// picture to stand in for it until its passes have worked it out.
struct Draft {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    layer: Layer,
    across: u32,
    down: u32,
}

/// One analysis's pipeline, built off the window's thread.
struct Prepared {
    revision: u64,
    program: Arc<Program>,
    pipeline: wgpu::RenderPipeline,
    /// The number type the pipeline works in, which its view is told in.
    precision: Precision,
    curves: Option<(wgpu::Buffer, u32)>,
}

/// What every curve through space is drawn with: its camera, told to the
/// vertex and fragment stages alike.
struct SpaceBindings {
    pipeline_layout: wgpu::PipelineLayout,
    uniforms: Uniforms,
}

/// How many single-precision values a curve's camera is told in.
const SPACE_UNIFORMS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
struct SpaceView {
    orbit: crate::orbit::Orbit,
    reach: f64,
    depths: (f64, f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    serial: u64,
    camera: [u64; 4],
    area: Rect,
    scale: i32,
    magnitude: u64,
    /// How much of its time every flow in the line is run for.
    along: u64,
    /// Where a curve through space is looked at from: what the camera looks
    /// at, its two angles and its distance.
    orbit: [u64; 6],
}

struct Wanted {
    program: Arc<Program>,
    serial: u64,
    drawing: Drawing,
    placed: Placed,
    /// The part of the stage the picture fills: the chart's plot, inside
    /// its frame.
    area: Rect,
    scale: i32,
    /// How much of its time every flow in the line is run for: the time
    /// slider's share.
    along: f64,
    space: Option<SpaceView>,
}

impl Renderer {
    /// The same renderer on whatever Vulkan device there is, the processor's
    /// included, for tests alone.
    #[cfg(test)]
    pub fn for_test() -> Result<Self, InitError> {
        Presenter::for_test(options()).map(Self::around)
    }

    /// The renderer on a presenter opened with [`options`].
    pub fn around(presenter: Presenter) -> Self {
        let precision = if presenter
            .device()
            .features()
            .contains(wgpu::Features::SHADER_F64)
        {
            Precision::Double
        } else {
            Precision::Single
        };
        let device = presenter.device();
        let layers = Layers::new(device, presenter.format());
        let drafts = Layers::new(device, PICTURE_FORMAT);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Calculator plane"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Calculator plane"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let uniforms = |label| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: uniform_size(precision),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            Uniforms { buffer, bindings }
        };
        let space = {
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Calculator space"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Calculator space"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Calculator space camera"),
                size: (SPACE_UNIFORMS * 4) as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Calculator space camera"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            SpaceBindings {
                pipeline_layout,
                uniforms: Uniforms { buffer, bindings },
            }
        };
        let quick = uniforms("Calculator plane, a sample a pixel");
        let smooth = uniforms("Calculator plane, smoothed");
        let rough = uniforms("Calculator plane, a sample a block");
        let mut renderer = Self {
            layers,
            drafts,
            precision,
            interface: Painted::new(),
            quick,
            smooth,
            rough,
            frame_work: FRAME_WORK,
            pipeline_layout,
            prepared: None,
            clock: Clock::on(presenter.device(), presenter.queue()),
            frame_time: FRAME_TIME,
            steady_since: None,
            space,
            picture: None,
            draft: None,
            wanted: None,
            bridged: None,
            shown: None,
            more: false,
            whole: false,
            presenter,
        };
        // Only the footage recorder starts the window on its own clock.
        if seeddesk_app_window::footage::wall().is_some() {
            renderer.work_out_whole();
        }
        renderer
    }

    /// Footage-recorder mode (docs/agents/reference/FOOTAGE.md): waits for each frame to finish
    /// whole instead of progressive bands over a draft, while still submitting and waiting one work
    /// chunk at a time so no single GPU job stalls the device.
    /// Skips the 1-sample quick pass when smoothing with 4 samples since mid-frame output is never
    /// shown and 4 samples overwrite every pixel.
    pub fn work_out_whole(&mut self) {
        self.whole = true;
        // How long a frame took of the card paces nothing here.
        self.clock = None;
    }

    /// Clears all cached pipelines and pictures so a reused test renderer acts like a fresh
    /// window's, preventing analysis-serial collisions across windows.
    #[cfg(test)]
    fn forget(&mut self) {
        self.prepared = None;
        self.picture = None;
        self.draft = None;
        self.wanted = None;
    }

    pub fn description(&self) -> String {
        let info = self.presenter.adapter_info();
        let precision = match self.precision {
            Precision::Single => "single",
            Precision::Double => "double",
        };
        let path = if self.presenter.needs_shared_memory() {
            "; copying frames through shared memory"
        } else {
            ""
        };
        format!("{} ({precision} precision{path})", info.name)
    }

    /// Adjusts per-frame GPU time budget (ns) toward refresh using intervals (gap) between
    /// consecutive picture-only frames (steady), which wait on nothing else.
    pub fn pace(
        &mut self,
        refresh: Option<std::time::Duration>,
        now: std::time::Instant,
        steady: bool,
    ) {
        let gap = if steady {
            self.steady_since
                .replace(now)
                .map(|then| now.saturating_duration_since(then))
        } else {
            self.steady_since = None;
            None
        };
        self.frame_time = steadied(self.frame_time, gap, refresh);
    }

    /// Whether the card holds the window's interface as it was laid over
    /// the last frame, at `width` by `height` buffer pixels: a frame where
    /// nothing on the window changed can lay it again as it is.
    pub fn holds_interface(&self, width: u32, height: u32) -> bool {
        !self.interface.needs_whole(width, height)
    }

    pub fn needs_shared_memory(&self) -> bool {
        self.presenter.needs_shared_memory()
    }

    /// Decides whether GPU renders this frame (at scale buffer pixels per logical pixel), requiring
    /// an already-prepared pipeline and sufficient numerical precision, falling back to CPU
    /// otherwise.
    /// Never compiles pipelines here; pipeline building belongs strictly to the preparing worker,
    /// never the window.
    pub fn plan(&mut self, app: &App, scale: i32) -> bool {
        self.wanted = None;
        if !app.shows_plot() {
            return false;
        }
        let Some(drawing) = app.analysis.drawing() else {
            return false;
        };
        if !matches!(
            drawing,
            Drawing::Field
                | Drawing::Domain
                | Drawing::Escape
                | Drawing::Phase
                | Drawing::Space
                | Drawing::Solid
        ) {
            return false;
        }
        let Some(prepared) = self
            .prepared
            .as_ref()
            .filter(|prepared| prepared.revision == app.analysis_revision)
        else {
            return false;
        };
        let program = Arc::clone(&prepared.program);
        let placed = app.plot_view();
        let area = plot::chart(&placed).plot;
        let single = program.approximate || prepared.precision == Precision::Single;
        let in_space = matches!(drawing, Drawing::Space | Drawing::Solid);
        if !in_space && single && !single_precision_places(&placed, area, scale) {
            return false;
        }
        let space = app.analysis.space.as_deref().map(|spatial| SpaceView {
            orbit: app.orbit,
            reach: app.analysis.time_span().map_or(f64::INFINITY, |span| {
                crate::time_slider::time(span, app.along)
            }),
            depths: crate::space::depths(spatial, &app.orbit, area),
        });
        let space = match (drawing, &app.analysis.outcome) {
            (Drawing::Solid, crate::analysis::Outcome::Solid { reach, .. }) => Some(SpaceView {
                orbit: app.orbit,
                reach: *reach,
                depths: (0.0, 0.0, 0.0),
            }),
            _ => space,
        };
        if in_space && space.is_none() {
            return false;
        }
        self.wanted = Some(Wanted {
            program,
            serial: app.analysis_revision,
            drawing,
            placed,
            area,
            scale,
            along: app.along,
            space,
        });
        true
    }

    /// Paint only the interface while CPU preparation still needs the field's
    /// final magnitude. The next plan resumes the ordinary GPU picture.
    pub fn defer_picture(&mut self) {
        self.wanted = None;
    }

    /// Builds the GPU pipeline once for revision from whichever program suits device precision,
    /// dropping any prior pipeline and leaving unsupported programs to CPU.
    /// Must run on the preparing worker thread, never the window thread.
    pub fn prepare(&mut self, revision: u64, programs: &Programs) -> bool {
        if self
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.revision == revision)
        {
            return true;
        }
        self.prepared = None;
        self.wanted = None;
        let single = self.precision == Precision::Single
            || programs[0].as_ref().is_some_and(|program| program.single);
        let (index, precision) = if single {
            (0, Precision::Single)
        } else {
            (1, Precision::Double)
        };
        let Some(program) = programs[index].clone() else {
            return false;
        };
        let device = self.presenter.device();
        if let Some(curves) = &program.curves {
            let made = checked(device, || {
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("Calculator space"),
                    source: wgpu::ShaderSource::Wgsl(program.source.as_str().into()),
                });
                let pipeline = device
                    .create_render_pipeline(&space_pipeline(&module, &self.space.pipeline_layout));
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Calculator space curves"),
                    size: (curves.bytes.len() as u64).max(crate::space::STRETCH_BYTES),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.presenter
                    .queue()
                    .write_buffer(&buffer, 0, &curves.bytes);
                (pipeline, buffer)
            });
            return match made {
                Ok((pipeline, buffer)) => {
                    self.prepared = Some(Prepared {
                        revision,
                        curves: Some((buffer, curves.count)),
                        program,
                        pipeline,
                        precision,
                    });
                    true
                }
                Err(trouble) => {
                    eprintln!(
                        "calculator: the graphics card could not draw this curve through space, so the processor draws it: {trouble}"
                    );
                    false
                }
            };
        }
        let made = checked(device, || {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Calculator plane"),
                source: wgpu::ShaderSource::Wgsl(program.source.as_str().into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Calculator plane"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("plane_vertex"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("plane_fragment"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: PICTURE_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        match made {
            Ok(pipeline) => {
                self.prepared = Some(Prepared {
                    revision,
                    program,
                    pipeline,
                    curves: None,
                    precision,
                });
                true
            }
            Err(trouble) => {
                eprintln!(
                    "calculator: the graphics card could not build this line's picture, so the processor draws it: {trouble}"
                );
                false
            }
        }
    }

    /// Draws one frame's bounded GPU work under interface (damage is its changed region; omitted on
    /// shared_memory readback where CPU paints UI afterwards), scaling colors by magnitude; returns
    /// whether more work remains.
    /// Errors: Retry on surface change; Fatal disables GPU rendering so the window falls back to
    /// CPU.
    pub fn present(
        &mut self,
        (width, height): (u32, u32),
        magnitude: f64,
        interface: Option<(Image<'_>, Area)>,
        shared_memory: Option<SharedMemory<'_>>,
    ) -> Result<bool, FrameError> {
        let lay_interface = shared_memory.is_none();
        let Some((frame, encoder, refining)) =
            self.draw((width, height), magnitude, interface, lay_interface)?
        else {
            return Ok(false);
        };
        self.presenter.submit(frame, encoder, shared_memory)?;
        Ok(refining)
    }

    /// Footage-recorder synchronous path (work_out_whole): renders the planned picture whole and
    /// reads it back into shared_memory (for CPU UI overlay afterwards); returns false if no frame
    /// was available. Errors as present.
    pub fn present_whole(
        &mut self,
        size: (u32, u32),
        magnitude: f64,
        shared_memory: SharedMemory<'_>,
    ) -> Result<bool, FrameError> {
        let Some((frame, encoder, _)) = self.draw(size, magnitude, None, false)? else {
            return Ok(false);
        };
        self.presenter.submit(frame, encoder, Some(shared_memory))?;
        Ok(true)
    }

    pub fn works_out_whole(&self) -> bool {
        self.whole
    }

    /// Async shared-memory readback via the presenter's worker: accepts a finished frame only if
    /// Shows matches current window state (otherwise drops it), submits new work when idle and
    /// needed, and returns the latest matching frame or None for CPU fallback.
    /// Errors as present, plus Fatal if the worker failed.
    pub fn bridge(
        &mut self,
        size: (u32, u32),
        magnitude: f64,
    ) -> Result<Option<&ReadyFrame>, FrameError> {
        let now = self.shows(size, magnitude);
        if let Some(ready) = self.presenter.take_ready()? {
            if let Some((shows, more)) = self.bridged.take() {
                if Some(shows) == now && ready.fits(size.0, size.1) {
                    self.shown = Some((shows, ready));
                    self.more = more;
                }
            }
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(shows, _)| Some(*shows) != now)
        {
            self.shown = None;
            self.more = false;
        }
        if let Some(now) = now {
            let wanted = self.shown.is_none() || self.more;
            if wanted && self.bridged.is_none() && !self.presenter.bridge_pending() {
                if let Some((frame, encoder, more)) = self.draw(size, magnitude, None, false)? {
                    self.presenter.submit_bridge(frame, encoder)?;
                    self.bridged = Some((now, more));
                    self.more = false;
                }
            }
        }
        Ok(self.shown.as_ref().map(|(_, ready)| ready))
    }

    /// Ring `wake` each time the presenter's worker has finished, or failed
    /// to finish, a frame read back through shared memory.
    pub fn wake_with(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.presenter.wake_with(wake);
    }

    pub fn bridge_finished(&mut self) -> bool {
        self.presenter.bridge_finished()
    }

    fn shows(&self, size: (u32, u32), magnitude: f64) -> Option<Shows> {
        let wanted = self.wanted.as_ref()?;
        Some(Shows {
            key: key_of(wanted, magnitude),
            size,
        })
    }

    /// One frame drawn and not yet submitted, and whether its picture has more
    /// to be worked out; nothing when no frame could be had.
    fn draw(
        &mut self,
        (width, height): (u32, u32),
        magnitude: f64,
        interface: Option<(Image<'_>, Area)>,
        lay_interface: bool,
    ) -> Result<Option<(Frame, wgpu::CommandEncoder, bool)>, FrameError> {
        if let Some((image, damage)) = interface {
            self.interface.upload(
                &self.layers,
                self.presenter.device(),
                self.presenter.queue(),
                image,
                damage,
            )?;
        }
        let Some(frame) = self.presenter.acquire(width, height)? else {
            return Ok(None);
        };
        let mut encoder =
            self.presenter
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Calculator frame"),
                });
        let window = Area::whole(width, height);
        let mut refining = self.work_out(&mut encoder, magnitude, window);
        while self.whole && refining {
            // What this frame has worked out goes to the card, and is waited
            // for, before the next frame's work is asked of it.
            let worked = std::mem::replace(
                &mut encoder,
                self.presenter
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("Calculator frame"),
                    }),
            );
            let submission = self.presenter.queue().submit([worked.finish()]);
            self.presenter
                .device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .map_err(|trouble| {
                    FrameError::Fatal(format!(
                        "the graphics card stopped while working out a picture: {trouble}"
                    ))
                })?;
            refining = self.work_out(&mut encoder, magnitude, window);
        }
        {
            let [red, green, blue, _] = rgb(theme::role_background());
            let clear = wgpu::LoadOp::Clear(wgpu::Color {
                r: red,
                g: green,
                b: blue,
                a: 1.0,
            });
            let mut pass = begin(&mut encoder, "Calculator frame", frame.view(), clear);
            if let (Some(wanted), Some(picture)) = (&self.wanted, &self.picture) {
                let place = device_area(wanted.area, wanted.scale).intersect(window);
                self.layers.lay(&mut pass, &picture.layer, place);
            }
            if lay_interface {
                if let Some(layer) = self.interface.layer() {
                    self.layers.lay(&mut pass, layer, window);
                }
            }
        }
        Ok(Some((frame, encoder, refining)))
    }

    /// Work out as much of the wanted picture as one frame may, and answer
    /// whether any of it is left.
    fn work_out(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        magnitude: f64,
        window: Area,
    ) -> bool {
        let Some(wanted) = &self.wanted else {
            return false;
        };
        let Some(Prepared {
            pipeline,
            curves,
            precision,
            ..
        }) = &self.prepared
        else {
            return false;
        };
        let precision = *precision;
        if let Some(clock) = &mut self.clock {
            if let Some(took) = clock.read(self.presenter.device()) {
                self.frame_work = paced(self.frame_work, took, self.frame_time);
            }
        }
        let place = device_area(wanted.area, wanted.scale).intersect(window);
        if place.is_empty() {
            return false;
        }
        if let (Some(space), Some((buffer, count))) = (wanted.space, curves) {
            let device = self.presenter.device();
            if self.picture.as_ref().is_none_or(|picture| {
                picture.width != place.width || picture.height != place.height
            }) {
                self.picture = Some(picture(device, &self.layers, place.width, place.height));
            }
            let Some(picture) = &mut self.picture else {
                return false;
            };
            let key = key_of(wanted, 1.0);
            if picture.key == Some(key) {
                return false;
            }
            picture.key = Some(key);
            picture.passes = &[];
            picture.fresh = false;
            let centre = wanted
                .program
                .curves
                .as_ref()
                .map_or([0.0; 3], |curves| curves.centre);
            let values = space_values(space, centre, place, wanted.scale);
            let bytes: Vec<u8> = values
                .iter()
                .flat_map(|value| value.to_ne_bytes())
                .collect();
            self.presenter
                .queue()
                .write_buffer(&self.space.uniforms.buffer, 0, &bytes);
            let [red, green, blue, _] = rgb(theme::role_plot_background());
            let clear = wgpu::LoadOp::Clear(wgpu::Color {
                r: red,
                g: green,
                b: blue,
                a: 1.0,
            });
            let mut pass = begin(encoder, "Calculator space", &picture.view, clear);
            if *count > 0 {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &self.space.uniforms.bindings, &[]);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..6, 0..*count);
            }
            return false;
        }
        let device = self.presenter.device();
        if self
            .picture
            .as_ref()
            .is_none_or(|picture| picture.width != place.width || picture.height != place.height)
        {
            self.picture = Some(picture(device, &self.layers, place.width, place.height));
        }
        let Some(picture) = &mut self.picture else {
            return false;
        };
        let magnitude = if wanted.drawing == Drawing::Field {
            magnitude
        } else {
            1.0
        };
        let key = key_of(wanted, magnitude);
        if picture.key != Some(key) {
            picture.key = Some(key);
            let smoothed = wanted.drawing == Drawing::Escape
                || (wanted.drawing == Drawing::Solid && wanted.program.smoothed);
            picture.passes = match (smoothed, self.whole) {
                (true, true) => &[SMOOTH],
                (true, false) => &[QUICK, SMOOTH],
                (false, _) => &[QUICK],
            };
            picture.row = 0;
            picture.draft = if self.whole {
                None
            } else {
                draft_blocks(
                    (picture.width, picture.height),
                    wanted.program.cost,
                    self.frame_work,
                )
            };
        }
        if picture.passes.is_empty() {
            return false;
        }
        let queue = self.presenter.queue();
        if let Some((across, down)) = picture.draft.take() {
            // A frame that drafts the picture does nothing else, so that
            // while the view keeps changing every part of the plot is drawn
            // alike.
            if self
                .draft
                .as_ref()
                .is_none_or(|draft| draft.across != across || draft.down != down)
            {
                self.draft = Some(draft(device, &self.drafts, across, down));
            }
            let Some(draft) = &self.draft else {
                return false;
            };
            let stretch = (
                f64::from(picture.width) / f64::from(across),
                f64::from(picture.height) / f64::from(down),
            );
            let values = view_values(wanted, magnitude, place, QUICK, stretch);
            queue.write_buffer(&self.rough.buffer, 0, &uniform_bytes(&values, precision));
            {
                // The shader colours every pixel of the draft.
                let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
                let mut pass = begin(encoder, "Calculator draft", &draft.view, clear);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &self.rough.bindings, &[]);
                pass.draw(0..3, 0..1);
            }
            {
                let load = wgpu::LoadOp::Load;
                let mut pass = begin(encoder, "Calculator draft laid", &picture.view, load);
                let whole = Area::whole(picture.width, picture.height);
                self.drafts.lay(&mut pass, &draft.layer, whole);
            }
            picture.fresh = false;
            return true;
        }
        for (uniforms, samples) in [(&self.quick, QUICK), (&self.smooth, SMOOTH)] {
            let values = view_values(wanted, magnitude, place, samples, (1.0, 1.0));
            queue.write_buffer(&uniforms.buffer, 0, &uniform_bytes(&values, precision));
        }
        let mut work = self.frame_work;
        // The card says how long this frame's bands took, when it can and
        // is not still saying how long an earlier frame's did.
        let clock = self.clock.as_mut().filter(|clock| clock.ready());
        let mut first = true;
        let mut timed = false;
        while let Some(&samples) = picture.passes.first() {
            let per_row = u64::from(picture.width)
                .saturating_mul(u64::from(samples))
                .saturating_mul(wanted.program.cost.max(1));
            let left = u64::from(picture.height - picture.row);
            let rows = (work / per_row.max(1)).clamp(1, left);
            let uniforms = if samples == SMOOTH {
                &self.smooth
            } else {
                &self.quick
            };
            let load = if picture.fresh {
                let [red, green, blue, _] = rgb(theme::role_plot_background());
                wgpu::LoadOp::Clear(wgpu::Color {
                    r: red,
                    g: green,
                    b: blue,
                    a: 1.0,
                })
            } else {
                wgpu::LoadOp::Load
            };
            picture.fresh = false;
            {
                let timestamps = clock.as_ref().map(|clock| wgpu::RenderPassTimestampWrites {
                    query_set: &clock.queries,
                    beginning_of_pass_write_index: first.then_some(0),
                    end_of_pass_write_index: Some(1),
                });
                first = false;
                timed |= timestamps.is_some();
                let mut pass =
                    begin_timed(encoder, "Calculator plane", &picture.view, load, timestamps);
                let rows = rows as u32;
                pass.set_scissor_rect(0, picture.row, picture.width, rows);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &uniforms.bindings, &[]);
                pass.draw(0..3, 0..1);
            }
            work = work.saturating_sub(rows.saturating_mul(per_row));
            picture.row += rows as u32;
            if picture.row >= picture.height {
                picture.passes = &picture.passes[1..];
                picture.row = 0;
            }
            if work == 0 {
                break;
            }
        }
        if let (true, Some(clock)) = (timed, clock) {
            // Only a frame that spent its whole budget says how much more
            // the card could have done.
            clock.record(encoder, work == 0 && !picture.passes.is_empty());
        }
        !picture.passes.is_empty()
    }
}

/// Default per-frame GPU time budget (3 ms, in ns) while display refresh is unknown, kept small so
/// one window never stalls a compositor on even a fast display.
const FRAME_TIME: f64 = 3.0e6;

/// Caps per-frame GPU plot work at 60% of refresh within [1 ms, 10 ms] (in ns), leaving time for
/// window work, compositor, and scanout without letting slow displays hold the GPU too long.
const REFRESH_SHARE: f64 = 0.6;
const MOST_FRAME_TIME: f64 = 10.0e6;
const LEAST_FRAME_TIME: f64 = 1.0e6;

const MISSED: f64 = 0.8;
const KEPT: f64 = 1.05;

/// Adapts per-frame GPU time budget (ns) from refresh and steady-frame gap: backs off after missed
/// refreshes and grows up to REFRESH_SHARE otherwise, since compositor and system load cannot be
/// assumed.
fn steadied(
    aim: f64,
    gap: Option<std::time::Duration>,
    refresh: Option<std::time::Duration>,
) -> f64 {
    let Some(refresh) = refresh else {
        return aim.clamp(LEAST_FRAME_TIME, FRAME_TIME);
    };
    // Nanoseconds of a refresh: their scale is what matters.
    #[allow(clippy::cast_precision_loss)]
    let refresh_ns = refresh.as_nanos() as f64;
    let most = (refresh_ns * REFRESH_SHARE).clamp(LEAST_FRAME_TIME, MOST_FRAME_TIME);
    let next = match gap {
        Some(gap) if gap > refresh * 3 / 2 => aim * MISSED,
        Some(_) => aim * KEPT,
        None => aim,
    };
    next.clamp(LEAST_FRAME_TIME, most)
}

const LEAST_FRAME_WORK: u64 = FRAME_WORK / 16;
const MOST_FRAME_WORK: u64 = FRAME_WORK * 256;

/// Scales next frame's work budget toward aim (ns) from measured GPU time (took, ns), clamped to
/// [0.5x, 2.0x] per step so one slow frame cannot starve the next.
fn paced(work: u64, (took, spent): (f64, bool), aim: f64) -> u64 {
    if !(took.is_finite() && took > 0.0) {
        return work;
    }
    let ratio = (aim / took).clamp(0.5, 2.0);
    // A frame that left budget unspent says nothing about more, only less.
    let ratio = if spent { ratio } else { ratio.min(1.0) };
    // Work is a count of steps; its scale is what matters, not its digits.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let next = (work as f64 * ratio) as u64;
    next.clamp(LEAST_FRAME_WORK, MOST_FRAME_WORK)
}

/// The card's own clock: two timestamps it writes around a frame's bands,
/// read back a frame or two later without the window ever waiting for them.
struct Clock {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    read: wgpu::Buffer,
    /// Nanoseconds one tick of the card's clock is.
    period: f64,
    /// Where the reading is: nothing asked, copied in a frame, being mapped,
    /// or ready to be read.
    state: Arc<std::sync::atomic::AtomicU8>,
    /// Whether the frame being read spent all of its budget.
    spent: bool,
}

const CLOCK_IDLE: u8 = 0;
const CLOCK_COPIED: u8 = 1;
const CLOCK_MAPPING: u8 = 2;
const CLOCK_MAPPED: u8 = 3;

impl Clock {
    fn on(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("Calculator frame clock"),
            ty: wgpu::QueryType::Timestamp,
            count: 2,
        });
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            queries,
            resolved: buffer(
                "Calculator frame clock",
                wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            ),
            read: buffer(
                "Calculator frame clock, read",
                wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            ),
            period: f64::from(queue.get_timestamp_period()),
            state: Arc::new(std::sync::atomic::AtomicU8::new(CLOCK_IDLE)),
            spent: false,
        })
    }

    fn ready(&self) -> bool {
        self.state.load(std::sync::atomic::Ordering::Acquire) == CLOCK_IDLE
    }

    /// Copy this frame's timestamps out, for a later frame to read.
    fn record(&mut self, encoder: &mut wgpu::CommandEncoder, spent: bool) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.read, 0, 16);
        self.spent = spent;
        self.state
            .store(CLOCK_COPIED, std::sync::atomic::Ordering::Release);
    }

    /// Move the reading on, never waiting: ask for the copy a frame already
    /// handed over, look whether it has come, and once it has, answer how
    /// many nanoseconds the bands took and whether they spent their budget.
    fn read(&mut self, device: &wgpu::Device) -> Option<(f64, bool)> {
        use std::sync::atomic::Ordering;
        match self.state.load(Ordering::Acquire) {
            CLOCK_COPIED => {
                self.state.store(CLOCK_MAPPING, Ordering::Release);
                let state = Arc::clone(&self.state);
                self.read.map_async(wgpu::MapMode::Read, .., move |mapped| {
                    let next = if mapped.is_ok() {
                        CLOCK_MAPPED
                    } else {
                        CLOCK_IDLE
                    };
                    state.store(next, Ordering::Release);
                });
                None
            }
            CLOCK_MAPPING => {
                let _ = device.poll(wgpu::PollType::Poll);
                None
            }
            CLOCK_MAPPED => {
                let ticks = self.read.get_mapped_range(..).ok().map(|bytes| {
                    let at = |offset: usize| {
                        u64::from_le_bytes(
                            bytes[offset..offset + 8].try_into().expect("eight bytes"),
                        )
                    };
                    at(8).saturating_sub(at(0))
                });
                self.read.unmap();
                self.state.store(CLOCK_IDLE, Ordering::Release);
                // Ticks of a clock: their scale is what matters.
                #[allow(clippy::cast_precision_loss)]
                ticks.map(|ticks| (ticks as f64 * self.period, self.spent))
            }
            _ => None,
        }
    }
}

impl Prepares for Renderer {
    fn prepare(&mut self, revision: u64, programs: &Programs) -> bool {
        Renderer::prepare(self, revision, programs)
    }
}

/// The pipeline every curve through space is drawn with: a band of two
/// triangles for every stretch, blended over the plot's face.
fn space_pipeline<'a>(
    module: &'a wgpu::ShaderModule,
    layout: &'a wgpu::PipelineLayout,
) -> wgpu::RenderPipelineDescriptor<'a> {
    const STRETCH: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x3,
        1 => Float32x3,
        2 => Float32,
        3 => Unorm8x4,
    ];
    static BUFFERS: [Option<wgpu::VertexBufferLayout<'static>>; 1] =
        [Some(wgpu::VertexBufferLayout {
            array_stride: crate::space::STRETCH_BYTES,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &STRETCH,
        })];
    static TARGETS: [Option<wgpu::ColorTargetState>; 1] = [Some(wgpu::ColorTargetState {
        format: PICTURE_FORMAT,
        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    wgpu::RenderPipelineDescriptor {
        label: Some("Calculator space"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("curve_vertex"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &BUFFERS,
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("curve_fragment"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &TARGETS,
        }),
        multiview_mask: None,
        cache: None,
    }
}

/// What `space.wgsl` is told of the camera, for a picture at `place` in the
/// window's pixels with `scale` of them to a logical one: everything in the
/// picture's own pixels, and every point relative to the curves' `centre`.
fn space_values(
    space: SpaceView,
    centre: [f64; 3],
    place: Area,
    scale: i32,
) -> [f32; SPACE_UNIFORMS] {
    let orbit = &space.orbit;
    let (right, up, forward) = orbit.basis();
    let eye = orbit.eye();
    let scale = f64::from(scale);
    // As `Orbit::project` places points, in the picture's own pixels.
    let focal = f64::from(place.height) / 2.0 / (crate::orbit::FIELD_OF_VIEW / 2.0).tan();
    let (nearest, furthest, faintest) = space.depths;
    let values: [f64; SPACE_UNIFORMS] = [
        right[0],
        right[1],
        right[2],
        f64::from(place.width),
        up[0],
        up[1],
        up[2],
        f64::from(place.height),
        forward[0],
        forward[1],
        forward[2],
        orbit.distance * 1e-3,
        eye[0] - centre[0],
        eye[1] - centre[1],
        eye[2] - centre[2],
        focal,
        f64::from(place.width) / 2.0,
        f64::from(place.height) / 2.0,
        space.reach.min(f64::from(f32::MAX)),
        crate::space::WIDTH * scale / 2.0,
        nearest,
        furthest,
        faintest,
        0.0,
    ];
    // Single precision is what the card draws with.
    #[allow(clippy::cast_possible_truncation)]
    values.map(|value| value as f32)
}

/// Everything the picture `wanted` asks for depends on, with a field's
/// colours scaled to `magnitude`.
fn key_of(wanted: &Wanted, magnitude: f64) -> Key {
    let magnitude = if wanted.drawing == Drawing::Field {
        magnitude
    } else {
        1.0
    };
    Key {
        serial: wanted.serial,
        camera: [
            wanted.placed.at().0.to_bits(),
            wanted.placed.at().1.to_bits(),
            wanted.placed.scale().0.to_bits(),
            wanted.placed.scale().1.to_bits(),
        ],
        area: wanted.area,
        scale: wanted.scale,
        magnitude: magnitude.to_bits(),
        along: wanted.along.to_bits(),
        orbit: wanted.space.map_or([0; 6], |space| {
            let orbit = space.orbit;
            [
                orbit.target[0].to_bits(),
                orbit.target[1].to_bits(),
                orbit.target[2].to_bits(),
                orbit.yaw.to_bits(),
                orbit.pitch.to_bits(),
                orbit.distance.to_bits(),
            ]
        }),
    }
}

pub fn options() -> Options {
    // prefer_srgb(false) keeps CPU-computed sRGB bytes unencoded.
    Options::new("Calculator")
        .prefer_srgb(false)
        .optional_features(wgpu::Features::SHADER_F64 | wgpu::Features::TIMESTAMP_QUERY)
}

fn begin<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    begin_timed(encoder, label, view, load, None)
}

fn begin_timed<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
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
        timestamp_writes: timestamps,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn plane_texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: PICTURE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn picture(device: &wgpu::Device, layers: &Layers, width: u32, height: u32) -> Picture {
    let (texture, view) = plane_texture(device, "Calculator picture", width, height);
    Picture {
        layer: layers.layer(device, &view),
        _texture: texture,
        view,
        width,
        height,
        key: None,
        draft: None,
        passes: &[],
        row: 0,
        fresh: true,
    }
}

fn draft(device: &wgpu::Device, drafts: &Layers, across: u32, down: u32) -> Draft {
    let (texture, view) = plane_texture(device, "Calculator draft", across, down);
    Draft {
        layer: drafts.layer(device, &view),
        _texture: texture,
        view,
        across,
        down,
    }
}

/// Grid `(across, down)` of square blocks of fewest pixels fitting one frame's `work` at `cost` per
/// sample.
/// Returns `None` when 1 sample/pixel fits in one frame (first pass is no slower than a draft).
fn draft_blocks((width, height): (u32, u32), cost: u64, work: u64) -> Option<(u32, u32)> {
    let cost = cost.max(1);
    let fits = |across: u32, down: u32| {
        u64::from(across)
            .saturating_mul(u64::from(down))
            .saturating_mul(cost)
            <= work
    };
    if fits(width, height) {
        return None;
    }
    // A block any narrower than the square root of the samples one frame
    // falls short of leaves too many of them, so the search starts there.
    let short = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(cost) as f64
        / work.max(1) as f64;
    let mut block = (short.sqrt() as u32).max(2);
    loop {
        let (across, down) = (width.div_ceil(block), height.div_ceil(block));
        // A single block is as rough as a draft gets, whatever it costs.
        if fits(across, down) || (across == 1 && down == 1) {
            return Some((across, down));
        }
        block += 1;
    }
}

pub fn device_area(area: Rect, scale: i32) -> Area {
    let left = (area.x * scale).max(0);
    let top = (area.y * scale).max(0);
    let right = (area.right() * scale).max(left);
    let bottom = (area.bottom() * scale).max(top);
    Area::new(
        left as u32,
        top as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    )
}

/// Shell dims CPU frames, not GPU ones; this wash matches and is invariant under shell dimming.
fn settling_wash() -> [u8; 4] {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.calculator_settling_wash.premultiplied()
    })
}

/// Lay [`settling_wash`] under whatever of `area` in the interface `bytes`
/// lets the picture show through, one row every `stride` bytes.
pub fn wash_settling(bytes: &mut [u8], stride: usize, area: Area) {
    let wash = settling_wash();
    for y in area.y..area.y.saturating_add(area.height) {
        let row = y as usize * stride;
        for x in area.x..area.x.saturating_add(area.width) {
            let at = row + x as usize * 4;
            let Some(pixel) = bytes.get_mut(at..at + 4) else {
                continue;
            };
            let through = 255 - u16::from(pixel[3]);
            for (channel, wash) in pixel.iter_mut().zip(wash) {
                let laid = u16::from(*channel) + (u16::from(wash) * through + 127) / 255;
                *channel = laid.min(255) as u8;
            }
        }
    }
}

/// One `ARGB8888` colour as the fractions of one a render pass clears to.
fn rgb(colour: u32) -> [f64; 4] {
    let [blue, green, red, alpha] = colour.to_le_bytes();
    [red, green, blue, alpha].map(|channel| f64::from(channel) / 255.0)
}

/// Whether single precision tells every pixel of the view apart: the view
/// is wide enough, for the size of the coordinates in it, that one pixel's
/// step is a good number of single precision's smallest steps.
fn single_precision_places(placed: &Placed, area: Rect, scale: i32) -> bool {
    let (left, top) = placed.to_content((f64::from(area.x), f64::from(area.y)));
    let (right, bottom) = placed.to_content((f64::from(area.right()), f64::from(area.bottom())));
    let largest = [left, right, bottom, top]
        .into_iter()
        .map(f64::abs)
        .fold(0.0, f64::max);
    let pixels = f64::from(scale.max(1));
    let (across, down) = placed.scale();
    let step = (1.0 / (across * pixels)).min(1.0 / (down * pixels));
    step >= largest * SINGLE_PRECISION_STEP
}

/// Logical pixels per plane unit downward, signed as `Placed::to_content` divides by it (negative
/// when plane Y points up).
/// Only its sign is read from the view via a 1-pixel step, which determines it exactly.
fn signed_down_scale(placed: &Placed) -> f64 {
    let (anchor_x, anchor_y) = placed.anchor();
    let below = placed.to_content((anchor_x, anchor_y + 1.0)).1;
    if below < placed.at().1 {
        -placed.scale().1
    } else {
        placed.scale().1
    }
}

/// `plane.wgsl` `View` uniform values in shader order for a texture whose pixels cover `stretch`
/// window pixels (1 for picture, block size for draft).
/// Draft pixel lengths (anchor, scale, corner) are divided by `stretch` so each block center maps
/// to the plane point at the center of its covered window pixels.
fn view_values(
    wanted: &Wanted,
    magnitude: f64,
    place: Area,
    samples: u32,
    (across, down): (f64, f64),
) -> [f64; VIEW_VALUES] {
    let (anchor_x, anchor_y) = wanted.placed.anchor();
    let (at_x, at_y) = wanted.placed.at();
    // A shape in space casts its rays from the camera, in the same pixels as
    // the rest of the view: the picture's, a draft's stretched by its blocks.
    let camera = wanted.space.map_or([0.0; 16], |space| {
        let (right, up, forward) = space.orbit.basis();
        let eye = space.orbit.eye();
        let focal = f64::from(place.height) / 2.0 / (crate::orbit::FIELD_OF_VIEW / 2.0).tan();
        [
            right[0],
            right[1],
            right[2],
            (f64::from(place.x) + f64::from(place.width) / 2.0) / across,
            up[0],
            up[1],
            up[2],
            (f64::from(place.y) + f64::from(place.height) / 2.0) / down,
            forward[0],
            forward[1],
            forward[2],
            focal / down,
            eye[0],
            eye[1],
            eye[2],
            focal / across,
        ]
    });
    let reach = match wanted.space {
        Some(space) if wanted.drawing == Drawing::Solid => space.reach,
        _ => 0.0,
    };
    let view = [
        anchor_x / across,
        anchor_y / down,
        at_x,
        at_y,
        wanted.placed.scale().0 / across,
        signed_down_scale(&wanted.placed) / down,
        f64::from(wanted.scale),
        magnitude,
        f64::from(place.x) / across,
        f64::from(place.y) / down,
        0.0,
        f64::from(samples),
        wanted.along,
        reach,
        0.0,
        0.0,
    ];
    std::array::from_fn(|index| {
        if index < 16 {
            view[index]
        } else {
            camera[index - 16]
        }
    })
}

/// Element count of `plane.wgsl`'s `View` uniform: 4 plane place + 4 scale + 4 picture corner + 4
/// time/space-reach + 16 camera matrix.
pub(crate) const VIEW_VALUES: usize = 32;

fn uniform_size(precision: Precision) -> u64 {
    match precision {
        Precision::Single => VIEW_VALUES as u64 * 4,
        Precision::Double => VIEW_VALUES as u64 * 8,
    }
}

fn uniform_bytes(values: &[f64; VIEW_VALUES], precision: Precision) -> Vec<u8> {
    match precision {
        Precision::Single => values
            .iter()
            .flat_map(|value| (*value as f32).to_ne_bytes())
            .collect(),
        Precision::Double => values
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use seeddesk_app_gpu::SharedMemory;
    use seeddesk_app_widgets::zoom_pan::ZoomPan;

    use super::{device_area, draft_blocks, single_precision_places, Renderer, SMOOTH};
    use crate::analysis::Drawing;
    use crate::app::{type_in, App};
    use crate::camera::SETUP;
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::paint;
    use crate::shader::Precision;
    use crate::test_support::{analyse, replace_type, sized_app, wake_channel};

    /// Serialize tests on one software device: lavapipe already spawns many threads.
    static ONE_DEVICE: Mutex<()> = Mutex::new(());

    const WIDTH: i32 = 420;
    const HEIGHT: i32 = 480;
    const SIZE: (u32, u32) = (WIDTH as u32, HEIGHT as u32);
    const STRIDE: usize = WIDTH as usize * 4;

    /// Run `body` with the required software Vulkan renderer.
    fn with_a_card(body: impl FnOnce(&mut Renderer)) {
        with_owned_card(|renderer| body(renderer.as_mut().expect("the test's renderer")));
    }

    /// Keep the worker's completion outside the callback, even when it drops
    /// the renderer itself or an assertion unwinds its held-frame barrier.
    fn with_owned_card(body: impl FnOnce(&mut Option<Renderer>)) {
        let turn = ONE_DEVICE.lock().unwrap_or_else(PoisonError::into_inner);
        let renderer = match Renderer::for_test() {
            Ok(renderer) => renderer,
            Err(trouble) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {trouble}"),
        };
        let mut renderer = Some(renderer);
        let completion = renderer
            .as_mut()
            .expect("the test's renderer")
            .presenter
            .take_bridge_worker_completion()
            .expect("the software renderer has a bridge worker");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            body(&mut renderer);
        }));
        // Join worker completion only after dropping renderer and releasing holds (including on
        // unwind) to avoid deadlock.
        drop(renderer);
        let retired = completion.join();
        drop(turn);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        retired.expect("the bridge worker exits before the test finishes");
    }

    fn planned(renderer: &mut Renderer, app: &App, scale: i32) -> bool {
        renderer.prepare(app.analysis_revision, &app.programs);
        renderer.plan(app, scale)
    }

    fn window(line: &str) -> App {
        sized_app(WIDTH, HEIGHT, line)
    }

    fn present_once(renderer: &mut Renderer, app: &App, bytes: &mut [u8]) -> bool {
        renderer
            .present(
                SIZE,
                app.backdrop.magnitude(),
                None,
                Some(SharedMemory::new(bytes, STRIDE)),
            )
            .expect("the card draws a frame")
    }

    fn bridge_frame(renderer: &mut Renderer, app: &App) -> Option<Vec<u8>> {
        assert!(planned(renderer, app, 1));
        app.backdrop.draw_on_card(true);
        paint::prepare_plot(app, 1, None);
        renderer
            .bridge(SIZE, app.backdrop.magnitude())
            .expect("the card draws")
            .map(|ready| {
                let mut bytes = vec![0; (WIDTH * HEIGHT * 4) as usize];
                ready
                    .copy_to(SharedMemory::new(&mut bytes, STRIDE))
                    .expect("it fits");
                bytes
            })
    }

    fn by_the_processor(app: &App) -> Vec<u8> {
        app.backdrop.draw_on_card(false);
        let mut bytes = vec![0; (WIDTH * HEIGHT * 4) as usize];
        let mut canvas = Canvas::new(&mut bytes, WIDTH, HEIGHT, 1);
        while paint::frame(&mut canvas, app, None) {}
        bytes
    }

    /// The window as the card draws it, read back, with the interface
    /// painted over it as the shared-memory path does.
    fn by_the_card(renderer: &mut Renderer, app: &App) -> Vec<u8> {
        assert!(
            planned(renderer, app, 1),
            "the card draws {:?}",
            app.analysis.drawing()
        );
        app.backdrop.draw_on_card(true);
        paint::prepare_plot(app, 1, None);
        let mut bytes = vec![0; (WIDTH * HEIGHT * 4) as usize];
        while present_once(renderer, app, &mut bytes) {}
        let mut canvas = Canvas::new(&mut bytes, WIDTH, HEIGHT, 1);
        while paint::frame(&mut canvas, app, None) {}
        app.backdrop.draw_on_card(false);
        bytes
    }

    /// The next frame the card draws of the window, read back without the
    /// interface, and whether its picture has more to be worked out.
    fn next_frame(renderer: &mut Renderer, app: &App) -> (Vec<u8>, bool) {
        assert!(planned(renderer, app, 1), "the card draws the picture");
        app.backdrop.draw_on_card(true);
        paint::prepare_plot(app, 1, None);
        let mut bytes = vec![0; (WIDTH * HEIGHT * 4) as usize];
        let refining = present_once(renderer, app, &mut bytes);
        app.backdrop.draw_on_card(false);
        (bytes, refining)
    }

    fn finished(renderer: &mut Renderer, app: &App) -> (Vec<u8>, usize) {
        for frames in 1..10_000 {
            let (bytes, refining) = next_frame(renderer, app);
            if !refining {
                return (bytes, frames);
            }
        }
        panic!("the picture is never finished");
    }

    /// Counts plot pixels differing by >`slack` in any channel (out of compared pixels), sampling
    /// fields at 3px block centers where CPU and GPU evaluate the same point.
    /// Also describes the first differing pixels (plane coords, expression value, both colours) to
    /// tell knife-edges from bugs.
    fn differing(
        app: &App,
        first: &[u8],
        second: &[u8],
        slack: i32,
    ) -> (usize, usize, Vec<String>) {
        let stage = app.layout().stage;
        let mut described = Vec::new();
        let every = if matches!(
            app.analysis.drawing(),
            Some(Drawing::Field | Drawing::Phase)
        ) {
            3
        } else {
            1
        };
        let mut different = 0;
        let mut counted = 0;
        for y in stage.y + 2..stage.bottom() - 2 {
            if (y - stage.y) % every != every / 2 {
                continue;
            }
            for x in stage.x + 2..stage.right() - 2 {
                if (x - stage.x) % every != every / 2 {
                    continue;
                }
                let offset = ((y * WIDTH + x) * 4) as usize;
                counted += 1;
                let apart = (0..3)
                    .map(|channel| {
                        (i32::from(first[offset + channel]) - i32::from(second[offset + channel]))
                            .abs()
                    })
                    .max()
                    .unwrap_or(0);
                if apart > slack {
                    different += 1;
                    if described.len() < 6 {
                        let (across, up) = app
                            .plot_view()
                            .to_content((f64::from(x) + 0.5, f64::from(y) + 0.5));
                        let value = app.analysis.sample(crate::eval::Point::at(across, up));
                        described.push(format!(
                            "({across}, {up}) comes to {value}: {:?} by the processor, {:?} by the card",
                            &first[offset..offset + 3],
                            &second[offset..offset + 3],
                        ));
                    }
                }
            }
        }
        (different, counted, described)
    }

    #[track_caller]
    fn assert_matches_processor(renderer: &mut Renderer, app: &App, denom: usize, context: &str) {
        let processor = by_the_processor(app);
        let card = by_the_card(renderer, app);
        let (different, counted, described) = differing(app, &processor, &card, 3);
        assert!(counted > 2_000, "{context}");
        assert!(different * denom < counted, "{context}: {described:?}");
    }

    /// Verifies GPU and CPU match within rounding across all GPU-supported line types.
    /// A few differing pixels are expected where values sit on discontinuous knife-edges such as
    /// escape boundaries.
    #[test]
    fn the_card_draws_the_picture_the_processor_draws() {
        with_a_card(|renderer| {
            // Single precision tells fewer of an escape's knife edges apart.
            let allowed = match renderer.precision {
                Precision::Double => 100,
                Precision::Single => 20,
            };
            let mut troubles = Vec::new();
            for line in [
                "escape(w^2 - 0.8 + 0.156i, w, z, 100)",
                "escape(w^2 + z, w, 0, 60)",
                "escape(w^2 + x, w, y, 40)",
                "escape(w^2 + y, w, x, 40)",
                "sin(x)*cos(y)",
                "x^(2/3)+y",
                "ln(gamma(30+x))-72+y",
                "x*y - y^3",
                "sum(x^n/n!, n, 0, 8) - y",
                "(z^2 - 1)/(z^2 + 1)",
                "sin(z) + exp(z/3)",
                "sqrt(z) + z^3",
                "abs(z)",
                "sqrt(9 - z*conj(z))",
                // A calm flow ends where it ends whether its steps are the
                // processor's own lengths or the card's equal ones.
                "flow((q, -p), (p, q), (x, y), 0.5, p)",
                "flow((u, -sin p), (p, u), (x, y), 0.5)",
            ] {
                renderer.forget();
                let mut app = window(line);
                if line == "sqrt(9 - z*conj(z))" {
                    // Use dyadic bounds so z*conj(z) is exact and rounding doesn't flip sqrt's
                    // branch cut.
                    app.view = ZoomPan::new(SETUP).showing((16.0, 16.0), (0.0, 0.0));
                }
                if !planned(renderer, &app, 1) {
                    troubles.push(format!(
                        "{line}: the card does not draw {:?}",
                        app.analysis.drawing()
                    ));
                    continue;
                }
                let processor = by_the_processor(&app);
                let card = by_the_card(renderer, &app);
                let (different, counted, described) = differing(&app, &processor, &card, 3);
                assert!(counted > 2_000, "{line}: a plot to compare");
                if different * allowed >= counted {
                    let source = crate::shader::program(&app.analysis, renderer.precision)
                        .map(|program| {
                            let start = program.source.find("\nfn side_0").unwrap_or(0);
                            program.source[start..].to_owned()
                        })
                        .unwrap_or_default();
                    troubles.push(format!(
                        "{line}: {different} of {counted} pixels differ, among them\n{}\n{source}",
                        described.join("\n")
                    ));
                }
            }
            assert!(troubles.is_empty(), "{}", troubles.join("\n\n"));
        });
    }

    #[test]
    fn near_maximum_complex_divisions_draw_finite_quotients_in_both_precisions() {
        with_a_card(|renderer| {
            assert_eq!(
                renderer.precision,
                Precision::Double,
                "the test device supports both precisions"
            );
            for (precision, magnitude) in
                [(Precision::Single, "3e38"), (Precision::Double, "1e308")]
            {
                renderer.precision = precision;
                for quotient in [
                    format!("({magnitude}+{magnitude}i)/({magnitude}+{magnitude}i)"),
                    format!("({magnitude}+{magnitude}i)/(({magnitude}/4)+({magnitude}/4)i)"),
                ] {
                    renderer.forget();
                    // The variable makes this a plotted expression; the i
                    // keeps it on the complex-colour path.
                    let app = window(&format!("{quotient} + z + i"));
                    assert_matches_processor(renderer, &app, 20, &quotient);
                }
            }
        });
    }

    #[test]
    fn a_finished_edit_draws_its_own_line_not_the_one_kept_while_it_was_worked_out() {
        with_a_card(|renderer| {
            let mut app = window("sin(x)*cos(y)");
            let _ = by_the_card(renderer, &app);
            app.hold_work();
            replace_type(&mut app, "x*y - y^3");
            assert!(app.pending.is_some());
            let (_, _) = next_frame(renderer, &app);
            app.resume_work();
            assert!(app.pending.is_none());
            assert_matches_processor(renderer, &app, 100, "after edit");
            app.view = ZoomPan::new(SETUP).showing((8.0, 8.0), (0.5, 0.25));
            assert_matches_processor(renderer, &app, 100, "after move");
        });
    }

    /// Verifies async shared-memory readback: handoff never blocks, at most one frame is in flight,
    /// and finished frames are discarded if the view changed.
    #[test]
    fn a_frame_finished_off_the_window_is_shown_only_while_it_is_still_the_view() {
        with_a_card(|renderer| {
            let (wake, wakes) = wake_channel();
            renderer.wake_with(wake);
            let mut app = window("x*y");
            assert!(
                bridge_frame(renderer, &app).is_none(),
                "handed over, not waited for"
            );
            // The presenter refuses a second frame while one is in flight (which `bridge_frame`
            // fails on), so drawing again hands nothing over.
            // Whether the worker finished in between only decides whether `early` already shows it.
            let early = bridge_frame(renderer, &app);
            assert!(renderer.bridged.is_none() || early.is_none());
            wakes.recv().expect("the frame is finished");
            let mut card = match early {
                Some(card) => card,
                None => {
                    assert!(renderer.bridge_finished());
                    bridge_frame(renderer, &app).expect("the finished picture")
                }
            };
            // One pass draws it whole, so nothing more is out.
            assert!(renderer.bridged.is_none());
            let mut canvas = Canvas::new(&mut card, WIDTH, HEIGHT, 1);
            while paint::frame(&mut canvas, &app, None) {}
            app.backdrop.draw_on_card(false);
            let processor = by_the_processor(&app);
            let (different, counted, described) = differing(&app, &processor, &card, 3);
            assert!(counted > 2_000);
            assert!(different * 100 < counted, "{described:?}");
            app.view = ZoomPan::new(SETUP).showing((8.0, 8.0), (1.0, 1.0));
            assert!(bridge_frame(renderer, &app).is_none());
            // And it moves again before that frame is finished: the frame of
            // the view gone by is dropped, and the current view's handed over.
            app.view = ZoomPan::new(SETUP).showing((4.0, 4.0), (0.5, 0.5));
            wakes.recv().expect("the frame is finished");
            assert!(
                bridge_frame(renderer, &app).is_none(),
                "a picture of a view gone by"
            );
            wakes.recv().expect("the current view's frame is finished");
            assert!(bridge_frame(renderer, &app).is_some());
        });
    }

    #[test]
    fn the_window_goes_on_while_the_cards_worker_holds_a_frame() {
        with_a_card(|renderer| {
            let (wake, wakes) = wake_channel();
            renderer.wake_with(wake);
            let mut app = window("x*y");
            let hold = renderer
                .presenter
                .hold_next_bridge_frame()
                .expect("a worker to hold");
            assert!(
                bridge_frame(renderer, &app).is_none(),
                "handed over, not waited for"
            );
            hold.wait_until_held();
            // A second frame while the first is held hands nothing over: the
            // presenter would refuse it, which `bridge_frame` fails on.
            assert!(!renderer.bridge_finished());
            assert!(bridge_frame(renderer, &app).is_none());
            type_in(&mut app, "+1");
            assert_eq!(app.line.text(), "x*y+1");
            let processor = by_the_processor(&app);
            let stage = app.layout().stage;
            let offset =
                (((stage.y + stage.height / 2) * WIDTH + stage.x + stage.width / 2) * 4) as usize;
            assert_ne!(
                &processor[offset..offset + 3],
                &[0, 0, 0],
                "the plot is painted while the card is held"
            );
            hold.release();
            wakes.recv().expect("the held frame is finished");
            assert!(bridge_frame(renderer, &app).is_none(), "a picture of x*y");
            wakes.recv().expect("the current line's frame is finished");
            assert!(bridge_frame(renderer, &app).is_some());
        });
    }

    /// Putting the card down while its worker holds a frame waits for
    /// nothing: the worker keeps what it needs until it is let go.
    #[test]
    fn putting_the_card_down_while_its_worker_holds_a_frame_waits_for_nothing() {
        with_owned_card(|renderer| {
            let app = window("x*y");
            let card = renderer.as_mut().expect("the test's renderer");
            let hold = card
                .presenter
                .hold_next_bridge_frame()
                .expect("a worker to hold");
            assert!(bridge_frame(card, &app).is_none());
            hold.wait_until_held();
            drop(renderer.take());
            hold.release();
            // The outer fixture joins only after the nonwaiting drop and
            // barrier release, before another card or process teardown.
        });
    }

    #[test]
    fn the_card_draws_a_curve_through_space_where_the_processor_does() {
        with_a_card(|renderer| {
            let mut app = window("(cos t, sin t, t/5), 0 <= t <= 4pi");
            assert_eq!(app.analysis.drawing(), Some(Drawing::Space));
            let processor = by_the_processor(&app);
            let card = by_the_card(renderer, &app);
            let plot = app.space_plot();
            let face = crate::theme::role_plot_background().to_le_bytes();
            let inked = |bytes: &[u8], x: i32, y: i32| {
                let offset = ((y * WIDTH + x) * 4) as usize;
                (0..3).any(|channel| {
                    (i32::from(bytes[offset + channel]) - i32::from(face[channel])).abs() > 40
                })
            };
            let (mut by_processor, mut by_card, mut both) = (0, 0, 0);
            for y in plot.y + 2..plot.bottom() - 2 {
                for x in plot.x + 2..plot.right() - 2 {
                    if inked(&card, x, y) {
                        by_card += 1;
                    }
                    if !inked(&processor, x, y) {
                        continue;
                    }
                    by_processor += 1;
                    let near = (-1..=1)
                        .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
                        .any(|(dx, dy)| inked(&card, x + dx, y + dy));
                    if near {
                        both += 1;
                    }
                }
            }
            assert!(by_processor > 500, "{by_processor} pixels of curve");
            assert!(
                both * 10 >= by_processor * 9,
                "{both} of {by_processor} of the processor's are the card's too"
            );
            assert!(
                by_card * 2 >= by_processor && by_card <= by_processor * 2,
                "{by_card} by the card, {by_processor} by the processor"
            );
            app.orbit.turn((60.0, 20.0));
            assert_ne!(
                by_the_card(renderer, &app),
                card,
                "the turned camera is drawn"
            );
        });
    }

    #[test]
    fn the_card_draws_a_shape_in_space() {
        with_a_card(|renderer| {
            let mut app = window("3d: x^2 + y^2/4 + z^2/9 = 1");
            assert_eq!(app.analysis.drawing(), Some(Drawing::Solid));
            let card = by_the_card(renderer, &app);
            let plot = app.space_plot();
            let pixel = |bytes: &[u8], x: i32, y: i32| {
                let offset = ((y * WIDTH + x) * 4) as usize;
                [bytes[offset], bytes[offset + 1], bytes[offset + 2]]
            };
            let face = crate::theme::role_plot_background().to_le_bytes();
            let middle = pixel(&card, plot.x + plot.width / 2, plot.y + plot.height / 2);
            assert_ne!(middle, [face[0], face[1], face[2]], "the shape is drawn");
            let corner = pixel(&card, plot.x + 3, plot.bottom() - 30);
            assert_eq!(corner, [face[0], face[1], face[2]], "around it is the plot");
            app.orbit.turn((40.0, 15.0));
            assert_ne!(
                by_the_card(renderer, &app),
                card,
                "the turned camera is drawn"
            );
        });
    }

    const BULB: &str = crate::analysis::tests::MANDELBULB;
    /// A smooth shape in space, which has no estimate of its distance.
    const GYROID: &str = "3d(2pi): sin(x) cos(y) + sin(y) cos(z) + sin(z) cos(x)";
    /// The size of the window shapes in space are looked at in: tall enough
    /// for a plot of a few hundred pixels each way.
    const SOLID_WINDOW: (i32, i32) = (720, 1180);

    fn solid_window(line: &str) -> App {
        let mut app = sized_app(SOLID_WINDOW.0, SOLID_WINDOW.1, "");
        if line == BULB {
            for definition in crate::analysis::tests::MANDELBULB_DEFINITIONS {
                crate::test_support::enter(&mut app, definition);
            }
        }
        type_in(&mut app, line);
        assert_eq!(app.analysis.drawing(), Some(Drawing::Solid), "{line}");
        app
    }

    /// Verifies footage mode (`work_out_whole`) blocks on the GPU so each rotated Mandelbulb view
    /// finishes on its first frame with no draft or half-worked bands.
    /// Output must match the final image reached across multiple incremental frames on the CPU
    /// clock.
    #[test]
    fn a_shape_turned_for_footage_is_finished_in_the_first_frame_of_each_view() {
        with_a_card(|renderer| {
            let mut app = solid_window(BULB);
            let views = [(0.0, 0.0), (0.12, 0.0), (0.24, 0.03)];
            // On the machine's clock, kept to a few frames' work rather than
            // paced by the card's clock: each view takes several frames.
            renderer.clock = None;
            assert!(planned(renderer, &app, 1));
            let wanted = renderer.wanted.as_ref().expect("planned");
            let area = device_area(wanted.area, 1);
            let budget = u64::from(area.width)
                * u64::from(area.height)
                * u64::from(SMOOTH)
                * wanted.program.cost
                / 3;
            let mut banded = Vec::new();
            for turn in views {
                app.orbit.turn(turn);
                renderer.frame_work = budget;
                renderer.forget();
                let mut frames = 0;
                let picture = loop {
                    let (bytes, refining) = next_solid_frame(renderer, &app);
                    frames += 1;
                    if !refining {
                        break bytes;
                    }
                };
                assert!(frames > 3, "worked out over {frames} frames");
                banded.push(picture);
            }
            // For footage, from the same view on: one frame each.
            app.orbit.turn((-0.36, -0.03));
            renderer.forget();
            renderer.work_out_whole();
            for (index, turn) in views.into_iter().enumerate() {
                app.orbit.turn(turn);
                assert!(planned(renderer, &app, 1));
                app.backdrop.draw_on_card(true);
                paint::prepare_plot(&app, 1, None);
                let (width, height) = SOLID_WINDOW;
                let stride = width as usize * 4;
                let mut bytes = vec![0; stride * height as usize];
                assert!(renderer
                    .present_whole(
                        (width as u32, height as u32),
                        app.backdrop.magnitude(),
                        SharedMemory::new(&mut bytes, stride),
                    )
                    .expect("the card draws a frame"));
                app.backdrop.draw_on_card(false);
                assert!(
                    renderer
                        .picture
                        .as_ref()
                        .is_some_and(|picture| picture.passes.is_empty()
                            && picture.draft.is_none()),
                    "nothing is left to work out of view {index}"
                );
                let whole = cut_to_plot(&app, &bytes);
                assert!(
                    whole == banded[index],
                    "view {index} is the picture its bands come to"
                );
                if index > 0 {
                    assert!(whole != banded[index - 1], "view {index} is turned");
                }
            }
        });
    }

    fn next_solid_frame(renderer: &mut Renderer, app: &App) -> (Vec<u8>, bool) {
        assert!(planned(renderer, app, 1), "the card draws the shape");
        app.backdrop.draw_on_card(true);
        paint::prepare_plot(app, 1, None);
        let (width, height) = SOLID_WINDOW;
        let stride = width as usize * 4;
        let mut bytes = vec![0; stride * height as usize];
        let refining = renderer
            .present(
                (width as u32, height as u32),
                app.backdrop.magnitude(),
                None,
                Some(SharedMemory::new(&mut bytes, stride)),
            )
            .expect("the card draws a frame");
        app.backdrop.draw_on_card(false);
        (cut_to_plot(app, &bytes), refining)
    }

    fn cut_to_plot(app: &App, bytes: &[u8]) -> Vec<u8> {
        let plot = app.space_plot();
        let mut cut = Vec::with_capacity((plot.width * plot.height * 4) as usize);
        for y in plot.y..plot.bottom() {
            let row = (y * SOLID_WINDOW.0 + plot.x) as usize * 4;
            cut.extend_from_slice(&bytes[row..row + plot.width as usize * 4]);
        }
        cut
    }

    fn solid_picture(renderer: &mut Renderer, app: &App) -> Vec<u8> {
        renderer.forget();
        assert!(planned(renderer, app, 1), "the card draws the shape");
        app.backdrop.draw_on_card(true);
        paint::prepare_plot(app, 1, None);
        let (width, height) = SOLID_WINDOW;
        let stride = width as usize * 4;
        let mut bytes = vec![0; stride * height as usize];
        while renderer
            .present(
                (width as u32, height as u32),
                app.backdrop.magnitude(),
                None,
                Some(SharedMemory::new(&mut bytes, stride)),
            )
            .expect("the card draws a frame")
        {}
        app.backdrop.draw_on_card(false);
        let plot = app.space_plot();
        let mut cut = Vec::with_capacity((plot.width * plot.height * 4) as usize);
        for y in plot.y..plot.bottom() {
            let row = (y * width + plot.x) as usize * 4;
            cut.extend_from_slice(&bytes[row..row + plot.width as usize * 4]);
        }
        seeddesk_app_media::frame_png::keep(&cut, plot.width, plot.height, 1);
        cut
    }

    /// Hand-written classic power-8 Mandelbulb distance estimator (`dr = 8 r^7 dr + 1`, `0.5 *
    /// ln(r) * r / dr`) used as reference ground truth against the auto-derived probe.
    const CLASSIC_BULB: &str = "fn probe(px: R, py: R, pz: R) -> Probe {
    let c = vec3<R>(px, py, pz);
    var z = c;
    var dr = R(1.0);
    var trap = length(z);
    var escaped = false;
    for (var i = 0u; i <= 10u; i = i + 1u) {
        let r = length(z);
        trap = min(trap, r);
        if (r > R(256.0)) {
            escaped = true;
            break;
        }
        if (i == 10u) {
            break;
        }
        let th = acos(z.z / r) * 8.0;
        let ph = atan2(z.y, z.x) * 8.0;
        dr = pow(r, 7.0) * 8.0 * dr + 1.0;
        z = pow(r, 8.0) * vec3<R>(sin(th) * cos(ph), sin(th) * sin(ph), cos(th)) + c;
    }
    let shade = smoothstep(TRAP_DEEPEST, TRAP_LIGHTEST, trap);
    if (!escaped) {
        return Probe(R(-0.5), R(-1.0), shade, vec3<R>(R(0.0)));
    }
    let r = length(z);
    let estimate = R(0.5) * log(r) * r / dr;
    return Probe(estimate, estimate, shade, vec3<R>(R(0.0)));
}
";

    fn classic_bulb_picture(renderer: &mut Renderer) -> Vec<u8> {
        let mut app = solid_window(BULB);
        for program in app.programs.iter_mut().flatten() {
            let mut classic = (**program).clone();
            let start = classic.source.find("fn probe(").expect("a probe");
            let end = start + classic.source[start..].find("\n}\n").expect("its end") + 3;
            classic.source.replace_range(start..end, CLASSIC_BULB);
            *program = std::sync::Arc::new(classic);
        }
        solid_picture(renderer, &app)
    }

    fn drawn(picture: &[u8], plot: Rect) -> Vec<bool> {
        let face = crate::theme::role_plot_background().to_le_bytes();
        picture
            .chunks_exact(4)
            .take((plot.width * plot.height) as usize)
            .map(|pixel| pixel[..3] != face[..3])
            .collect()
    }

    /// Visual quality metrics for a 3D shape: covered pixels (`area`), enclosed background holes,
    /// edge length relative to an equal-area disc (`ragged`),
    /// mean neighbor brightness delta out of 255, and isolated specks (>10% brighter or darker than
    /// all 4 neighbors).
    struct Look {
        area: usize,
        enclosed: usize,
        ragged: f64,
        step: f64,
        specks: usize,
    }

    fn look(picture: &[u8], plot: Rect) -> Look {
        let shape = drawn(picture, plot);
        let (width, height) = (plot.width as usize, plot.height as usize);
        let at = |x: usize, y: usize| y * width + x;
        // The face the plot's edge reaches without crossing the shape.
        let mut open = vec![false; shape.len()];
        let mut waiting: Vec<(usize, usize)> = (0..width)
            .flat_map(|x| [(x, 0), (x, height - 1)])
            .chain((0..height).flat_map(|y| [(0, y), (width - 1, y)]))
            .collect();
        while let Some((x, y)) = waiting.pop() {
            if shape[at(x, y)] || open[at(x, y)] {
                continue;
            }
            open[at(x, y)] = true;
            if x > 0 {
                waiting.push((x - 1, y));
            }
            if x + 1 < width {
                waiting.push((x + 1, y));
            }
            if y > 0 {
                waiting.push((x, y - 1));
            }
            if y + 1 < height {
                waiting.push((x, y + 1));
            }
        }
        let area = shape.iter().filter(|inked| **inked).count();
        let enclosed = (0..shape.len()).filter(|&i| !shape[i] && !open[i]).count();
        let brightness = |i: usize| {
            let pixel = &picture[i * 4..i * 4 + 3];
            0.11 * f64::from(pixel[0]) + 0.59 * f64::from(pixel[1]) + 0.3 * f64::from(pixel[2])
        };
        let (mut edge, mut steps, mut total) = (0_usize, 0_usize, 0.0);
        for y in 0..height - 1 {
            for x in 0..width - 1 {
                for next in [at(x + 1, y), at(x, y + 1)] {
                    let here = at(x, y);
                    if shape[here] != shape[next] {
                        edge += 1;
                    } else if shape[here] {
                        steps += 1;
                        total += (brightness(here) - brightness(next)).abs();
                    }
                }
            }
        }
        let mut specks = 0;
        for y in 1..height - 1 {
            for x in 1..width - 1 {
                let around = [at(x + 1, y), at(x - 1, y), at(x, y + 1), at(x, y - 1)];
                if !shape[at(x, y)] || around.iter().any(|&next| !shape[next]) {
                    continue;
                }
                let here = brightness(at(x, y));
                let differences = around.map(|next| here - brightness(next));
                if differences.iter().all(|&d| d > 25.0) || differences.iter().all(|&d| d < -25.0) {
                    specks += 1;
                }
            }
        }
        // A disc's edge, counted across and down, is four of its diameters.
        let disc = 8.0 * (area as f64 / std::f64::consts::PI).sqrt();
        Look {
            area,
            enclosed,
            ragged: edge as f64 / disc,
            step: total / steps.max(1) as f64,
            specks,
        }
    }

    /// Guards Mandelbulb surface quality (DE stepping within 0.25 sample, gradient normals, 4x
    /// supersampling) and non-DE gyroid rendering.
    /// Equal steps without DE/gradients leave >100 holes, ~3x disc edge, and specks in 10% of
    /// pixels; remaining gaps are true inter-bud gaps.
    #[test]
    fn an_escape_in_space_is_drawn_whole_and_clean() {
        with_a_card(|renderer| {
            let app = solid_window(BULB);
            let plot = app.space_plot();
            let bulb = look(&solid_picture(renderer, &app), plot);
            assert!(bulb.area > 20_000, "{} pixels of Mandelbulb", bulb.area);
            assert!(
                bulb.enclosed * 1_000 <= bulb.area,
                "{} pixels of the face show through it",
                bulb.enclosed
            );
            assert!(bulb.ragged < 1.6, "its edge is {} of a disc's", bulb.ragged);
            assert!(
                bulb.specks * 1_000 < bulb.area * 30,
                "{} specks in {} pixels",
                bulb.specks,
                bulb.area
            );
            let app = solid_window(GYROID);
            let gyroid = look(&solid_picture(renderer, &app), app.space_plot());
            assert!(gyroid.area > 100_000, "{} pixels of gyroid", gyroid.area);
            assert_eq!(gyroid.specks, 0, "the gyroid is smooth");
            assert!(
                gyroid.step < 3.0,
                "neighbouring pixels differ by {}",
                gyroid.step
            );
        });
    }

    /// The calculator's own slopes of the Mandelbulb, worked out from what
    /// was typed, find the same shape as the classic estimate written for
    /// it by hand, to the pixel, and draw it with no more specks.
    #[test]
    fn the_mandelbulb_is_drawn_where_its_classic_estimate_draws_it() {
        with_a_card(|renderer| {
            let app = solid_window(BULB);
            let plot = app.space_plot();
            let own = solid_picture(renderer, &app);
            let classic = classic_bulb_picture(renderer);
            let (mine, theirs) = (drawn(&own, plot), drawn(&classic, plot));
            let agreeing = mine.iter().zip(&theirs).filter(|(a, b)| a == b).count();
            assert!(
                agreeing * 1_000 >= mine.len() * 995,
                "{agreeing} of {} pixels agree",
                mine.len()
            );
            let (own, classic) = (look(&own, plot), look(&classic, plot));
            assert!(
                own.specks <= classic.specks,
                "{} specks against the classic estimate's {}",
                own.specks,
                classic.specks
            );
        });
    }

    /// Verifies GPU ray-hit agreement with CPU pointer hit-testing across DE-leapt (`z^2`), non-DE
    /// uniform-step fallback (`2*z`, linear growth), and Mandelbulb.
    /// On the Mandelbulb, DE finds thin parts that CPU uniform steps miss.
    #[test]
    fn the_card_meets_an_escape_where_the_processor_does() {
        with_a_card(|renderer| {
            for (line, agreeing) in [
                (
                    "3d: escape((a sqrt(a^2 + b^2 + c^2), b sqrt(a^2 + b^2 + c^2), c sqrt(a^2 + b^2 + c^2)), (a, b, c), (x, y, z), 10)",
                    0.995,
                ),
                (
                    "3d(0.25): escape((2a + x, 2b + y, 2c + z), (a, b, c), (x, y, z), 10)",
                    0.995,
                ),
                (BULB, 0.95),
            ] {
                let app = solid_window(line);
                let plot = app.space_plot();
                let shape = drawn(&solid_picture(renderer, &app), plot);
                let card = |x: i32, y: i32| {
                    (0..plot.width).contains(&x)
                        && (0..plot.height).contains(&y)
                        && shape[(y * plot.width + x) as usize]
                };
                let (mut asked, mut agreed, mut met) = (0, 0, 0);
                for y in (2..plot.height - 2).step_by(5) {
                    for x in (2..plot.width - 2).step_by(5) {
                        let at = (
                            f64::from(plot.x + x) + 0.5,
                            f64::from(plot.y + y) + 0.5,
                        );
                        let processor =
                            crate::solid::hit(&app.analysis, &app.orbit, plot, at).is_some();
                        // A pixel either side of the edge may fall either way.
                        let near = (-1..=1)
                            .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
                            .any(|(dx, dy)| card(x + dx, y + dy) == processor);
                        asked += 1;
                        met += usize::from(processor);
                        agreed += usize::from(near);
                    }
                }
                assert!(met > 200, "{line}: the processor meets it {met} times");
                assert!(
                    agreed as f64 >= agreeing * asked as f64,
                    "{line}: {agreed} of {asked} rays agree"
                );
            }
        });
    }

    #[test]
    fn what_the_card_cannot_draw_faithfully_is_left_to_the_processor() {
        with_a_card(|renderer| {
            for line in ["zeta(x) + y", "x^2 + y^2 = 9", "2+2"] {
                renderer.forget();
                assert!(!planned(renderer, &window(line), 1), "{line}");
            }
            renderer.forget();
            let mut app = window("sin(x*y)");
            assert!(planned(renderer, &app, 1));
            // Zoomed so far that one pixel is a millionth of a millionth of
            // the coordinates: no single-precision sine tells them apart.
            app.view = ZoomPan::new(SETUP).showing((1e12, 1e12), (1.0, 1.0));
            assert!(!planned(renderer, &app, 1));
            // An escape needs no sine, and is drawn in double precision there
            // wherever the card has it.
            renderer.forget();
            let mut escape = window("escape(w^2 + z, w, 0, 50)");
            escape.view = app.view.clone();
            assert_eq!(
                planned(renderer, &escape, 1),
                renderer.precision == Precision::Double
            );
        });
    }

    #[test]
    fn a_picture_is_kept_while_only_the_interface_changes() {
        with_a_card(|renderer| {
            let app = window("x*y");
            assert!(planned(renderer, &app, 1));
            app.backdrop.draw_on_card(true);
            paint::prepare_plot(&app, 1, None);
            let mut bytes = vec![0; (WIDTH * HEIGHT * 4) as usize];
            assert!(
                !present_once(renderer, &app, &mut bytes),
                "a field is one pass"
            );
            assert!(renderer
                .picture
                .as_ref()
                .expect("a picture")
                .passes
                .is_empty());
            assert!(planned(renderer, &app, 1));
            assert!(
                !present_once(renderer, &app, &mut bytes),
                "and nothing is left to work out"
            );
        });
    }

    /// Verifies `paced` frame-work budgeting: scales from the last fully-spent frame's GPU time, at
    /// most 2x or 0.5x per step, and never increases after an unspent budget.
    #[test]
    fn each_frame_works_out_as_much_as_the_card_finishes_in_a_few_milliseconds() {
        use super::{paced, FRAME_TIME, FRAME_WORK, LEAST_FRAME_WORK, MOST_FRAME_WORK};
        let aim = FRAME_TIME;
        for (budget, spent, used, target, expected) in [
            (FRAME_WORK, aim / 4.0, true, aim, FRAME_WORK * 2),
            (FRAME_WORK, aim * 1.25, true, aim, FRAME_WORK * 4 / 5),
            (FRAME_WORK, aim * 10.0, true, aim, FRAME_WORK / 2),
            (FRAME_WORK, aim / 4.0, false, aim, FRAME_WORK),
            (FRAME_WORK, f64::NAN, true, aim, FRAME_WORK),
            (MOST_FRAME_WORK, 1.0, true, aim, MOST_FRAME_WORK),
            (LEAST_FRAME_WORK, 1e12, true, aim, LEAST_FRAME_WORK),
            // A frame that took as long as a longer aim allows is given the same again.
            (FRAME_WORK, aim * 2.0, true, aim * 2.0, FRAME_WORK),
        ] {
            assert_eq!(paced(budget, (spent, used), target), expected);
        }
    }

    /// Verifies `steadied` refresh-time pacing: decreases on late frames, ramps up on on-time
    /// frames to a refresh-rate-dependent share, and floors at `LEAST_FRAME_TIME`.
    #[test]
    fn a_picture_takes_as_much_of_each_refresh_as_still_keeps_the_frames_on_time() {
        use super::{steadied, FRAME_TIME, LEAST_FRAME_TIME, MOST_FRAME_TIME};
        use std::time::Duration;
        let fast = Some(Duration::from_micros(6_944));
        let slow = Some(Duration::from_micros(16_667));
        let on_time = Some(Duration::from_micros(7_000));
        let late = Some(Duration::from_micros(13_900));
        assert!(steadied(FRAME_TIME, on_time, fast) > FRAME_TIME);
        assert!(steadied(FRAME_TIME, late, fast) < FRAME_TIME);
        assert_eq!(steadied(FRAME_TIME, None, fast), FRAME_TIME);
        let aim = (0..200).fold(FRAME_TIME, |a, _| steadied(a, on_time, fast));
        assert!(aim > FRAME_TIME && aim < 6_944_000.0 * 0.75, "{aim}");
        let sixty = (0..200).fold(FRAME_TIME, |a, _| {
            steadied(a, Some(Duration::from_micros(16_700)), slow)
        });
        assert!(sixty > aim && sixty <= MOST_FRAME_TIME, "{sixty}");
        let low = (0..200).fold(aim, |a, _| steadied(a, late, fast));
        assert_eq!(low, LEAST_FRAME_TIME);
        // Without a known refresh, every frame is given what any display is.
        assert_eq!(steadied(MOST_FRAME_TIME, on_time, None), FRAME_TIME);
    }

    #[test]
    fn a_dragged_picture_is_drafted_whole_and_then_worked_out() {
        with_a_card(|renderer| {
            let mut app = window("escape(w^2 - 0.8 + 0.156i, w, z, 100)");
            let (at_once, frames) = finished(renderer, &app);
            assert_eq!(frames, 1, "this window's picture fits in one frame");
            // Frames that work out a fifth of a sample a pixel each, kept so
            // rather than paced by the card's clock.
            renderer.clock = None;
            let wanted = renderer.wanted.as_ref().expect("planned");
            let area = device_area(wanted.area, 1);
            renderer.frame_work =
                u64::from(area.width) * u64::from(area.height) * wanted.program.cost / 5;
            renderer.forget();
            let (banded, frames) = finished(renderer, &app);
            assert!(frames > 5, "worked out over {frames} frames");
            assert!(
                banded == at_once,
                "worked out a band at a time over its draft, the picture is the one worked out at once"
            );

            let placed = app.plot_view();
            assert!(app.view.pan_by(&placed, 0.0, -f64::from(area.height) / 4.0));
            let (dragged, refining) = next_frame(renderer, &app);
            assert!(refining, "a draft is not the finished picture");
            renderer.forget();
            let (fresh, _) = next_frame(renderer, &app);
            assert!(
                dragged == fresh,
                "the frame after a drag keeps nothing of the view before it"
            );
            // The draft's blocks are not the finished picture's pixels, but
            // a picture of the moved view all the same: far nearer to it than
            // the view before the drag is.
            let (moved, _) = finished(renderer, &app);
            let (different, counted, described) = differing(&app, &moved, &dragged, 48);
            let (before, _, _) = differing(&app, &moved, &banded, 48);
            assert!(
                different * 2 < before,
                "the draft is a picture of the moved view: {different} of {counted} pixels differ, \
                 and {before} between the view before and after the drag; among them\n{}",
                described.join("\n")
            );
        });
    }

    #[test]
    fn a_draft_is_as_fine_as_one_frame_allows() {
        for (budget, expected) in [
            (10_000, None),
            (3_000, Some((50, 25))),
            (2_000, Some((34, 17))),
            (1, Some((1, 1))),
            (0, Some((1, 1))),
        ] {
            assert_eq!(draft_blocks((100, 50), 2, budget), expected, "{budget}");
        }
        // An escape of three hundred steps over most of a 4K screen is
        // drafted in blocks of three, in less than one frame's work.
        let (across, down) = draft_blocks((3_600, 1_900), 330, super::FRAME_WORK).expect("a draft");
        assert_eq!((across, down), (1_200, 634));
    }

    #[test]
    fn a_long_field_is_drafted_on_a_large_screen_rather_than_drawn_at_once() {
        let short = crate::shader::program(&analyse("x*y"), Precision::Double).expect("a field");
        assert_eq!(
            draft_blocks((3_840, 2_160), short.cost, super::FRAME_WORK),
            None
        );
        let line = vec!["x*y"; 1000].join("+");
        let long =
            crate::shader::program(&analyse(&line), Precision::Double).expect("a long field");
        assert!(
            draft_blocks((3_840, 2_160), long.cost, super::FRAME_WORK).is_some(),
            "four thousand parts a pixel over 4K are more than one frame's work"
        );
    }

    /// The wash laid under a transparent interface is what the shell's
    /// dimming makes of an opaque pixel, and that dimming leaves the wash
    /// alone; an opaque pixel of the interface takes none of it.
    #[test]
    fn the_settling_wash_dims_the_picture_as_the_shell_dims_a_frame() {
        let mut bytes = vec![0u8; 3 * 4];
        bytes[8..12].copy_from_slice(&[10, 20, 30, 255]);
        super::wash_settling(
            &mut bytes,
            12,
            seeddesk_app_gpu::layer::Area::new(0, 0, 3, 1),
        );
        assert_eq!(&bytes[..4], &super::settling_wash());
        assert_eq!(&bytes[8..12], &[10, 20, 30, 255]);
        let mut washed = super::settling_wash();
        // The shell's own rule, applied to the wash.
        let neutral = u16::from(washed[3]) * 28 / 255;
        for channel in &mut washed[..3] {
            *channel = ((u16::from(*channel) + neutral) / 2) as u8;
        }
        assert_eq!(washed, super::settling_wash());
        // Over a picture, the washed pixel lands where the shell would have
        // dimmed the picture itself: half of it and fourteen.
        let picture = 200.0_f64;
        let alpha = f64::from(super::settling_wash()[3]) / 255.0;
        let over = f64::from(super::settling_wash()[0]) + picture * (1.0 - alpha);
        assert!((over - (picture + 28.0) / 2.0).abs() < 1.0, "{over}");
    }

    #[test]
    fn single_precision_places_a_wide_view_and_not_a_fine_one() {
        let area = Rect::new(0, 0, 400, 400);
        let wide = ZoomPan::new(SETUP)
            .showing((100.0, 100.0), (0.0, 0.0))
            .place(area, None);
        assert!(single_precision_places(&wide, area, 2));
        let fine = ZoomPan::new(SETUP)
            .showing((1e9, 1e9), (-0.75, 0.1))
            .place(area, None);
        assert!(!single_precision_places(&fine, area, 1));
        // The plane counts upwards while the window counts down.
        assert_eq!(super::signed_down_scale(&wide), -100.0);
    }
}
