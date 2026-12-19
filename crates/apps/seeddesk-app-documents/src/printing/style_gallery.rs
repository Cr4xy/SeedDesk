#[test]
fn style_gallery_printing() {
    crate::style_gallery::profiles(|profile| {
        for state in [
            "idle", "hovered", "pressed", "focused", "disabled", "selected",
        ] {
            if std::env::var_os(crate::frame_png::DIRECTORY).is_none() && state != "idle" {
                continue;
            }
            let mut flow = flow();
            if state != "disabled" {
                flow.settings.load(Snapshot {
                    printers: vec![printer("Office")],
                    ..Snapshot::default()
                });
            }
            flow.hovered = (state == "hovered").then_some(0);
            flow.pressed = (state == "pressed").then_some(0);
            flow.focus = if state == "focused" { 1 } else { 0 };
            let mut pixels = vec![0; 800 * 600 * 4];
            flow.paint(&mut Canvas::new(&mut pixels, 800, 600, 1));
            crate::style_gallery::keep(&format!("printing-{state}-{profile}"), &pixels, 800, 600);
        }
    });
}
