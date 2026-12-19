//! Opt-in composed shell workload: production GLES, retained art and damage.
use super::*;

const OUTPUT: &str = "Virtual-1";

fn timed_frame(session: &mut HeadlessSession) -> (u64, u64) {
    let start = crate::clock::measurement();
    // Age zero forces a complete output draw; an unchanged scene never turns
    // the workload into an empty damage-tracker operation.
    let token = session.submit_render_with_age(OUTPUT, Some(0));
    let submit = crate::clock::measured_since(start).as_nanos() as u64;
    let start = crate::clock::measurement();
    let frame = session.complete_render(token);
    let complete = crate::clock::measured_since(start).as_nanos() as u64;
    assert_eq!(
        frame.pixels.len(),
        frame.identity.width as usize * frame.identity.height as usize * 4
    );
    assert!(
        submit > 0 && complete > 0,
        "the workload must enable real measurement time"
    );
    assert!(!frame.damage.is_empty());
    assert!(frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p != &frame.pixels[..4]));
    (submit, complete)
}

/// How many frames since the last call composed and blurred a placed
/// backdrop, and how many drew the blur it kept.
fn take_blurs() -> [u64; 2] {
    let report = crate::performance::recorder().take().report();
    ["backdrop_blurs", "backdrop_blurs_kept"]
        .map(|name| report.counters.get(name).copied().unwrap_or(0))
}

#[test]
#[ignore = "opt-in composed-shell performance workload"]
fn render_themed_shell_scenes() {
    seeddesk_test_seal::seal_test!();
    let directory = PathBuf::from(
        std::env::var_os("SEEDDESK_APP_FRAME_DIR").expect("exported scene directory"),
    );
    let mut rows: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(directory.join("scenes.json")).unwrap()).unwrap();
    let scale = rows[0]["scale_percent"].as_u64().unwrap() as u32;
    let display = VirtualDisplay::new(
        OUTPUT,
        (1920 * scale / 100) as u16,
        (1080 * scale / 100) as u16,
    );
    let mut session = HeadlessSession::start(&[display]);
    let display = session.displays().remove(0);
    session
        .runtime
        .apply_display_configuration(&[crate::desktop_protocol::DisplayConfiguration {
            adaptive_sync: Default::default(),
            enabled: true,
            name: display.name,
            x: 0,
            y: 0,
            mode: display.mode,
            scale_percent: scale,
            primary: true,
            orientation: display.orientation,
            mirror_of: None,
        }])
        .unwrap();
    session.clock.measure_real_time();
    session.enable_software_rendering();
    let samples = rows[0]["warm_generation_ns"].as_array().unwrap().len();
    for row in &mut rows {
        let fixture: DesktopState = serde_json::from_slice(
            &fs::read(directory.join(row["fixture"].as_str().unwrap())).unwrap(),
        )
        .unwrap();
        let before = session.runtime.wayland.desktop_snapshot();
        let mut after = before.clone();
        // Keep canonical client/resource identities owned by the real session.
        // The fixture supplies actual generated shell art, not mock rectangles.
        after.appearance = fixture.appearance;
        after.scene = fixture.scene;
        after.scene_rasters = fixture.scene_rasters;
        after.scene_id = fixture.scene_id;
        after.background = fixture.background;
        after.background_rasters = fixture.background_rasters;
        after.background_id = fixture.background_id;
        after.capture_scene = fixture.capture_scene;
        after.capture_scene_rasters = fixture.capture_scene_rasters;
        after.capture_scene_id = fixture.capture_scene_id;
        after.capture_scene_plane = fixture.capture_scene_plane;
        after.focused_window = None;
        let after = session
            .runtime
            .prepare_gpu_migration(&before, after)
            .expect("the generated scene validates");
        session.runtime.apply_desktop_state(&after);
        let _ = take_blurs();
        let cold = timed_frame(&mut session);
        let mut cached_blurs = [0; 2];
        let mut reblur_blurs = [0; 2];
        let mut repaint_blurs = [0; 2];
        let mut reblur_submit = Vec::new();
        let mut reblur_complete = Vec::new();
        let mut warm_submit = Vec::new();
        let mut warm_complete = Vec::new();
        let mut repaint_submit = Vec::new();
        let mut repaint_complete = Vec::new();
        // Alternates cached draws, draws with only the placed backdrop's cached blur evicted, and
        // full retained-art rebuilds. The rebuild measures an explicit upper bound for shell
        // repaints, not a simulated hover.
        let duration = Duration::from_secs_f64(
            row["sustain_seconds_per_scene"].as_f64().unwrap_or(0.0) / samples as f64,
        );
        let mut operations = Vec::new();
        for _ in 0..samples {
            let start = crate::clock::measurement();
            let mut sums = [0_u64; 6];
            let mut count = 0;
            loop {
                let _ = take_blurs();
                let (submit, complete) = timed_frame(&mut session);
                sums[0] += submit;
                sums[1] += complete;
                let blurs = take_blurs();
                cached_blurs = [0, 1].map(|at| cached_blurs[at] + blurs[at]);
                // The same frame with only the kept blur forgotten: what
                // blurring every frame cost, beside what keeping it costs.
                session
                    .runtime
                    .virtual_outputs
                    .values_mut()
                    .for_each(|output| output.scene_art.forget_kept_blurs());
                let (submit, complete) = timed_frame(&mut session);
                sums[4] += submit;
                sums[5] += complete;
                let blurs = take_blurs();
                reblur_blurs = [0, 1].map(|at| reblur_blurs[at] + blurs[at]);
                session
                    .runtime
                    .virtual_outputs
                    .values_mut()
                    .for_each(|output| output.scene_art = ShellArtState::scene());
                let (submit, complete) = timed_frame(&mut session);
                sums[2] += submit;
                sums[3] += complete;
                let blurs = take_blurs();
                repaint_blurs = [0, 1].map(|at| repaint_blurs[at] + blurs[at]);
                count += 1;
                if crate::clock::measured_since(start) >= duration {
                    break;
                }
            }
            warm_submit.push(sums[0] / count);
            warm_complete.push(sums[1] / count);
            repaint_submit.push(sums[2] / count);
            repaint_complete.push(sums[3] / count);
            reblur_submit.push(sums[4] / count);
            reblur_complete.push(sums[5] / count);
            operations.push(count);
        }
        row["broker"] = serde_json::json!({"backend":session.software_backend(),
            "cold_submit_ns":cold.0,"cold_complete_ns":cold.1,
            "operations_per_sample":operations,"cached_submit_ns":warm_submit,"cached_complete_ns":warm_complete,
            "repaint_submit_ns":repaint_submit,"repaint_complete_ns":repaint_complete,
            "reblur_submit_ns":reblur_submit,"reblur_complete_ns":reblur_complete,
            "cached_backdrop_blurs_and_kept":cached_blurs,"reblur_backdrop_blurs_and_kept":reblur_blurs,"repaint_backdrop_blurs_and_kept":repaint_blurs});
    }
    println!("SHELL_RENDER {}", serde_json::to_string(&rows).unwrap());
}
