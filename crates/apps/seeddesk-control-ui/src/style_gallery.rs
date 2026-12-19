// Form controls use the real form model and painter, over fixed rows.
#[test]
fn style_gallery_forms() {
    crate::shared::style_gallery::profiles(|profile| {
        let app = app(vec![
            Row::group_heading("general", "General"),
            Row::heading("group", "Preferences"),
            Row::text("reading", "The current settings"),
            Row::field("name", "Name", "Original"),
            Row::choice("enabled", "Use these settings", true, true),
            Row::choice("disabled", "Unavailable option", false, false),
            Row::dropdown(
                "program",
                "Opens with",
                vec![
                    crate::DropdownOption::new("program:one", "Text Editor"),
                    crate::DropdownOption::new("program:two", "Notepad"),
                ],
                Some(1),
                true,
            ),
            Row::button("save", "Save changes", true),
        ]);
        let pixels = painted(&app);
        crate::shared::style_gallery::keep(
            &format!("form-{profile}"),
            &pixels,
            app.width,
            app.height,
        );
    });
}
