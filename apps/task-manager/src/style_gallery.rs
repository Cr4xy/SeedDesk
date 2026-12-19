// The real main-window painter over a fixed fixture, at every gallery profile.
#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let app = app();
        let mut window = Window::new(app.width, app.height);
        frame(&mut window.canvas(), &app);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &window.bytes,
            window.width,
            window.height,
        );
    });
}
