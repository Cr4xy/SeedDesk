//! The GPU and the fallback take the same pixel coordinates. Quantizing
//! them once here keeps the inspector and high zoom exact on both paths.
use crate::image_diff::{delta, Image, Pair};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_gpu::{checked, wgpu, Offscreen, Options};
use seeddesk_app_storage::memory;
use seeddesk_app_widgets::zoom_pan::Placed;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    Split,
    Wipe,
    Blend,
    Difference,
    Before,
    After,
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
    pub fn point(&self, x: i32, y: i32) -> (i32, i32) {
        let view = if x >= self.second.area.x {
            self.second
        } else {
            self.first
        };
        let (x, y) = view.to_content((f64::from(x) + 0.5, f64::from(y) + 0.5));
        (x.floor() as i32, y.floor() as i32)
    }
    fn maps(&self) -> Vec<u32> {
        let a = self.area;
        (a.x..a.right())
            .map(|x| self.point(x, a.y).0 as u32)
            .chain((a.y..a.bottom()).map(|y| self.point(a.x, y).1 as u32))
            .collect()
    }
}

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

fn software(scene: Scene, pair: &Pair, map: &[u32], bytes: &mut [u8]) {
    let w = scene.area.width as usize;
    let tile = (scene.scale * 10) as usize;
    for (y, line) in bytes.chunks_exact_mut(w * 4).enumerate() {
        let sy = map[w + y] as i32;
        for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
            let sx = map[x] as i32;
            let a = pair.left.as_ref().and_then(|im| im.at(sx, sy));
            let b = pair.right.as_ref().and_then(|im| im.at(sx, sy));
            let local = if scene.mode == Mode::Split && x >= scene.cut as usize {
                x - scene.cut as usize
            } else {
                x
            };
            let ground = scene.background[(local / tile + y / tile) % 2];
            let show = |p: Option<u32>| p.map_or(scene.surround, |c| mix(ground, c, c >> 24));
            let colour = match scene.mode {
                Mode::Split | Mode::Wipe => {
                    if (x as i32) < scene.cut {
                        show(a)
                    } else {
                        show(b)
                    }
                }
                Mode::Before => show(a),
                Mode::After => show(b),
                Mode::Blend => mix(show(a), show(b), scene.opacity),
                Mode::Difference => match (a, b) {
                    (Some(a), Some(b)) if delta(a, b) > scene.tolerance => CHANGED,
                    (Some(_), Some(_)) => mix(BLACK, show(b), 70),
                    (Some(_), None) => REMOVED,
                    (None, Some(_)) => ADDED,
                    _ => scene.surround,
                },
            };
            pixel.copy_from_slice(&colour.to_le_bytes());
        }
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
@compute @workgroup_size(8,8)
fn compose(@builtin(global_invocation_id) pos:vec3u) {
    if (pos.x>=p[0] || pos.y>=p[1]) {return;}
    let x=p[17u+pos.x];
    let y=p[17u+p[0]+pos.y];
    let left=x<p[2] && y<p[3];
    let right=x<p[4] && y<p[5];
    let local_x=select(pos.x,pos.x-p[7],p[6]==0u && pos.x>=p[7]);
    let ground=p[10u+((local_x/p[12]+pos.y/p[12])%2u)];
    var a=p[9];
    var b=p[9];
    var raw_a=0u;
    var raw_b=0u;
    if (left) {raw_a=old[y*p[2]+x];a=blend(ground,raw_a,raw_a>>24u);}
    if (right) {raw_b=now[y*p[4]+x];b=blend(ground,raw_b,raw_b>>24u);}
    var out=select(a,b,pos.x>=p[7]);
    switch p[6] {
        case 2u: {out=blend(a,b,p[8]);}
        case 3u: {
            out=p[9];
            if (left && right) {
                let diff=abs(vec4i(channels(raw_a))-vec4i(channels(raw_b)));
                out=select(blend(0xff000000u,b,70u), p[13], any(diff>vec4i(i32(p[16]))));
            } else if (left) {out=p[15];}
              else if (right) {out=p[14];}
        }
        case 4u: {out=a;}
        case 5u: {out=b;}
        default: {}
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
}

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
        })
    }
    fn render(&self, pair: &Pair, scene: Scene, map: &[u32], target: &mut [u8]) -> Option<()> {
        let gpu = &self.program.gpu;
        let device = gpu.device();
        let size = target.len() as u64;
        if size > device.limits().max_storage_buffer_binding_size {
            return None;
        }
        let dims = |side: &Option<Image>| side.as_ref().map_or((0, 0), Image::size);
        let (a, b) = dims(&pair.left);
        let (c, d) = dims(&pair.right);
        let (w, h) = (scene.area.width as u32, scene.area.height as u32);
        let mut params = vec![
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
        params.extend(map);
        let params = upload(device, &params)?;
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Use;
        let (out, read) = checked(device, || {
            (
                buffer(Use::STORAGE | Use::COPY_SRC),
                buffer(Use::COPY_DST | Use::MAP_READ),
            )
        })
        .ok()?;
        let pipeline = &self.program.pipeline;
        let submission = checked(device, || {
            let entries = [&self.images[0], &self.images[1], &params, &out];
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &std::array::from_fn::<_, 4, _>(|i| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: entries[i].as_entire_binding(),
                }),
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
            }
            encoder.copy_buffer_to_buffer(&out, 0, &read, 0, size);
            gpu.queue().submit([encoder.finish()])
        })
        .ok()?;
        let slice = read.slice(..);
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
        read.unmap();
        Some(())
    }
}

pub struct Frame {
    pub scene: Scene,
    pub bytes: Vec<u8>,
}

pub fn render(
    pair: Arc<Pair>,
    scene: Scene,
    cache: &OnceLock<Option<Renderer>>,
) -> Result<Frame, String> {
    let mut bytes = Vec::new();
    let length = scene.area.width as usize * scene.area.height as usize * 4;
    memory::reserve(&mut bytes, length, None).map_err(|e| e.to_string())?;
    bytes.resize(length, 0);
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

#[test]
fn image_gpu_matches_software_for_alpha_threshold_and_missing_pixels() {
    use crate::image_diff::sample;
    use seeddesk_app_widgets::zoom_pan::{Axes, Setup, ZoomPan};
    let gpu = Offscreen::for_test(Options::new("Notepad comparison test")).expect("test adapter");
    let program = Arc::new(Program::new(gpu).unwrap());
    let pair = Pair {
        left: sample(3, &[0, 0x44112233, 2]),
        right: sample(2, &[0x01000000, 0x46112233, 0, 1]),
        same_file: false,
    };
    let renderer = Renderer::new(&pair, &program).unwrap();
    let area = Rect::new(5, 8, 19, 10);
    let placed = ZoomPan::new(Setup::new(Axes::Together, 0.1, 16.)).place(area, None);
    for mode in [
        Mode::Split,
        Mode::Wipe,
        Mode::Blend,
        Mode::Difference,
        Mode::Before,
        Mode::After,
    ] {
        let scene = Scene {
            area,
            first: placed,
            second: placed,
            mode,
            cut: 1,
            opacity: 119,
            tolerance: 1,
            background: [BLACK, ADDED],
            surround: REMOVED,
            scale: 1,
        };
        let map = scene.maps();
        let mut expected = vec![0; 19 * 10 * 4];
        let mut drawn = expected.clone();
        software(scene, &pair, &map, &mut expected);
        renderer
            .render(&pair, scene, &map, &mut drawn)
            .expect("shader ran");
        assert_eq!(drawn, expected);
        if mode == Mode::Difference {
            assert_eq!(&drawn[4..8], &CHANGED.to_le_bytes());
            assert_eq!(&drawn[19 * 4..20 * 4], &ADDED.to_le_bytes());
        }
    }
}
