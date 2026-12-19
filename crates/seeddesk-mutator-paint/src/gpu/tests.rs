use super::*;
use crate::{test_support::test_font, *};

#[test]
fn concurrent_renderers_share_one_vulkan_instance() {
    let ready = std::sync::Barrier::new(8);
    let instances = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    ready.wait();
                    instance()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for candidate in &instances[1..] {
        assert_eq!(candidate, &instances[0]);
    }
    drop(instances);
    assert_eq!(instance(), instance(), "window closure retains the loader");
}

#[test]
fn oracles_opened_at_once_take_turns_on_the_vulkan_driver() {
    // What the pixel tests do when the harness starts them together: every
    // one opens an oracle at once. However many ask, one device is open.
    const WORKERS: usize = 4;
    #[derive(Default)]
    struct TurnState {
        active: usize,
        max_active: usize,
        waiting_on_turn: usize,
        contended_events: usize,
        finished: usize,
        aborted: bool,
    }
    struct AbortOnUnwind<'a> {
        state: &'a seeddesk_wait::Shared<TurnState>,
        armed: bool,
    }
    impl Drop for AbortOnUnwind<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.state.update(|state| state.aborted = true);
            }
        }
    }
    let state = Arc::new(seeddesk_wait::Shared::new(TurnState::default()));
    let ready = std::sync::Barrier::new(WORKERS);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let state = Arc::clone(&state);
            let ready = &ready;
            scope.spawn(move || {
                let mut abort_guard = AbortOnUnwind {
                    state: &state,
                    armed: true,
                };
                let was_contended = Arc::new(AtomicBool::new(false));
                let _checkpoint = turn_checkpoint::install(
                    {
                        let state = Arc::clone(&state);
                        let was_contended = Arc::clone(&was_contended);
                        move || {
                            was_contended.store(true, Ordering::Release);
                            state.update(|s| {
                                s.waiting_on_turn += 1;
                                s.contended_events += 1;
                            });
                        }
                    },
                    {
                        let state = Arc::clone(&state);
                        let was_contended = Arc::clone(&was_contended);
                        move || {
                            if was_contended.swap(false, Ordering::AcqRel) {
                                state.update(|s| {
                                    s.waiting_on_turn -= 1;
                                });
                            }
                        }
                    },
                );
                ready.wait();
                let gpu = oracle();
                state.update(|s| {
                    s.active += 1;
                    s.max_active = s.max_active.max(s.active);
                });
                // Hold the open oracle until every remaining unfinished worker has
                // actually contended on the Vulkan turn lock (or overlap/abort occurs).
                let _ = state.wait_until(&seeddesk_wait::Forever, |s| {
                    s.max_active > 1
                        || s.aborted
                        || s.waiting_on_turn >= (WORKERS - 1).saturating_sub(s.finished)
                });
                state.update(|s| {
                    s.active -= 1;
                    s.finished += 1;
                });
                drop(gpu);
                abort_guard.armed = false;
            });
        }
    });
    let final_state = state.lock();
    assert_eq!(final_state.finished, WORKERS);
    assert_eq!(
        final_state.max_active, 1,
        "two pixel oracles held Vulkan devices at the same time"
    );
    assert!(
        final_state.contended_events >= WORKERS - 1,
        "competing oracle requests must overlap on the Vulkan turn lock (observed {} contentions)",
        final_state.contended_events
    );
}

fn assert_pixels(actual: &[u8], software: &[u8], tolerance: u8) {
    assert_eq!(actual.len(), software.len());
    for (index, (gpu, cpu)) in actual
        .as_chunks::<4>()
        .0
        .iter()
        .zip(software.as_chunks::<4>().0)
        .enumerate()
    {
        let cpu = [cpu[2], cpu[1], cpu[0], cpu[3]];
        assert!(
            gpu.iter().zip(cpu).all(|(a, b)| a.abs_diff(b) <= tolerance),
            "pixel {index}: GPU {gpu:?}, software {cpu:?}"
        );
    }
}

#[test]
fn gpu_canvas_matches_software_text_shapes_images_and_layer_opacity() {
    let mut gpu = oracle();
    let font = test_font();
    let picture = Thumbnail::new(8, 6, (0..144).map(|v| (v * 17) as u8).collect());
    for scale in [1.0, 1.25, 1.75, 2.0] {
        let width = (420. * scale) as i32;
        let height = (230. * scale) as i32;
        let paint = |canvas: &mut Canvas<'_>| {
            fill(canvas, Color(30, 33, 40));
            rounded_rect_clipped(canvas, -3, 4, 400, 52, 12, Color(50, 70, 95), 10, 50);
            draw_text(
                canvas,
                &font,
                12,
                40,
                "Mutator é 你好 🎨",
                17.,
                Color(230, 210, 180),
            );
            for (index, (bold, italic)) in [(true, false), (false, true), (true, true)]
                .into_iter()
                .enumerate()
            {
                draw_emphasized_text(
                    canvas,
                    &font,
                    15,
                    75 + index as i32 * 25,
                    "Agj é: clipped text",
                    17.,
                    Color(220, 225, 230),
                    markdown::Emphasis {
                        bold,
                        italic,
                        ..Default::default()
                    },
                    60,
                    120,
                );
            }
            draw_picture_thumbnail(canvas, 30, 138, 17, 13, &picture, 140, 149);
            draw_picture_thumbnail(canvas, 70, 130, 3, 2, &picture, 120, 150);
            shade_rect(canvas, 10, 145, 90, 20, Color(180, 10, 30), 90);
            tint_rounded_area(
                canvas,
                Area {
                    x: 8,
                    y: 135,
                    width: 100,
                    height: 34,
                },
                8,
                Area {
                    x: 15,
                    y: 139,
                    width: 80,
                    height: 25,
                },
            );
            paint_area_with_opacity(
                canvas,
                Area {
                    x: 120,
                    y: 130,
                    width: 100,
                    height: 50,
                },
                137,
                |canvas| {
                    rounded_rect(canvas, 122, 132, 94, 45, 9, Color(40, 110, 200));
                    draw_text(canvas, &font, 127, 158, "layer", 16., Color(250, 250, 250));
                    paint_area_with_opacity(
                        canvas,
                        Area {
                            x: 155,
                            y: 150,
                            width: 28,
                            height: 25,
                        },
                        64,
                        |canvas| fill_rect(canvas, 155, 150, 28, 25, Color(200, 80, 30)),
                    );
                },
            );
        };
        let mut cpu = vec![0; width as usize * height as usize * 4];
        paint(&mut Canvas::over(&mut cpu, width, height, scale));
        let mut scene = Scene::default();
        paint(&mut Canvas::gpu(width, height, scale, &mut scene));
        let commands = gpu
            .render(&scene, width as u32, height as u32, None)
            .unwrap();
        gpu.queue.submit([commands]);
        assert_pixels(&gpu.read_pixels().unwrap(), &cpu, 4);
        // A second identical frame exercises cached atlas placements.
        let commands = gpu
            .render(&scene, width as u32, height as u32, None)
            .unwrap();
        gpu.queue.submit([commands]);
        assert_pixels(&gpu.read_pixels().unwrap(), &cpu, 4);
    }
}

#[test]
fn gpu_glyphs_reuse_coverage_without_repainting_text_pixels() {
    let font = test_font();
    let mut scene = Scene::default();
    draw_text(
        &mut Canvas::gpu(800, 300, 2., &mut scene),
        &font,
        5,
        30,
        "Hello GPU",
        16.,
        Color(255, 255, 255),
    );
    assert!(!scene.overflowed);
    assert_eq!(
        scene.commands.len(),
        8,
        "one GPU quad per visible glyph, no CPU pixel loop"
    );
    let first = scene.commands.clone();
    scene.commands.clear();
    draw_text(
        &mut Canvas::gpu(800, 300, 2., &mut scene),
        &font,
        5,
        45,
        "Hello GPU",
        16.,
        Color(200, 220, 255),
    );
    for (a, b) in first.iter().zip(&scene.commands) {
        let (crate::paint::gpu_scene::Command::Draw(a), crate::paint::gpu_scene::Command::Draw(b)) =
            (a, b)
        else {
            panic!("glyph commands")
        };
        assert!(
            Arc::ptr_eq(a.image.as_ref().unwrap(), b.image.as_ref().unwrap()),
            "scrolling and recolouring reuse the same glyph image"
        );
    }
}

#[test]
fn gpu_canvas_refuses_oversized_frames_and_unbalanced_layers() {
    let mut gpu = oracle();
    assert!(gpu.validate_size(u32::MAX, 1).is_err());
    let scene = Scene {
        overflowed: true,
        ..Default::default()
    };
    assert!(gpu.render(&scene, 10, 10, None).is_err());
    let mut scene = Scene::default();
    scene.push(crate::paint::gpu_scene::Command::Restore(100));
    assert!(gpu.render(&scene, 10, 10, None).is_err());
    scene.commands.clear();
    scene.push(crate::paint::gpu_scene::Command::Save(DeviceRect::new(
        0, 0, 2, 2,
    )));
    assert!(gpu.render(&scene, 10, 10, None).is_err());
}

#[test]
fn canvas_shader_is_valid_even_without_a_vulkan_adapter() {
    let module =
        naga::front::wgsl::parse_str(include_str!("canvas.wgsl")).expect("parse canvas shader");
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .expect("validate portable canvas shader");
}

#[test]
fn gpu_presentation_preserves_colours_in_bgra_and_srgb_surfaces() {
    for format in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let mut gpu = oracle_format(format);
        let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test window format"),
            size: wgpu::Extent3d {
                width: 20,
                height: 10,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut scene = Scene::default();
        let mut canvas = Canvas::gpu(20, 10, 1., &mut scene);
        fill(&mut canvas, Color(20, 80, 160));
        fill_rect(&mut canvas, 10, 0, 10, 10, Color(250, 200, 120));
        let commands = gpu
            .render(
                &scene,
                20,
                10,
                Some(&output.create_view(&Default::default())),
            )
            .unwrap();
        gpu.queue.submit([commands]);
        let pixels = gpu.read_texture(&output).unwrap();
        for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let expected = if index % 20 < 10 {
                [160u8, 80, 20, 255]
            } else {
                [120, 200, 250, 255]
            };
            assert!(
                pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
                "{format:?}: {pixel:?}"
            );
        }
    }
}

#[test]
fn gpu_device_loss_notifies_the_frontend_without_a_display_callback() {
    let failed = Arc::new(AtomicBool::new(false));
    let gpu = oracle_with_failure(wgpu::TextureFormat::Rgba8Unorm, failed.clone());
    assert!(!failed.load(Ordering::Acquire));
    gpu.device.destroy();
    let _ = gpu.device.poll(wgpu::PollType::Poll);
    assert!(failed.load(Ordering::Acquire));
}

#[test]
fn a_picture_drawn_at_its_own_size_reaches_every_one_of_its_texels() {
    let mut gpu = oracle();
    // Tests sizes whose float mantissa hits 1.5 (3, 6, 7, 12..=15) where float texel division drops
    // the last row/column.
    for edge in [2u32, 3, 4, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 24, 31] {
        let rgb = (0..edge * edge * 3)
            .map(|value| {
                let (pixel, channel) = (value / 3, value % 3);
                let (column, row) = (pixel % edge, pixel / edge);
                match channel {
                    0 => (20 + column * 7) as u8,
                    1 => (30 + row * 7) as u8,
                    _ => (40 + (column + row) * 5) as u8,
                }
            })
            .collect();
        let picture = Thumbnail::new(edge, edge, rgb);
        let (width, height) = (edge as i32 + 6, edge as i32 + 6);
        let paint = |canvas: &mut Canvas<'_>| {
            fill(canvas, Color(20, 22, 28));
            draw_picture_thumbnail(canvas, 3, 3, edge as i32, edge as i32, &picture, 0, height);
        };
        let mut cpu = vec![0; width as usize * height as usize * 4];
        paint(&mut Canvas::over(&mut cpu, width, height, 1.0));
        let mut scene = Scene::default();
        paint(&mut Canvas::gpu(width, height, 1.0, &mut scene));
        let commands = gpu
            .render(&scene, width as u32, height as u32, None)
            .unwrap();
        gpu.queue.submit([commands]);
        assert_pixels(&gpu.read_pixels().unwrap(), &cpu, 1);
    }
}

/// Verify GPU and software shaped-box parity across per-corner cuts/radii, linear/radial gradients,
/// inner edges, shadows, glows, and translucent fills.
#[test]
fn gpu_canvas_matches_software_shaped_boxes() {
    use seeddesk_ui::appearance::skin::{
        Area as SkinArea, Corner, Corners, Edge, Fill, Glow, Painter, Shaped,
    };
    use seeddesk_ui::appearance::theme::Color as ThemeColor;
    let boxes = [
        Shaped {
            corners: Corners([
                Corner::Cut(14.0),
                Corner::Round(20.0),
                Corner::Square,
                Corner::Round(6.5),
            ]),
            edge: Some(Edge::new(2.0, ThemeColor::rgb(240, 220, 90))),
            glow: Some(Glow {
                offset: [0.0, 5.0],
                blur: 10.0,
                spread: 1.0,
                color: ThemeColor::rgba(0, 0, 0, 160),
            }),
            ..Shaped::plain(SkinArea::new(20, 18, 150, 70), ThemeColor::rgb(60, 90, 140))
        },
        Shaped {
            corners: Corners::all(Corner::Cut(9.0)),
            fill: Fill::Linear {
                from: [0.0, 0.0],
                to: [1.0, 1.0],
                colors: [ThemeColor::rgb(10, 200, 220), ThemeColor::rgb(160, 30, 200)],
            },
            edge: Some(Edge::new(1.5, ThemeColor::rgba(255, 255, 255, 200))),
            glow: Some(Glow {
                offset: [0.0, 0.0],
                blur: 12.0,
                spread: 0.0,
                color: ThemeColor::rgba(40, 240, 255, 200),
            }),
            ..Shaped::plain(SkinArea::new(210, 30, 120, 60), ThemeColor::TRANSPARENT)
        },
        Shaped {
            corners: Corners::all(Corner::Round(30.0)),
            fill: Fill::Radial {
                center: [0.5, 0.5],
                radius: 0.6,
                colors: [
                    ThemeColor::rgb(250, 250, 250),
                    ThemeColor::rgba(250, 120, 0, 90),
                ],
            },
            ..Shaped::plain(SkinArea::new(40, 120, 260, 80), ThemeColor::TRANSPARENT)
        },
    ];
    let mut gpu = oracle();
    for scale in [1.0, 1.5, 2.0] {
        let width = (360. * scale) as i32;
        let height = (230. * scale) as i32;
        let paint = |canvas: &mut Canvas<'_>| {
            fill(canvas, Color(30, 33, 40));
            let mut painter = CanvasPainter::new(canvas).with_rows(10, 215);
            for shaped in &boxes {
                painter.shaped(shaped);
            }
        };
        let mut cpu = vec![0; width as usize * height as usize * 4];
        paint(&mut Canvas::over(&mut cpu, width, height, scale));
        let mut scene = Scene::default();
        paint(&mut Canvas::gpu(width, height, scale, &mut scene));
        assert_eq!(
            scene
                .commands
                .iter()
                .filter(|command| matches!(command, crate::paint::gpu_scene::Command::Shape(_)))
                .count(),
            boxes.len(),
            "every box is drawn by its own shape"
        );
        let commands = gpu
            .render(&scene, width as u32, height as u32, None)
            .unwrap();
        gpu.queue.submit([commands]);
        assert_pixels(&gpu.read_pixels().unwrap(), &cpu, 4);
    }
}
