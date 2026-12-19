#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let (mut app, _scratch) = App::scratch("style-gallery");
        window(&mut app);
        app.focused = true;
        app.new_local_tab();
        for character in
            "Notes for the new design\nKeep the text clear and the controls easy to find.".chars()
        {
            app.key(&crate::app::KeyPress {
                text: Some(character.to_string()),
                ..crate::app::KeyPress::default()
            });
        }
        let mut fonts = Fonts::load().unwrap();
        let (_, pixels) = painted(&mut app, &mut fonts);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            app.width,
            app.height,
        );
    });
}
