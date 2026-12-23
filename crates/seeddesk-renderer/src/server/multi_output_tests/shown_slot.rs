//! A frame of an unchanged scene is answered from the slot on screen, without
//! a present or a fence, exactly while that slot provably holds it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use super::*;

const ID: u32 = 80;
/// A second display beside it, which only some tests draw.
const OTHER: u32 = 81;
/// 64 pixels of 4 bytes: a row is exactly one aligned copy row.
const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// A swapchain slot on the renderer's own device, presented to like a
/// DMA-BUF slot and answered with a fence like one.
pub(in crate::server) struct TextureSlot {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    presents: Arc<AtomicU64>,
    fails: Arc<AtomicBool>,
}

impl TextureSlot {
    pub(in crate::server) fn present<T>(
        &self,
        record_scene: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
        ) -> Result<T>,
    ) -> Result<(T, Option<OwnedFd>, u64)> {
        self.presents.fetch_add(1, Ordering::SeqCst);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let rendered = record_scene(&mut encoder, &self.view, FORMAT)?;
        // Recorded and then never submitted, as when the semaphore fails.
        ensure!(!self.fails.load(Ordering::SeqCst), "the present failed");
        self.queue.submit([encoder.finish()]);
        let fence = SealedMemfd::create("render-done-fence", 8, true)?.try_clone_fd()?;
        Ok((rendered, Some(fence), monotonic_ns()))
    }
}

#[derive(Debug, PartialEq)]
struct Answer {
    slot: u32,
    status: FrameStatus,
    reused: bool,
    fence: bool,
    animating: bool,
    presents: u64,
}

impl Answer {
    fn shown(slot: u32) -> Self {
        Self {
            slot,
            status: FrameStatus::ReusedIdle,
            reused: true,
            fence: false,
            animating: false,
            presents: 0,
        }
    }

    fn drawn(slot: u32) -> Self {
        Self {
            slot,
            status: FrameStatus::Rendered,
            reused: false,
            fence: true,
            animating: false,
            presents: 1,
        }
    }

    /// An unchanged frame presented into `slot` again.
    fn presented(slot: u32) -> Self {
        Self {
            status: FrameStatus::ReusedIdle,
            reused: true,
            ..Self::drawn(slot)
        }
    }
}

#[derive(Clone, Copy)]
struct Look {
    plane: ScenePlaneKind,
    background: [f32; 4],
    pointer: [f32; 2],
    reduce_motion: bool,
    high_contrast: bool,
    screen_effects_off: bool,
}

const LOOK: Look = Look {
    plane: ScenePlaneKind::Normal,
    background: [0.0, 0.0, 0.0, 1.0],
    pointer: [3.0, 4.0],
    reduce_motion: false,
    high_contrast: false,
    screen_effects_off: false,
};

/// One Vulkan daemon with a three-slot GPU output, and another beside it.
struct Display {
    harness: Harness,
    presents: Arc<AtomicU64>,
    fails: Arc<AtomicBool>,
}

impl Display {
    fn new() -> Self {
        let mut display = Self {
            harness: Harness::new(
                RenderTier::Vulkan,
                &[(ID, WIDTH, HEIGHT), (OTHER, WIDTH, HEIGHT)],
            ),
            presents: Arc::default(),
            fails: Arc::default(),
        };
        display.configure();
        display.configure_output(OTHER);
        display
    }

    fn configure(&mut self) {
        self.configure_output(ID);
    }

    fn configure_output(&mut self, output_id: u32) {
        let size = (WIDTH * 4 * HEIGHT) as usize;
        let slots: Vec<_> = (0..3)
            .map(|_| SealedMemfd::create("shown-slot", size, true).unwrap())
            .collect();
        let reply = self.harness.send(
            RendererMessage::ConfigureOutputSwapchain {
                output_id,
                width: WIDTH,
                height: HEIGHT,
                refresh_mhz: 144_000,
                scale_percent: 100,
                slots: slots
                    .iter()
                    .map(|_| SwapchainSlotDesc::MemfdShm {
                        width: WIDTH,
                        height: HEIGHT,
                        stride: WIDTH * 4,
                        size_bytes: size as u64,
                    })
                    .collect(),
            },
            slots
                .iter()
                .map(|slot| slot.try_clone_fd().unwrap())
                .collect(),
        );
        assert!(
            matches!(
                reply,
                RendererMessage::OutputSwapchainReady { slot_count: 3, .. }
            ),
            "{reply:?}"
        );
        let renderer = self.harness.renderer();
        let device = Arc::clone(renderer.shared_vulkan_device().unwrap());
        let queue = Arc::clone(renderer.shared_vulkan_queue().unwrap());
        let output = self.harness.server.outputs.get_mut(&output_id).unwrap();
        for slot in &mut output.slots {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("shown slot test"),
                size: wgpu::Extent3d {
                    width: WIDTH,
                    height: HEIGHT,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            *slot = SwapchainSlot::Texture(TextureSlot {
                device: Arc::clone(&device),
                queue: Arc::clone(&queue),
                view: texture.create_view(&Default::default()),
                texture,
                presents: Arc::clone(&self.presents),
                fails: Arc::clone(&self.fails),
            });
        }
    }

    fn frame(&mut self, slot: u32, shown_slot: Option<u32>) -> Answer {
        self.frame_of(slot, shown_slot, LOOK, None)
    }

    fn frame_of(
        &mut self,
        slot: u32,
        shown_slot: Option<u32>,
        look: Look,
        batch: Option<&SceneDeltaBatch>,
    ) -> Answer {
        self.frame_on(ID, slot, shown_slot, look, batch)
    }

    fn frame_on(
        &mut self,
        output_id: u32,
        slot: u32,
        shown_slot: Option<u32>,
        look: Look,
        batch: Option<&SceneDeltaBatch>,
    ) -> Answer {
        let before = self.presents.load(Ordering::SeqCst);
        let harness = &mut self.harness;
        let ring_slice = batch.map_or(RingSlice::EMPTY, |batch| {
            let bytes = encode_batch(batch, &SceneBudget::default()).unwrap();
            let offset = harness.ring_cursor;
            harness.ring.as_mut_slice()[offset..offset + bytes.len()].copy_from_slice(&bytes);
            harness.ring_cursor += bytes.len();
            RingSlice {
                offset: offset as u32,
                len: bytes.len() as u32,
            }
        });
        let (reply, fds) = harness.send_with_fds(
            RendererMessage::SubmitFrame {
                output_id,
                target_present_ns: 1_000_000_000 + harness.seq,
                swapchain_slot: slot,
                plane: look.plane,
                ring_slice,
                background_rgba: look.background,
                pointer_pos: look.pointer,
                pointer_vel: [0.0, 0.0],
                reduce_motion: look.reduce_motion,
                high_contrast: look.high_contrast,
                screen_effects_off: look.screen_effects_off,
                host_card_shown: false,
                shown_slot,
                particles_ring_slice: None,
                background_only: false,
            },
            Vec::new(),
        );
        let RendererMessage::FrameReady {
            swapchain_slot,
            status,
            damage,
            has_render_done_fence,
            has_active_animations,
            reused_idle_frame,
            ..
        } = reply
        else {
            panic!("expected FrameReady, got {reply:?}");
        };
        assert_eq!(has_render_done_fence, fds.len() == 1);
        assert!(!reused_idle_frame || damage.is_empty());
        Answer {
            slot: swapchain_slot,
            status,
            reused: reused_idle_frame,
            fence: has_render_done_fence,
            animating: has_active_animations,
            presents: self.presents.load(Ordering::SeqCst) - before,
        }
    }

    fn showing() -> Self {
        let mut display = Self::new();
        assert_eq!(
            display.frame_of(0, None, LOOK, Some(&desktop(1, RED))),
            Answer::drawn(0)
        );
        assert_eq!(display.frame(1, Some(0)), Answer::shown(0));
        display
    }

    fn pixels(&self, slot: usize) -> Vec<u8> {
        self.pixels_on(ID, slot)
    }

    fn pixels_on(&self, output_id: u32, slot: usize) -> Vec<u8> {
        let SwapchainSlot::Texture(slot) = &self.harness.server.outputs[&output_id].slots[slot]
        else {
            panic!("a texture slot");
        };
        let buffer = slot.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shown slot readback"),
            size: u64::from(WIDTH * 4 * HEIGHT),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = slot.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            slot.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(WIDTH * 4),
                    rows_per_image: Some(HEIGHT),
                },
            },
            slot.texture.size(),
        );
        slot.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |mapped| {
            mapped.unwrap();
        });
        slot.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let bytes = buffer.slice(..).get_mapped_range().unwrap().to_vec();
        bytes
    }

    fn pixel(&self, slot: usize, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * WIDTH + x) * 4) as usize;
        self.pixels(slot)[at..at + 4].try_into().unwrap()
    }

    fn forget_frames(&mut self) {
        self.harness
            .server
            .renderer
            .as_mut()
            .unwrap()
            .forget_render_target(output_target_key(ID, ScenePlaneKind::Normal));
    }
}

/// A scene of its own for `sequence`: one `color` box and a still box that
/// shows surface 900 where that is placed.
fn desktop(sequence: u64, color: [f32; 4]) -> SceneDeltaBatch {
    SceneDeltaBatch {
        scene_id: SceneId(1),
        sequence,
        deltas: vec![
            SceneDelta::Reset {
                scene_id: SceneId(1),
            },
            SceneDelta::UpsertNode(solid(2, 0.0, color)),
            SceneDelta::UpsertNode(solid(3, 8.0, GREEN)),
            SceneDelta::UpsertNode(root(vec![2, 3])),
            SceneDelta::SetRoot(Some(NodeId(1))),
        ],
    }
}

fn place(display: &mut Display, surface_id: u64, buffer_id: u64) {
    display.harness.surfaces(
        ID,
        ScenePlaneKind::Normal,
        true,
        vec![placement(
            surface_id,
            buffer_id,
            [16.0, 16.0, 8.0, 8.0],
            CompositedSurfaceLayer::Window,
            false,
        )],
    );
}

#[test]
fn pointer_motion_over_an_unchanged_scene_presents_nothing() {
    let mut display = Display::showing();
    let shown = display.pixels(0);
    assert_eq!(display.pixel(0, 2, 2), [255, 0, 0, 255]);
    let untouched = display.pixels(1);
    for step in 0..20u32 {
        let look = Look {
            pointer: [step as f32, 40.0],
            ..LOOK
        };
        // The broker's ring goes on to the next free slot meanwhile.
        assert_eq!(
            display.frame_of(1 + step % 2, Some(0), look, None),
            Answer::shown(0),
            "{step}"
        );
    }
    assert_eq!(display.pixels(0), shown);
    assert_eq!(
        display.pixels(1),
        untouched,
        "an unnamed slot is not written"
    );

    // What stayed on screen is what a full present shows, from the cache and
    // drawn afresh alike.
    assert_eq!(display.frame(1, None), Answer::presented(1));
    assert_eq!(display.pixels(1), shown);
    display.forget_frames();
    assert_eq!(display.frame(2, Some(0)), Answer::drawn(2));
    assert_eq!(display.pixels(2), shown);
}

/// A change presents into the free slot, and what it left on screen is then
/// shown again without a present, pixel for pixel what a full draw shows.
fn assert_change_presents(
    what: &str,
    change: impl FnOnce(&mut Display) -> Option<SceneDeltaBatch>,
) {
    assert_look_presents(what, LOOK, change);
}

fn assert_look_presents(
    what: &str,
    look: Look,
    change: impl FnOnce(&mut Display) -> Option<SceneDeltaBatch>,
) {
    let mut display = Display::showing();
    let batch = change(&mut display);
    assert_eq!(
        display.frame_of(1, Some(0), look, batch.as_ref()),
        Answer::drawn(1),
        "{what}"
    );
    assert_eq!(
        display.frame_of(2, Some(1), look, None),
        Answer::shown(1),
        "{what} settles"
    );
    let shown = display.pixels(1);
    display.forget_frames();
    assert_eq!(
        display.frame_of(2, Some(1), look, None),
        Answer::drawn(2),
        "{what}"
    );
    assert_eq!(display.pixels(2), shown, "{what}");
    // The slot of the frame before it holds another drawing.
    assert_eq!(
        display.frame_of(1, Some(0), look, None),
        Answer::presented(1),
        "{what}: a stale slot"
    );
}

#[test]
fn every_change_of_the_scene_or_the_display_presents() {
    assert_change_presents("a scene change", |_| Some(desktop(2, BLUE)));
    assert_change_presents("a window placed", |display| {
        display.harness.register_buffer(9, 900, 8, [9, 8, 7, 255]);
        place(display, 900, 9);
        None
    });
    assert_change_presents("the output's colour", |display| {
        display.harness.send_silent(
            RendererMessage::SetOutputColor {
                output_id: ID,
                linear_mode: false,
                matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.25]],
                lut_ring_slice: None,
                opacity: 1.0,
            },
            Vec::new(),
        );
        None
    });
    assert_change_presents("linear light", |display| {
        display.harness.send_silent(
            RendererMessage::SetOutputColor {
                output_id: ID,
                linear_mode: true,
                matrix_3x3: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                lut_ring_slice: None,
                opacity: 1.0,
            },
            Vec::new(),
        );
        None
    });
    assert_change_presents("the viewport", |display| {
        display.harness.viewport(ID, 4.0, 200);
        None
    });
    assert_change_presents("the quality level", |display| {
        display
            .harness
            .server
            .outputs
            .get_mut(&ID)
            .unwrap()
            .frame_clock = OutputFrameClock::new(0, QualityLevel::Low);
        None
    });
    for (what, look) in [
        (
            "the background",
            Look {
                background: [0.5, 0.0, 0.0, 1.0],
                ..LOOK
            },
        ),
        (
            "high contrast",
            Look {
                high_contrast: true,
                ..LOOK
            },
        ),
        (
            "reduce motion",
            Look {
                reduce_motion: true,
                ..LOOK
            },
        ),
        (
            "screen effects off",
            Look {
                screen_effects_off: true,
                ..LOOK
            },
        ),
    ] {
        assert_look_presents(what, look, |_| None);
    }
}

/// New pixels of a placed surface are a change whichever way they arrive:
/// shared memory, an imported buffer or a raster image.
#[test]
fn new_client_pixels_present() {
    let mut display = Display::showing();
    display
        .harness
        .register_buffer(9, 900, 8, [10, 20, 30, 255]);
    place(&mut display, 900, 9);
    assert_eq!(display.frame(1, Some(0)), Answer::drawn(1));
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));
    display
        .harness
        .register_buffer(10, 900, 8, [40, 50, 60, 255]);
    place(&mut display, 900, 10);
    assert_eq!(display.frame(2, Some(1)), Answer::drawn(2));
    assert_eq!(display.pixel(2, 20, 20), [40, 50, 60, 255]);
    display
        .harness
        .register_buffer(10, 900, 8, [70, 80, 90, 255]);
    assert_eq!(display.frame(0, Some(2)), Answer::drawn(0));
    assert_eq!(display.pixel(0, 20, 20), [70, 80, 90, 255]);
    assert_eq!(display.frame(1, Some(0)), Answer::shown(0));

    // A surface no placement shows changes nothing on screen.
    display.harness.register_buffer(11, 901, 8, [1, 2, 3, 255]);
    assert_eq!(display.frame(1, Some(0)), Answer::shown(0));

    // What an imported DMA-BUF's commit does: the renderer's texture of the
    // surface is another one.
    let renderer = display.harness.server.renderer.as_mut().unwrap();
    let device = Arc::clone(renderer.shared_vulkan_device().unwrap());
    let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
        label: Some("imported client buffer"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }));
    let view = Arc::new(texture.create_view(&Default::default()));
    renderer.register_external_gpu_texture(
        SurfaceId(900),
        texture,
        view,
        8,
        8,
        false,
        SurfaceAlpha::Premultiplied,
    );
    assert_eq!(display.frame(1, Some(0)), Answer::drawn(1));
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));

    // So does the surface losing its buffer.
    display.harness.send_silent(
        RendererMessage::ReleaseClientBuffer { buffer_id: 10 },
        Vec::new(),
    );
    assert_eq!(display.frame(2, Some(1)), Answer::drawn(2));
}

/// A shared-memory surface on two displays: the first one drawn copies what a
/// commit changed, and the other presents it all the same. Both end at the
/// pixels of a whole upload, and neither presents again before the next one.
#[test]
fn changed_shared_memory_presents_on_every_display_showing_it() {
    use seeddesk_core::pixel_region::PixelRect;
    use seeddesk_core::renderer_protocol::{ClientBufferDamage, SHM_XRGB8888_FOURCC};

    fn commit(
        display: &mut Display,
        buffer_id: u64,
        pixels: &[u8],
        damage: Option<ClientBufferDamage>,
    ) {
        let memfd = shm_memfd(pixels);
        let reply = display.harness.send(
            RendererMessage::RegisterClientBuffer {
                buffer_id,
                surface_id: 900,
                backing: shm_backing(SHM_XRGB8888_FOURCC, [8, 8], 32),
                damage,
            },
            vec![memfd.try_clone_fd().unwrap()],
        );
        assert!(
            matches!(reply, RendererMessage::ClientBufferStatus { ok: true, .. }),
            "{reply:?}"
        );
        for output in [ID, OTHER] {
            display.harness.surfaces(
                output,
                ScenePlaneKind::Normal,
                true,
                vec![placement(
                    900,
                    buffer_id,
                    [16.0, 16.0, 8.0, 8.0],
                    CompositedSurfaceLayer::Window,
                    false,
                )],
            );
        }
    }

    let mut pixels = vec![0x30; 8 * 8 * 4];
    let mut commits = vec![(pixels.clone(), None)];
    for (id, (x, y)) in [(2, 3), (5, 1), (0, 6)].into_iter().enumerate() {
        let rect = PixelRect::new(x, y, 3, 2);
        for row in y..y + 2 {
            let start = ((row * 8 + x) * 4) as usize;
            pixels[start..start + 12].fill(0x70 + 0x20 * id as u8);
        }
        commits.push((
            pixels.clone(),
            Some(ClientBufferDamage {
                base_buffer_id: 9 + id as u64,
                rects: vec![rect],
            }),
        ));
    }
    let mut shown = Vec::new();
    for whole in [false, true] {
        let mut display = Display::new();
        display.frame_on(ID, 0, None, LOOK, Some(&desktop(1, RED)));
        display.frame_on(OTHER, 0, None, LOOK, Some(&desktop(1, RED)));
        let mut slot = 0;
        let mut pictures = Vec::new();
        for (index, (pixels, damage)) in commits.iter().enumerate() {
            let damage = damage.clone().filter(|_| !whole);
            commit(&mut display, 9 + index as u64, pixels, damage);
            let next = (slot + 1) % 3;
            for output in [ID, OTHER] {
                assert_eq!(
                    display.frame_on(output, next, Some(slot), LOOK, None),
                    Answer::drawn(next),
                    "display {output}, commit {index}"
                );
            }
            for output in [ID, OTHER] {
                assert_eq!(
                    display.frame_on(output, slot, Some(next), LOOK, None),
                    Answer::shown(next)
                );
            }
            slot = next;
            pictures.push([ID, OTHER].map(|output| display.pixels_on(output, slot as usize)));
            let [one, other] = pictures.last().unwrap();
            assert!(one == other, "commit {index}");
        }
        shown.push(pictures);
        // The newest commit's copy was as large as its damage.
        assert_eq!(
            display.harness.uploads().copied_bytes(),
            if whole {
                4 * 8 * 8 * 4
            } else {
                8 * 8 * 4 + 3 * 3 * 2 * 4
            }
        );
    }
    assert!(shown[0] == shown[1]);
}

#[test]
fn a_replaced_raster_image_presents() {
    let mut display = Display::showing();
    let image = SceneDeltaBatch {
        scene_id: SceneId(1),
        sequence: 2,
        deltas: vec![
            SceneDelta::Reset {
                scene_id: SceneId(1),
            },
            SceneDelta::UpsertNode(SceneNode::new(
                NodeId(2),
                NodeKind::Image {
                    bounds: RectF::new(4.0, 4.0, 4.0, 4.0),
                    source_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    resource_id: ResourceId(77),
                    tint: ColorRgba::WHITE,
                    sampling: seeddesk_scene::ImageSampling::ExactBox,
                },
            )),
            SceneDelta::UpsertNode(root(vec![2])),
            SceneDelta::SetRoot(Some(NodeId(1))),
        ],
    };
    display
        .harness
        .register_raster(77, [4, 4], &[255, 0, 0, 255].repeat(16), true);
    assert_eq!(
        display.frame_of(1, Some(0), LOOK, Some(&image)),
        Answer::drawn(1)
    );
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));
    display
        .harness
        .register_raster(77, [4, 4], &[0, 0, 255, 255].repeat(16), true);
    assert_eq!(display.frame(2, Some(1)), Answer::drawn(2));
    assert_eq!(display.pixel(2, 5, 5), [0, 0, 255, 255]);
}

/// What keeps a display drawing keeps presenting: an animating scene,
/// and a theme arriving or running a module.
#[test]
fn animations_and_themes_present() {
    use seeddesk_scene::{
        AnimatableProperty, AnimationBinding, AnimationCurve, AnimationTrack, AnimationValue,
        Keyframe, LoopMode,
    };
    let fading = |node: SceneNode| SceneNode {
        animations: vec![AnimationBinding {
            property: AnimatableProperty::Opacity,
            track: AnimationTrack::Keyframes {
                start_time_ns: 0,
                duration_ns: 3_600_000_000_000,
                loop_mode: LoopMode::Once,
                keyframes: [0.0, 1.0]
                    .map(|at| Keyframe {
                        offset: at,
                        value: AnimationValue::Scalar(at),
                        curve: AnimationCurve::Linear,
                    })
                    .to_vec(),
                reduce_motion_snap: true,
            },
        }],
        ..node
    };
    let animated = Answer {
        animating: true,
        ..Answer::drawn(1)
    };

    let mut display = Display::showing();
    let batch = SceneDeltaBatch {
        scene_id: SceneId(1),
        sequence: 2,
        deltas: vec![SceneDelta::UpsertNode(fading(root(vec![2, 3])))],
    };
    assert_eq!(
        display.frame_of(1, Some(0), LOOK, Some(&batch)),
        animated,
        "an animating scene"
    );
    assert_eq!(display.frame(2, Some(1)).presents, 1, "and its next frame");

    let mut display = Display::showing();
    display.harness.server.pending_theme_prepare = Some(1);
    display.harness.server.frame_wake_handed_over = true;
    assert_eq!(
        display.frame(1, Some(0)),
        Answer::presented(1),
        "a theme still being prepared"
    );
    display.harness.server.pending_theme_prepare = None;
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));

    // A theme going live draws afresh, and while its module runs every frame
    // is presented though the scene stays as it is.
    display
        .harness
        .server
        .stage_prepared_theme_bundle(super::super::theme_switch_tests::prepared("shown-slot"));
    for slot in [2, 0, 1] {
        let answer = display.frame(slot, Some((slot + 2) % 3));
        assert_eq!(
            (answer.slot, answer.presents, answer.animating),
            (slot, 1, true),
            "a theme's module"
        );
        display.harness.server.wait_for_theme_module();
    }
    display.harness.send_silent(
        RendererMessage::StageThemeBundle {
            theme_name: "original".to_owned(),
            bundle_dir: None,
            trust_mode: ThemeBundleTrustMode::Clear,
        },
        Vec::new(),
    );
    let answer = display.frame(2, Some(1));
    assert_eq!((answer.slot, answer.presents), (2, 1), "the theme leaving");
    assert_eq!(display.frame(0, Some(2)), Answer::shown(2));
}

/// Nothing is skipped on a guess: a broker naming no slot (an older one, or
/// one that just drew the display itself), a slot that does not exist, was
/// never drawn, or holds another drawing is presented for.
#[test]
fn only_a_named_slot_that_holds_the_drawing_is_shown_again() {
    let mut display = Display::showing();
    assert_eq!(display.frame(1, None), Answer::presented(1));
    assert_eq!(display.frame(1, Some(7)), Answer::presented(1));
    assert_eq!(display.frame(1, Some(u32::MAX)), Answer::presented(1));
    assert_eq!(display.frame(1, Some(2)), Answer::presented(1));
    assert_eq!(display.frame(2, Some(0)), Answer::shown(0));
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));
    // The asked-for slot may be the named one.
    assert_eq!(display.frame(1, Some(1)), Answer::shown(1));

    // A drawing nothing showed (its flip failed and the broker drew): the
    // slot on screen before it is stale, the new one is not.
    assert_eq!(
        display.frame_of(2, Some(1), LOOK, Some(&desktop(2, BLUE))),
        Answer::drawn(2)
    );
    assert_eq!(display.frame(0, Some(1)), Answer::presented(0));
    assert_eq!(display.frame(1, Some(0)), Answer::shown(0));
    // The scene going back to what a stale slot showed is a new drawing.
    assert_eq!(
        display.frame_of(2, Some(0), LOOK, Some(&desktop(3, RED))),
        Answer::drawn(2)
    );
    assert_eq!(display.frame(0, Some(1)), Answer::presented(0));
}

#[test]
fn a_modeset_another_daemon_and_the_lock_screen_present() {
    let mut display = Display::showing();
    display.configure();
    assert_eq!(
        display.frame(1, Some(0)),
        Answer::drawn(1),
        "a swapchain configured anew"
    );
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));

    // Another daemon over the same swapchain never drew its slots.
    let mut successor = Display::new();
    assert_eq!(
        successor.frame_of(2, Some(1), LOOK, Some(&desktop(1, RED))),
        Answer::drawn(2)
    );
    assert_eq!(successor.frame(0, Some(1)), Answer::presented(0));

    let locked = Look {
        plane: ScenePlaneKind::Exclusive,
        ..LOOK
    };
    assert_eq!(
        display.frame_of(2, Some(1), locked, None),
        Answer::drawn(2),
        "the lock screen"
    );
    assert_eq!(
        display.frame_of(0, Some(1), locked, None),
        Answer::presented(0),
        "the desktop's slot never shows as the lock screen"
    );
    assert_eq!(display.frame_of(1, Some(0), locked, None), Answer::shown(0));
    let unlocked = display.frame(1, Some(0));
    assert_eq!(
        (unlocked.slot, unlocked.presents),
        (1, 1),
        "nor the lock screen's as the desktop"
    );
    assert_eq!(display.frame(2, Some(1)), Answer::shown(1));
}

#[test]
fn a_capture_leaves_the_shown_slot_valid() {
    let mut display = Display::showing();
    let shown = display.pixels(0);
    let size = (WIDTH * 4 * HEIGHT) as usize;
    let target = SealedMemfd::create("shown-slot-capture", size, true).unwrap();
    let reply = display.harness.send(
        RendererMessage::SubmitCapture {
            output_id: ID,
            width: WIDTH,
            height: HEIGHT,
            ring_slice: RingSlice::EMPTY,
            background_rgba: [0.0, 0.0, 1.0, 1.0],
            output_stride: WIDTH * 4,
            output_size_bytes: size as u64,
            target_present_ns: 0,
            pointer_pos: [0.0; 2],
            reduce_motion: false,
            high_contrast: false,
            screen_effects_off: false,
            host_card_shown: false,
            composite_desktop: false,
        },
        vec![target.try_clone_fd().unwrap()],
    );
    assert!(
        matches!(reply, RendererMessage::CaptureReady { ok: true, .. }),
        "{reply:?}"
    );
    assert_eq!(display.frame(1, Some(0)), Answer::shown(0));
    assert_eq!(display.pixels(0), shown);
    assert_eq!(display.frame(1, None), Answer::presented(1));
    assert_eq!(display.pixels(1), shown);
}

/// A present that failed leaves its slot holding nothing and the next frame
/// drawn afresh, for the scene was recorded but may never have been drawn.
#[test]
fn a_failed_present_is_drawn_again() {
    let mut display = Display::showing();
    display.fails.store(true, Ordering::SeqCst);
    let failed = display.frame_of(0, None, LOOK, Some(&desktop(2, BLUE)));
    assert_eq!(failed.status, FrameStatus::Rejected);
    display.fails.store(false, Ordering::SeqCst);
    assert_eq!(display.frame(1, Some(0)), Answer::drawn(1));
    assert_eq!(display.pixel(1, 2, 2), [0, 0, 255, 255]);
}
