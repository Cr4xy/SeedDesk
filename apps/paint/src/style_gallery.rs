#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let app = app();
        let (pixels, (width, height)) = painted(&app, 1);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            width,
            height,
        );
    });
}
