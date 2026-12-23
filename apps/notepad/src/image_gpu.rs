//! The GPU and the fallback take the same pixel coordinates. Quantizing
//! them once here keeps the inspector and high zoom exact on both paths.
use crate::image_diff::{delta, Image, Pair};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_gpu::{checked, wgpu, Offscreen, Options};
use seeddesk_app_storage::memory;
use seeddesk_app_widgets::zoom_pan::Placed;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    Split,
    Wipe,
    Blend,
    Difference,
    Before,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Scene {
    pub area: Rect,
    pub first: Placed,
    pub second: Placed,
    pub mode: Mode,
    pub cut: i32,
    pub opacity: u32,
    pub tolerance: u8,
    pub background: [u32; 2],
    pub surround: u32,
    pub scale: i32,
}

impl Scene {
    /// The side drawn at column `x`.
    fn side(&self, x: i32) -> Placed {
        if x >= self.second.area.x {
            self.second
        } else {
            self.first
        }
    }
    /// The pixel of the pictures a point of the area stands on.
    pub fn point(&self, x: i32, y: i32) -> (i32, i32) {
        let (x, y) = self
            .side(x)
            .to_content((f64::from(x) + 0.5, f64::from(y) + 0.5));
        (x.floor() as i32, y.floor() as i32)
    }
    /// Where each column and row of the area looks in the pictures: the columns, then the rows,
    /// then how far each stands towards the pixel after it, out of [`WHOLE`]. A picture drawn at
    /// its size or larger shows its exact pixels; one drawn smaller mixes the two nearest.
    fn maps(&self) -> Vec<u32> {
        let a = self.area;
        let sample = |at: f64, scale: f64| {
            // Zooming out and in again may end a rounding error below the actual size.
            if scale > 0.999_999 {
                return (at.floor() as i32 as u32, 0);
            }
            let at = at - 0.5;
            let first = at.floor();
            let towards = ((at - first) * f64::from(WHOLE)).round() as u32;
            (first as i32 as u32, towards)
        };
        let across = (a.x..a.right()).map(|x| {
            let view = self.side(x);
            let at = view.to_content((f64::from(x) + 0.5, f64::from(a.y) + 0.5));
            sample(at.0, view.scale().0)
        });
        let down = (a.y..a.bottom()).map(|y| {
            let view = self.side(a.x);
            let at = view.to_content((f64::from(a.x) + 0.5, f64::from(y) + 0.5));
            sample(at.1, view.scale().1)
        });
        let (mut map, towards): (Vec<u32>, Vec<u32>) = across.chain(down).unzip();
        map.extend(towards);
        map
    }
}

/// All of the way from one pixel to the next.
const WHOLE: u32 = 256;

// The comparison's false colours describe image content.
const CHANGED: u32 = 0xffff_3388; // theme-ratchet: content
const ADDED: u32 = 0xff28_d6ab; // theme-ratchet: content
const REMOVED: u32 = 0xffff_963b; // theme-ratchet: content
const BLACK: u32 = 0xff00_0000; // theme-ratchet: content

fn mix(a: u32, b: u32, t: u32) -> u32 {
    let channel = |shift: u32| {
        (((a >> shift & 255) * (255 - t) + (b >> shift & 255) * t + 127) / 255) << shift
    };
    BLACK | channel(0) | channel(8) | channel(16)
}

/// Four colours, mixed by how far the point stands towards the second column and the second row.
/// The sum is exact, so the shader rounds it the same way.
fn between(corners: [u32; 4], across: u32, down: u32) -> u32 {
    let weights = [
        (WHOLE - across) * (WHOLE - down),
        across * (WHOLE - down),
        (WHOLE - across) * down,
        across * down,
    ];
    let channel = |shift: u32| {
        let sum: u32 = std::iter::zip(corners, weights)
            .map(|(colour, weight)| (colour >> shift & 255) * weight)
            .sum();
        ((sum + WHOLE * WHOLE / 2) / (WHOLE * WHOLE)) << shift
    };
    BLACK | channel(0) | channel(8) | channel(16)
}

fn software(scene: Scene, pair: &Pair, map: &[u32], bytes: &mut [u8]) {
    let w = scene.area.width as usize;
    let lines = scene.area.height as usize;
    let (places, towards) = map.split_at(w + lines);
    let tile = (scene.scale * 10) as usize;
    for (y, line) in bytes.chunks_exact_mut(w * 4).enumerate() {
        let (sy, down) = (places[w + y] as i32, towards[w + y]);
        for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
            let (sx, across) = (places[x] as i32, towards[x]);
            let local = if scene.mode == Mode::Split && x >= scene.cut as usize {
                x - scene.cut as usize
            } else {
                x
            };
            let ground = scene.background[(local / tile + y / tile) % 2];
            let first = (x as i32) < scene.cut;
            let colour = |dx, dy| composed(&scene, pair, ground, first, (sx + dx, sy + dy));
            let colour = if across == 0 && down == 0 {
                colour(0, 0)
            } else {
                between(
                    [colour(0, 0), colour(1, 0), colour(0, 1), colour(1, 1)],
                    across,
                    down,
                )
            };
            pixel.copy_from_slice(&colour.to_le_bytes());
        }
    }
}

/// What the view shows of one pixel of the pictures, over the colour behind it.
fn composed(scene: &Scene, pair: &Pair, ground: u32, first: bool, (x, y): (i32, i32)) -> u32 {
    let a = pair.left.as_ref().and_then(|im| im.at(x, y));
    let b = pair.right.as_ref().and_then(|im| im.at(x, y));
    let show = |p: Option<u32>| p.map_or(scene.surround, |c| mix(ground, c, c >> 24));
    match scene.mode {
        Mode::Split | Mode::Wipe => show(if first { a } else { b }),
        Mode::Before => show(a),
        Mode::Blend => mix(show(a), show(b), scene.opacity),
        Mode::Difference => match (a, b) {
            (Some(a), Some(b)) if delta(a, b) > scene.tolerance => CHANGED,
            (Some(_), Some(_)) => mix(BLACK, show(b), 70),
            (Some(_), None) => REMOVED,
            (None, Some(_)) => ADDED,
            _ => scene.surround,
        },
    }
}

const SHADER: &str = r#"
@group(0) @binding(0) var<storage,read> old:array<u32>;
@group(0) @binding(1) var<storage,read> now:array<u32>;
@group(0) @binding(2) var<storage,read> p:array<u32>;
@group(0) @binding(3) var<storage,read_write> pixels:array<u32>;

fn channels(c:u32)->vec4u {
    return (vec4u(c) >> vec4u(0,8,16,24)) & vec4u(255);
}
fn blend(a:u32,b:u32,t:u32)->u32 {
    let v=(channels(a)*(255u-t)+channels(b)*t+vec4u(127))/255u;
    return 0xff000000u | v.x | (v.y << 8u) | (v.z << 16u);
}
fn composed(x:u32,y:u32,ground:u32,first:bool)->u32 {
    let left=x<p[2] && y<p[3];
    let right=x<p[4] && y<p[5];
    var a=p[9];
    var b=p[9];
    var raw_a=0u;
    var raw_b=0u;
    if (left) {raw_a=old[y*p[2]+x];a=blend(ground,raw_a,raw_a>>24u);}
    if (right) {raw_b=now[y*p[4]+x];b=blend(ground,raw_b,raw_b>>24u);}
    switch p[6] {
        case 2u: {return blend(a,b,p[8]);}
        case 3u: {
            if (left && right) {
                let diff=abs(vec4i(channels(raw_a))-vec4i(channels(raw_b)));
                return select(blend(0xff000000u,b,70u), p[13], any(diff>vec4i(i32(p[16]))));
            }
            if (left) {return p[15];}
            if (right) {return p[14];}
            return p[9];
        }
        case 4u: {return a;}
        default: {return select(b,a,first);}
    }
}
@compute @workgroup_size(8,8)
fn compose(@builtin(global_invocation_id) pos:vec3u) {
    if (pos.x>=p[0] || pos.y>=p[1]) {return;}
    let x=p[17u+pos.x];
    let y=p[17u+p[0]+pos.y];
    let across=p[17u+p[0]+p[1]+pos.x];
    let down=p[17u+2u*p[0]+p[1]+pos.y];
    let local_x=select(pos.x,pos.x-p[7],p[6]==0u && pos.x>=p[7]);
    let ground=p[10u+((local_x/p[12]+pos.y/p[12])%2u)];
    let first=pos.x<p[7];
    var out=composed(x,y,ground,first);
    if (across!=0u || down!=0u) {
        let sum=channels(out)*((256u-across)*(256u-down))
            +channels(composed(x+1u,y,ground,first))*(across*(256u-down))
            +channels(composed(x,y+1u,ground,first))*((256u-across)*down)
            +channels(composed(x+1u,y+1u,ground,first))*(across*down);
        let v=(sum+vec4u(32768u))/65536u;
        out=0xff000000u | v.x | (v.y << 8u) | (v.z << 16u);
    }
    pixels[pos.y*p[0]+pos.x]=out;
}
"#;

struct Program {
    gpu: Offscreen,
    pipeline: wgpu::ComputePipeline,
}
impl Program {
    fn new(gpu: Offscreen) -> Result<Self, String> {
        let device = gpu.device();
        let label = Some("Notepad picture comparison");
        let pipeline = checked(device, || {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label,
                source: wgpu::ShaderSource::Wgsl(SHADER.into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label,
                layout: None,
                module: &shader,
                entry_point: Some("compose"),
                compilation_options: Default::default(),
                cache: None,
            })
        })?;
        Ok(Self { gpu, pipeline })
    }
}

pub struct Renderer {
    program: Arc<Program>,
    images: [wgpu::Buffer; 2],
    /// What the last view was composed through, kept for the next one of its size: moving a
    /// picture about draws many of those one after the other.
    target: Mutex<Option<Target>>,
    #[cfg(test)]
    targets_made: std::sync::atomic::AtomicUsize,
}

/// The buffers one size of view is composed and read back through, bound to the pictures.
struct Target {
    /// How wide and tall the view is, which is how long every one of these is.
    size: (u32, u32),
    params: wgpu::Buffer,
    out: wgpu::Buffer,
    read: wgpu::Buffer,
    group: wgpu::BindGroup,
}

/// The numbers a view's parameters begin with, before where its columns and rows look.
const HEAD: usize = 17;

fn upload(device: &wgpu::Device, words: &[u32]) -> Option<wgpu::Buffer> {
    let size = std::mem::size_of_val(words).max(4) as u64;
    if size > device.limits().max_storage_buffer_binding_size {
        return None;
    }
    let buffer = checked(device, || {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: true,
        })
    })
    .ok()?;
    {
        let mut data = buffer.slice(..).get_mapped_range_mut().ok()?;
        for (i, word) in words.iter().enumerate() {
            data.slice(i * 4..i * 4 + 4)
                .copy_from_slice(&word.to_le_bytes());
        }
    }
    buffer.unmap();
    Some(buffer)
}

impl Renderer {
    fn new(pair: &Pair, program: &Arc<Program>) -> Option<Self> {
        let image = |side: &Option<Image>| {
            upload(
                program.gpu.device(),
                side.as_ref().map_or(&[], |im| im.pixels.pixels()),
            )
        };
        Some(Self {
            program: program.clone(),
            images: [image(&pair.left)?, image(&pair.right)?],
            target: Mutex::new(None),
            #[cfg(test)]
            targets_made: Default::default(),
        })
    }
    fn make_target(&self, (w, h): (u32, u32)) -> Option<Target> {
        use wgpu::BufferUsages as Use;
        let device = self.program.gpu.device();
        let limit = device.limits().max_storage_buffer_binding_size;
        let pixels = u64::from(w) * u64::from(h) * 4;
        // A place and a share towards the next one, for every column and every row.
        let params = (HEAD as u64 + 2 * (u64::from(w) + u64::from(h))) * 4;
        if pixels > limit || params > limit {
            return None;
        }
        #[cfg(test)]
        self.targets_made
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        checked(device, || {
            let buffer = |size, usage| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size,
                    usage,
                    mapped_at_creation: false,
                })
            };
            let params = buffer(params, Use::STORAGE | Use::COPY_DST);
            let out = buffer(pixels, Use::STORAGE | Use::COPY_SRC);
            let read = buffer(pixels, Use::COPY_DST | Use::MAP_READ);
            let entries = [&self.images[0], &self.images[1], &params, &out];
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.program.pipeline.get_bind_group_layout(0),
                entries: &std::array::from_fn::<_, 4, _>(|i| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: entries[i].as_entire_binding(),
                }),
            });
            Target {
                size: (w, h),
                params,
                out,
                read,
                group,
            }
        })
        .ok()
    }
    fn render(&self, pair: &Pair, scene: Scene, map: &[u32], target: &mut [u8]) -> Option<()> {
        let gpu = &self.program.gpu;
        let device = gpu.device();
        let size = target.len() as u64;
        let dims = |side: &Option<Image>| side.as_ref().map_or((0, 0), Image::size);
        let (a, b) = dims(&pair.left);
        let (c, d) = dims(&pair.right);
        let (w, h) = (scene.area.width as u32, scene.area.height as u32);
        // Taken out, and put back only once it has served: whatever goes wrong on the way leaves
        // buffers in no known state, and the next view makes its own.
        let mut kept = self.target.lock().unwrap_or_else(PoisonError::into_inner);
        let buffers = match kept.take().filter(|kept| kept.size == (w, h)) {
            Some(buffers) => buffers,
            None => self.make_target((w, h))?,
        };
        let head: [u32; HEAD] = [
            w,
            h,
            a as u32,
            b as u32,
            c as u32,
            d as u32,
            scene.mode as u32,
            scene.cut as u32,
            scene.opacity,
            scene.surround,
            scene.background[0],
            scene.background[1],
            scene.scale as u32 * 10,
            CHANGED,
            ADDED,
            REMOVED,
            u32::from(scene.tolerance),
        ];
        let params: Vec<u8> = head
            .iter()
            .chain(map)
            .flat_map(|word| word.to_le_bytes())
            .collect();
        if params.len() as u64 != buffers.params.size() || size != buffers.out.size() {
            return None;
        }
        let submission = checked(device, || {
            gpu.queue().write_buffer(&buffers.params, 0, &params);
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.program.pipeline);
                pass.set_bind_group(0, &buffers.group, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
            }
            encoder.copy_buffer_to_buffer(&buffers.out, 0, &buffers.read, 0, size);
            gpu.queue().submit([encoder.finish()])
        })
        .ok()?;
        let slice = buffers.read.slice(..);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .ok()?;
        rx.try_recv().ok()?.ok()?;
        target.copy_from_slice(&slice.get_mapped_range().ok()?);
        buffers.read.unmap();
        *kept = Some(buffers);
        Some(())
    }
}

pub struct Frame {
    pub scene: Scene,
    pub bytes: Vec<u8>,
}

/// `bytes` is a frame no longer shown, whose memory this one is drawn into when it is of the same
/// size; an empty one otherwise.
pub fn render(
    pair: Arc<Pair>,
    scene: Scene,
    cache: &OnceLock<Option<Renderer>>,
    mut bytes: Vec<u8>,
) -> Result<Frame, String> {
    let length = scene.area.width as usize * scene.area.height as usize * 4;
    if bytes.len() != length {
        bytes = Vec::new();
        memory::reserve(&mut bytes, length, None).map_err(|e| e.to_string())?;
        bytes.resize(length, 0);
    }
    let map = scene.maps();
    // Keep small views cheap. The device belongs to this viewer process,
    // uploaded pixels to one open revision only.
    let accelerated = length >= 1024 * 1024
        && cache
            .get_or_init(|| {
                static PROGRAM: OnceLock<Option<Arc<Program>>> = OnceLock::new();
                let program = PROGRAM.get_or_init(|| {
                    Program::new(Offscreen::new(Options::new("Notepad")).ok()?)
                        .ok()
                        .map(Arc::new)
                });
                Renderer::new(&pair, program.as_ref()?)
            })
            .as_ref()
            .is_some_and(|gpu| gpu.render(&pair, scene, &map, &mut bytes).is_some());
    if !accelerated {
        software(scene, &pair, &map, &mut bytes);
    }
    Ok(Frame { scene, bytes })
}

/// Views of one size share their buffers, a view of another makes its own, and no view shows
/// anything of the one before it.
#[test]
fn a_renderer_keeps_its_buffers_while_the_view_keeps_its_size() {
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    let gpu = Offscreen::for_test(Options::new("Notepad comparison test")).expect("test adapter");
    let program = Arc::new(Program::new(gpu).unwrap());
    let noise = |seed: u32| -> Vec<u32> {
        (0..31 * 17)
            .map(|i: u32| (i + seed).wrapping_mul(0x9e37_79b1).rotate_left(9))
            .collect()
    };
    let pair = Pair {
        left: crate::image_diff::sample(31, &noise(0)),
        right: crate::image_diff::sample(31, &noise(7)),
        same_file: false,
    };
    let renderer = Renderer::new(&pair, &program).unwrap();
    let made = || {
        renderer
            .targets_made
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    // Dragging about, resizing, and dragging about again at the new size, then back at the first.
    for ((width, height), at, opacity, expected) in [
        ((24, 16), (0., 0.), 10, 1),
        ((24, 16), (3.5, 1.25), 200, 1),
        ((24, 16), (-2., 4.), 90, 1),
        ((33, 9), (0., 0.), 90, 2),
        ((33, 9), (5., 2.), 30, 2),
        // As many pixels as before, laid out another way.
        ((9, 33), (5., 2.), 30, 3),
        ((24, 16), (0., 0.), 10, 4),
    ] {
        let area = Rect::new(2, 3, width, height);
        let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 16.))
            .showing((0.8, 0.8), at)
            .place(area, None);
        for mode in [Mode::Blend, Mode::Wipe, Mode::Difference] {
            let scene = Scene {
                area,
                first: placed,
                second: placed,
                mode,
                cut: width / 2,
                opacity,
                tolerance: 1,
                background: [BLACK, ADDED],
                surround: REMOVED,
                scale: 1,
            };
            let map = scene.maps();
            let mut expected_pixels = vec![0; (width * height * 4) as usize];
            let mut drawn = vec![0xa5; expected_pixels.len()];
            software(scene, &pair, &map, &mut expected_pixels);
            renderer
                .render(&pair, scene, &map, &mut drawn)
                .expect("shader ran");
            assert!(drawn == expected_pixels, "{width}x{height} at {at:?}");
            assert_eq!(made(), expected, "{width}x{height} at {at:?}");
        }
    }
}

/// The frame a view replaces is the memory of the next one of its size.
#[test]
fn a_frame_of_the_same_size_is_drawn_into_the_one_it_replaces() {
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    let pair = Arc::new(Pair {
        left: crate::image_diff::sample(4, &[0xff11_2233; 16]),
        right: None,
        same_file: false,
    });
    let draw = |width: i32, bytes: Vec<u8>| {
        let area = Rect::new(0, 0, width, 6);
        let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 16.)).place(area, None);
        let scene = Scene {
            area,
            first: placed,
            second: placed,
            mode: Mode::Before,
            cut: 0,
            opacity: 0,
            tolerance: 0,
            background: [BLACK; 2],
            surround: REMOVED,
            scale: 1,
        };
        render(pair.clone(), scene, &OnceLock::new(), bytes)
            .expect("a small frame")
            .bytes
    };
    let first = draw(8, Vec::new());
    let (memory, shown) = (first.as_ptr(), first.clone());
    let second = draw(8, first);
    assert_eq!(second.as_ptr(), memory);
    assert!(second == shown);
    assert!(draw(5, second) == draw(5, Vec::new()));
}

#[test]
fn image_gpu_matches_software_for_alpha_threshold_and_missing_pixels() {
    use crate::image_diff::sample;
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    let gpu = Offscreen::for_test(Options::new("Notepad comparison test")).expect("test adapter");
    let program = Arc::new(Program::new(gpu).unwrap());
    let small = Pair {
        left: sample(3, &[0, 0x44112233, 2]),
        right: sample(2, &[0x01000000, 0x46112233, 0, 1]),
        same_file: false,
    };
    // Every channel and every alpha, in pictures that differ in size and in some pixels.
    let noise = |seed: u32, count: u32| -> Vec<u32> {
        (0..count)
            .map(|i| {
                (i * 7 + seed * (i % 5 / 4))
                    .wrapping_mul(0x9e37_79b1)
                    .rotate_left(9)
            })
            .collect()
    };
    let large = Pair {
        left: sample(41, &noise(0, 41 * 23)),
        right: sample(37, &noise(3, 37 * 29)),
        same_file: false,
    };
    let area = Rect::new(5, 8, 19, 10);
    for (pair, scale, at) in [
        (&small, 1., (0., 0.)),
        (&large, 0.37, (-2.3, -1.7)),
        (&large, 0.5, (0., 0.)),
        (&large, 0.93, (25.1, 17.6)),
        (&large, 1., (3.4, 2.6)),
        (&large, 3.3, (30.2, 19.9)),
    ] {
        let renderer = Renderer::new(pair, &program).unwrap();
        let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 16.))
            .showing((scale, scale), at)
            .place(area, None);
        for mode in [
            Mode::Split,
            Mode::Wipe,
            Mode::Blend,
            Mode::Difference,
            Mode::Before,
        ] {
            let scene = Scene {
                area,
                first: placed,
                second: placed,
                mode,
                cut: if scale == 1. { 1 } else { 9 },
                opacity: 119,
                tolerance: 1,
                background: [BLACK, ADDED],
                surround: REMOVED,
                scale: 1,
            };
            let map = scene.maps();
            let mixes = map[29..].iter().any(|towards| *towards != 0);
            assert_eq!(mixes, scale < 1., "{scale}");
            let mut expected = vec![0; 19 * 10 * 4];
            let mut drawn = expected.clone();
            software(scene, pair, &map, &mut expected);
            renderer
                .render(pair, scene, &map, &mut drawn)
                .expect("shader ran");
            assert!(drawn == expected, "the shader differs at {scale}");
            if mode == Mode::Difference && std::ptr::eq(pair, &small) {
                assert_eq!(&drawn[4..8], &CHANGED.to_le_bytes());
                assert_eq!(&drawn[19 * 4..20 * 4], &ADDED.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
fn drawn(scene: Scene, pair: &Pair) -> Vec<u32> {
    let mut bytes = vec![0; (scene.area.width * scene.area.height * 4) as usize];
    software(scene, pair, &scene.maps(), &mut bytes);
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| u32::from_le_bytes(*pixel))
        .collect()
}

/// Lines one pixel wide, black and white in turn, drawn from the left of a view `width` wide.
#[cfg(test)]
fn lines(scale: f64, width: i32) -> Vec<u32> {
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    let lines = [BLACK, 0xffff_ffff].repeat(64); // theme-ratchet: content
    let pair = Pair {
        left: crate::image_diff::sample(16, &lines),
        right: None,
        same_file: false,
    };
    let area = Rect::new(3, 4, width, 1);
    let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 16.))
        .showing((scale, scale), (0., 1.))
        .place(area, None);
    drawn(
        Scene {
            area,
            first: placed,
            second: placed,
            mode: Mode::Before,
            cut: 0,
            opacity: 0,
            tolerance: 0,
            background: [BLACK; 2],
            surround: REMOVED,
            scale: 1,
        },
        &pair,
    )
}

#[test]
fn a_picture_drawn_smaller_keeps_its_thin_lines() {
    // Every point stands between a black line and a white one.
    assert_eq!(lines(0.5, 8), [0xff80_8080; 8]);
}

#[test]
fn a_picture_drawn_at_its_size_or_larger_keeps_its_exact_pixels() {
    let (black, white) = (BLACK, 0xffff_ffff);
    assert_eq!(lines(1., 4), [black, white, black, white]);
    assert_eq!(lines(2., 6), [black, black, white, white, black, black]);
}
