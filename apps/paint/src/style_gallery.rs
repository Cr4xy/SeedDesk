/// The window as it opens, its Resize and Export panels, its colour picker, a selection being worked on, and
/// a picture with everything that points things out on it.
#[test]
fn style_gallery_main_window() {
    type Open = fn(&mut App);
    let states: [(&str, Open); 9] = [
        ("main", |_| {}),
        ("resize", |app| app.run(Command::Resize)),
        ("export", |app| app.run(Command::ExportJpeg)),
        ("export-background", |app| {
            app.image.set(0, 0, crate::image::TRANSPARENT);
            app.secondary = crate::test_support::BLUE;
            app.run(Command::ExportJpeg);
        }),
        ("picker", |app| {
            let (x, y) = app.layout().primary.middle();
            app.pointer_pressed(x, y, false);
            app.pointer_released(x, y, 0);
            assert!(app.picking().is_some());
        }),
        ("selection", |app| {
            app.choose_tool(Tool::Select);
            app.selection = Some(Rect::new(120, 90, 240, 160));
        }),
        ("callouts", |app| {
            annotate(app);
            app.choose_tool(Tool::Callout);
            assert_eq!(app.next_callout, 7);
        }),
        ("words", |app| {
            annotate(app);
            app.choose_tool(Tool::Text);
            app.settings.backed = true;
            app.settings.bold = true;
            app.settings.text_size = 32;
            type_at(app, (420, 330), "Every line stands\non one box");
            assert!(app.lettering.is_some());
        }),
        ("boxes", |app| {
            annotate(app);
            app.choose_tool(Tool::Rectangle);
        }),
    ];
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        for (state, open) in states {
            let mut app = app();
            open(&mut app);
            let (pixels, (width, height)) = painted(&app, 1);
            seeddesk_app_widgets::style_gallery::keep(
                &format!("{state}-{profile}"),
                &pixels,
                width,
                height,
            );
        }
    });
}

fn type_at(app: &mut App, at: (i32, i32), words: &str) {
    use seeddesk_app_widgets::field_input::Host;
    let (x, y) = crate::test_support::at(app, at.0, at.1);
    app.pointer_pressed(x, y, false);
    app.pointer_released(x, y, 0);
    let text = std::rc::Rc::clone(&app.text);
    let mut host = crate::app::FieldHost { app, text: &text };
    assert!(host.insert_field_text(words));
    host.text_field_changed();
}

/// Boxes of every corner and outline, callouts of every size in dark and light colours, and words
/// plain and on a box, over something busy.
fn annotate(app: &mut App) {
    use crate::tool::{Corners, CALLOUT_SIZES};
    let busy = [
        0xff2e_3440, // theme-ratchet: content
        0xff88_c0d0, // theme-ratchet: content
        0xff3b_4252, // theme-ratchet: content
    ];
    for (row, colour) in (0..).zip(busy) {
        app.image
            .fill(
                Rect::new(400, row * 70, 400, 70),
                colour,
                crate::image::Paint::Replace,
            )
            .unwrap();
    }
    let pull = |app: &mut App, from: (i32, i32), to: (i32, i32)| {
        let (x, y) = crate::test_support::at(app, from.0, from.1);
        app.pointer_pressed(x, y, false);
        crate::test_support::moved(app, to.0, to.1);
        let (x, y) = crate::test_support::at(app, to.0, to.1);
        app.pointer_released(x, y, 0);
    };
    app.settings.colour = 0xffff_0000; // theme-ratchet: content
    for (column, corners) in (0..).zip(Corners::ALL) {
        for (row, dashes) in (0..).zip(Dashes::ENDLESS) {
            app.choose_tool(Tool::Rectangle);
            app.settings.corners = corners;
            app.settings.dashes = dashes;
            let left = 30 + column * 120;
            pull(app, (left, 30 + row * 80), (left + 90, 85 + row * 80));
        }
    }
    app.choose_tool(Tool::Ellipse);
    app.settings.dashes = Dashes::Dashed;
    pull(app, (30, 290), (170, 360));
    app.choose_tool(Tool::Callout);
    for (index, (size, colour)) in (0..).zip(CALLOUT_SIZES.into_iter().zip([
        0xffff_ffff, // theme-ratchet: content
        0xffff_0000, // theme-ratchet: content
        0xffff_ff00, // theme-ratchet: content
        0xff00_00ff, // theme-ratchet: content
    ])) {
        app.settings.callout_size = size;
        app.settings.colour = colour;
        let x = 450 + index * 85;
        pull(app, (x, 60), (x, 60));
    }
    app.settings.callout_size = 32;
    app.settings.colour = 0xffff_0000; // theme-ratchet: content
    pull(app, (460, 170), (640, 250));
    app.settings.colour = 0xffff_ffff; // theme-ratchet: content
    pull(app, (700, 170), (650, 170));
    app.settings.colour = 0xff00_0000; // theme-ratchet: content
    app.choose_tool(Tool::Text);
    type_at(app, (60, 420), "Plain words\nin two lines");
    app.key(&named(Key::Enter));
    app.settings.bold = true;
    type_at(app, (60, 500), "Bold words");
    app.key(&named(Key::Enter));
    app.settings.backed = true;
    type_at(app, (430, 120), "On a box");
    app.choose_tool(Tool::Brush);
    app.settings.backed = false;
    app.settings.bold = false;
}
