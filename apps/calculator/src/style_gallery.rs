#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut window = Window::typing("sin(30) + 42 / 7");
        window.paint();
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &window.bytes,
            WIDTH,
            HEIGHT,
        );
    });
}
