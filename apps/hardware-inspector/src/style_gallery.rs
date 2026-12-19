#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let (app, _scratch) = app("style-gallery");
        let (pixels, width, height) = painted(&app);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            width,
            height,
        );
    });
}
