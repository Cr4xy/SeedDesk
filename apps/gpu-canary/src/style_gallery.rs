#[test]
fn style_gallery_main_window() {
    seeddesk_app_window::style_gallery::profiles(|profile| {
        let (width, height) = (640, 400);
        let mut pixels = vec![0; (width * height * 4) as usize];
        fill_with_the_canary(&mut pixels);
        seeddesk_app_window::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            width,
            height,
        );
    });
}
