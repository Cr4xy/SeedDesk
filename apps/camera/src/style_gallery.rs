// The real window painter over a fixed sentence, at every gallery profile.
#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let (mut window, events, _) = open();
        events.send(Event::Ended(State::NoCamera)).unwrap();
        window.turn();
        let frame = window.frame();
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &frame.pixels,
            frame.width,
            frame.height,
        );
    });
}
