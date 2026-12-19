#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut window = fixture::window(fixture::lapped("style-gallery", 3));
        let picture = window.repaint();
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &picture.pixels,
            picture.width,
            picture.height,
        );
    });
}
