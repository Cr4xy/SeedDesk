#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut app = App::for_test();
        app.resized(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let (pixels, width, height) = painted(&mut app);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            width,
            height,
        );
    });
}
