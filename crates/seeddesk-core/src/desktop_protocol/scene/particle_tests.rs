use super::*;

const PX: i32 = SCENE_UNITS_PER_PIXEL;

fn emitter() -> ParticleEmitter {
    ParticleEmitter {
        id: 7,
        seed: 42,
        layer: ParticleLayer::Windows,
        sprite: ParticleSprite::Ember,
        custom_sprite: None,
        spawn: ParticleSpawn::Line {
            from: [100 * PX, 400 * PX],
            to: [500 * PX, 400 * PX],
        },
        carrier: None,
        delay_micros: 0,
        burst: 20,
        interval_micros: 0,
        emit_micros: 0,
        looping: false,
        life_micros: [400_000, 800_000],
        speed: [40 * PX as u32, 120 * PX as u32],
        direction: -90_000,
        spread: 60_000,
        outward: false,
        gravity: [0, 0],
        drag: 0,
        turbulence: 0,
        turbulence_millihertz: 0,
        target: None,
        size: [4 * PX as u32, 2 * PX as u32],
        size_spread: 0,
        stretch_ms: 0,
        spin: [0, 0],
        align: false,
        flutter_millihertz: 0,
        colours: vec![[255, 200, 80, 255], [120, 40, 10, 0]],
        colouring: ParticleColouring::OverLife,
        fade: [0, 0],
        glow: 500,
        built_in: false,
    }
}

#[test]
fn particles_determinism_lifetime_steady_capacity_and_looping() {
    let first = emitter().particles_at(250_000);
    assert_eq!(first, emitter().particles_at(250_000));
    assert_eq!(first.len(), 20);
    assert_ne!(
        first,
        ParticleEmitter {
            seed: 43,
            ..emitter()
        }
        .particles_at(250_000)
    );
    for p in &emitter().particles_at(0) {
        assert!((99.0 * f64::from(PX)..=501.0 * f64::from(PX)).contains(&p.centre[0]));
        assert!((p.centre[1] - 400.0 * f64::from(PX)).abs() < 1.0);
    }
    assert!(first.iter().all(|p| p.centre[1] < 400.0 * f64::from(PX)));

    let delayed = ParticleEmitter {
        delay_micros: 100_000,
        ..emitter()
    };
    assert!(delayed.particles_at(99_999).is_empty() && delayed.particles_at(100_000).len() == 20);
    assert!(
        !delayed.finished(899_999)
            && delayed.finished(900_000)
            && delayed.particles_at(900_000).is_empty()
    );
    let late = delayed.particles_at(800_000).len();
    assert!(late > 0 && late < 20);

    let steady = ParticleEmitter {
        burst: 4,
        interval_micros: 20_000,
        emit_micros: 1_000_000,
        ..emitter()
    };
    assert_eq!(steady.capacity(), 45);
    let mut most = 0;
    for step in 0..120 {
        let alive = steady.particles_at(step * 15_000).len();
        assert!(alive as u32 <= steady.capacity());
        most = most.max(alive);
    }
    assert!(most > 30 && steady.finished(1_800_000));
    let looping = ParticleEmitter {
        looping: true,
        ..steady
    };
    assert!(!looping.finished(u64::from(u32::MAX) * 10));
    let alive = looping.particles_at(60_000_000);
    assert!(!alive.is_empty() && alive.len() as u32 <= looping.capacity());
}

#[test]
fn particles_forces_carriers_and_edge_spawning() {
    let still = ParticleEmitter {
        speed: [0, 0],
        burst: 1,
        life_micros: [1_000_000; 2],
        spawn: ParticleSpawn::Point { at: [200 * PX; 2] },
        ..emitter()
    };
    let fallen = ParticleEmitter {
        gravity: [0, 100 * PX],
        ..still.clone()
    }
    .particles_at(500_000)[0]
        .centre[1]
        - 200.0 * f64::from(PX);
    assert!((fallen - 12.5 * f64::from(PX)).abs() < 1.0);

    let flying = ParticleEmitter {
        speed: [100 * PX as u32; 2],
        spread: 0,
        direction: 0,
        ..still
    };
    let free = flying.particles_at(500_000)[0].centre[0];
    let dragged = ParticleEmitter {
        drag: 2_000,
        ..flying.clone()
    }
    .particles_at(500_000)[0]
        .centre[0];
    assert!((free - 250.0 * f64::from(PX)).abs() < 1.0 && dragged < free - 10.0 * f64::from(PX));

    let home = ParticleEmitter {
        target: Some(ParticleTarget {
            at: [900 * PX, 50 * PX],
            pull: 1000,
        }),
        ..flying
    }
    .particles_at(999_999)[0]
        .centre;
    assert!(
        (home[0] - 900.0 * f64::from(PX)).abs() < 2.0 * f64::from(PX)
            && (home[1] - 50.0 * f64::from(PX)).abs() < 2.0 * f64::from(PX)
    );

    let carried = ParticleEmitter {
        burst: 0,
        interval_micros: 100_000,
        emit_micros: 400_000,
        life_micros: [900_000; 2],
        speed: [0, 0],
        spawn: ParticleSpawn::Point { at: [100 * PX; 2] },
        carrier: Some(ParticleCarrier {
            pivot: [0, 0],
            track: PresentationTrack {
                id: 0,
                step_micros: 50_000,
                samples: (0..=8)
                    .map(|s| PresentationSample {
                        opacity: 1000,
                        scale: [1000; 2],
                        translation: [0, -10 * PX * s],
                        progress: 0,
                    })
                    .collect(),
            },
            rides: false,
        }),
        ..emitter()
    };
    carried.validate().unwrap();
    let heights: Vec<_> = carried
        .particles_at(400_000)
        .iter()
        .map(|p| ((100.0 * f64::from(PX) - p.centre[1]) / f64::from(PX)).round())
        .collect();
    assert_eq!(heights, vec![80.0, 60.0, 40.0, 20.0, 0.0]);

    let rect = SceneRect {
        x: 100 * PX,
        y: 100 * PX,
        width: 200 * PX,
        height: 100 * PX,
    };
    let edged = ParticleEmitter {
        spawn: ParticleSpawn::Edges {
            rectangle: rect,
            edges: EDGE_LEFT | EDGE_BOTTOM,
        },
        outward: true,
        direction: 0,
        spread: 0,
        burst: 64,
        ..emitter()
    };
    for (start, flown) in edged
        .particles_at(0)
        .iter()
        .zip(&edged.particles_at(100_000))
    {
        let on_left = (start.centre[0] - f64::from(rect.x)).abs() < 1.0;
        let on_bottom = (start.centre[1] - rect.bottom() as f64).abs() < 1.0;
        assert!(on_left || on_bottom);
        if on_left && !on_bottom {
            assert!(flown.centre[0] < start.centre[0]);
        }
        if on_bottom && !on_left {
            assert!(flown.centre[1] > start.centre[1]);
        }
    }
}

#[test]
fn particle_emitters_validation_bounds_and_wire_compatibility() {
    emitter().validate().unwrap();
    validate_particles(&vec![emitter(); MAX_PARTICLE_EMITTERS]).unwrap();
    assert!(validate_particles(&vec![emitter(); MAX_PARTICLE_EMITTERS + 1]).is_err());
    let crowded = ParticleEmitter {
        burst: 200,
        ..emitter()
    };
    crowded.validate().unwrap();
    assert!(validate_particles(&vec![crowded; 6]).is_err());

    let invalid: [fn(&mut ParticleEmitter); 16] = [
        |e| e.burst = 257,
        |e| e.burst = 0,
        |e| e.looping = true,
        |e| {
            e.interval_micros = 999;
            e.emit_micros = 10_000;
        },
        |e| e.life_micros = [0, 100],
        |e| e.life_micros = [800, 100],
        |e| e.life_micros = [1, MAX_PARTICLE_LIFE_MICROS + 1],
        |e| e.size = [MAX_PARTICLE_SIZE + 1, 0],
        |e| e.size = [0, 0],
        |e| e.colours.clear(),
        |e| e.colours = vec![[0; 4]; 5],
        |e| e.speed = [MAX_PARTICLE_SPEED + 1; 2],
        |e| e.spin = [10, -10],
        |e| e.flutter_millihertz = MAX_PARTICLE_FREQUENCY + 1,
        |e| {
            e.spawn = ParticleSpawn::Edges {
                rectangle: SceneRect::default(),
                edges: 0,
            }
        },
        |e| {
            e.target = Some(ParticleTarget {
                at: [0, 0],
                pull: 1001,
            })
        },
    ];
    for mutate in invalid {
        let mut refused = emitter();
        mutate(&mut refused);
        assert!(refused.validate().is_err() && validate_particles(&[refused]).is_err());
    }

    let written = serde_json::to_string(&GpuScene::default()).unwrap();
    assert!(!written.contains("particles"));
    assert!(serde_json::from_str::<GpuScene>(&written)
        .unwrap()
        .particles
        .is_empty());
    let scene = GpuScene {
        particles: vec![emitter()],
        ..GpuScene::default()
    };
    assert_eq!(
        serde_json::from_str::<GpuScene>(&serde_json::to_string(&scene).unwrap()).unwrap(),
        scene
    );
    scene.validate(&[], &[]).unwrap();
}

#[test]
fn reference_particle_sampler_ignores_malformed_unvalidated_custom_sprites() {
    use crate::scene_primitives::reference::particles::particle_ink_with_sprites;

    let particle = Particle {
        layer: ParticleLayer::Front,
        sprite: ParticleSprite::Dot,
        custom_sprite: Some(42),
        centre: [100.0, 100.0],
        axis: [1.0, 0.0],
        size: 16.0 * f64::from(PX),
        length: 16.0 * f64::from(PX),
        flip: 1.0,
        rgba: [1.0, 0.5, 0.25, 1.0],
        glow: 0.0,
        variant: 0.0,
    };
    let truncated = CustomParticleSprite {
        id: 42,
        width: 8,
        height: 8,
        tumble_shade: false,
        rgba: Arc::from(vec![255_u8; 12]),
    };
    assert_eq!(
        particle_ink_with_sprites(
            &particle,
            [1.0, 0.5, 0.25],
            [100.0, 100.0],
            f64::from(PX),
            &[truncated]
        ),
        [0.0; 4]
    );
    let overflowing_dims = CustomParticleSprite {
        id: 42,
        width: u32::MAX,
        height: u32::MAX,
        tumble_shade: false,
        rgba: Arc::from(Vec::new()),
    };
    assert_eq!(
        particle_ink_with_sprites(
            &particle,
            [1.0, 0.5, 0.25],
            [100.0, 100.0],
            f64::from(PX),
            &[overflowing_dims]
        ),
        [0.0; 4]
    );
}

fn valid_custom_sprite(id: u64, size: u32) -> CustomParticleSprite {
    let mut rgba = vec![0_u8; (size * size * 4) as usize];
    for y in 1..(size - 1) {
        for x in 1..(size - 1) {
            let idx = ((y * size + x) * 4) as usize;
            rgba[idx] = 200;
            rgba[idx + 1] = 40;
            rgba[idx + 2] = 0;
            rgba[idx + 3] = 255;
        }
    }
    CustomParticleSprite {
        id,
        width: size,
        height: size,
        tumble_shade: true,
        rgba: Arc::from(rgba),
    }
}

#[test]
fn custom_particle_sprites_validate_wire_bounds_and_migration() {
    let sprite = valid_custom_sprite(0xDEAD_BEEF, 8);
    let mut custom_emitter = emitter();
    custom_emitter.custom_sprite = Some(sprite.id);
    let scene = GpuScene {
        particles: vec![custom_emitter.clone()],
        custom_particle_sprites: vec![sprite.clone()],
        ..GpuScene::default()
    };
    scene.validate(&[], &[]).unwrap();

    // Round-trip via JSON and GpuSceneChanges.
    let encoded = serde_json::to_string(&scene).unwrap();
    let decoded: GpuScene = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, scene);
    let changes = GpuSceneChanges::between(&GpuScene::default(), &scene).unwrap();
    let mut target = GpuScene::default();
    changes.write_into(&mut target);
    assert_eq!(target, scene);

    // Dangling custom_sprite reference refused.
    assert!(validate_particles_with_sprites(&[custom_emitter.clone()], &[]).is_err());

    // Zero id refused.
    let mut zero_id = sprite.clone();
    zero_id.id = 0;
    assert!(zero_id.validate().is_err());

    // Duplicate ids refused.
    assert!(validate_particles_with_sprites(&[], &[sprite.clone(), sprite.clone()]).is_err());

    // Too many custom sprites (> 16) refused.
    let too_many: Vec<_> = (1..=(MAX_CUSTOM_PARTICLE_SPRITES as u64 + 1))
        .map(|id| valid_custom_sprite(id, 4))
        .collect();
    assert!(validate_particles_with_sprites(&[], &too_many).is_err());

    // Dimensions outside 4..=64 refused.
    assert!(CustomParticleSprite {
        id: 1,
        width: 3,
        height: 4,
        tumble_shade: false,
        rgba: Arc::from(vec![0_u8; 3 * 4 * 4]),
    }
    .validate()
    .is_err());
    assert!(CustomParticleSprite {
        id: 1,
        width: 65,
        height: 4,
        tumble_shade: false,
        rgba: Arc::from(vec![0_u8; 65 * 4 * 4]),
    }
    .validate()
    .is_err());

    // Non-premultiplied texel refused.
    let mut bad_premul = sprite.clone();
    let mut raw = bad_premul.rgba.to_vec();
    raw[(8 + 1) * 4] = 200;
    raw[(8 + 1) * 4 + 3] = 100;
    bad_premul.rgba = Arc::from(raw);
    assert!(bad_premul.validate().is_err());

    // Non-transparent border texel refused.
    let mut bad_border = sprite.clone();
    let mut raw = bad_border.rgba.to_vec();
    raw[3] = 255;
    bad_border.rgba = Arc::from(raw);
    assert!(bad_border.validate().is_err());

    // Oversized hostile base64 payload refused during deserialization before allocation.
    let huge = "A".repeat(MAX_CUSTOM_PARTICLE_SPRITE_BYTES * 2);
    let hostile = format!(r#"{{"id":1,"width":64,"height":64,"rgba":"{huge}"}}"#);
    assert!(serde_json::from_str::<CustomParticleSprite>(&hostile).is_err());

    // Migration validates custom particle sprites too.
    let before = crate::desktop_protocol::state::state();
    let mut after = before.clone();
    after.appearance.gpu_scene = scene;
    validate_migration(&before, &after).unwrap();
    after.appearance.gpu_scene.custom_particle_sprites.clear();
    assert!(validate_migration(&before, &after).is_err());
}
