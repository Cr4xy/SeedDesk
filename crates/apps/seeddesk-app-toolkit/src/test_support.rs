//! Shared resource fixtures, and a program started without SeedDesk.
pub use seeddesk_app_storage::test_support::*;

/// Runs isolated_test_with simulating a standalone app outside SeedDesk: strips SeedDesk env vars,
/// sets a non-SeedDesk desktop, and hides installed runtime assets (including dev font copies).
pub fn outside_seeddesk_test(category: &str) -> Option<TestEnvironment> {
    isolated_test_with(category, |command| {
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy();
            if name.starts_with("SEEDDESK_") && !name.starts_with("SEEDDESK_ISOLATED_TEST") {
                command.env_remove(&*name);
            }
        }
        command.env("XDG_CURRENT_DESKTOP", "X-Cinnamon").env(
            seeddesk_ui::text_layout::fonts::WITHOUT_SEEDDESK_TEST_ENV,
            "1",
        );
    })
}

#[test]
fn a_test_outside_seeddesk_sees_no_seeddesk_and_still_draws_every_script() {
    use seeddesk_ui::text_layout::fonts;
    let Some(environment) = outside_seeddesk_test("outside-seeddesk") else {
        return;
    };
    assert_eq!(std::env::var_os("HOME"), Some(environment.home.into()));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        assert!(
            !name.starts_with("SEEDDESK_")
                || name.starts_with("SEEDDESK_ISOLATED_TEST")
                || name == fonts::WITHOUT_SEEDDESK_TEST_ENV,
            "a program started without SeedDesk has no {name}"
        );
    }
    assert_eq!(std::env::var("XDG_CURRENT_DESKTOP").unwrap(), "X-Cinnamon");
    // The CJK face is one of SeedDesk's installed runtime assets.
    assert!(fonts::face(fonts::CJK).is_none());
    assert!(fonts::fallbacks().iter().all(|face| face.id != fonts::CJK));
    // Without it, CJK text still lays out and draws, as missing-glyph boxes,
    // beside every script the compiled-in faces cover.
    let text = crate::text::Text::new().unwrap();
    let source = "Password 中文かな한글 क्षि";
    let line = text.layout_line(source, 22.0);
    assert!(!line.glyphs.is_empty());
    assert!(line.glyphs.iter().all(|glyph| glyph.face != fonts::CJK));
    assert!(line
        .glyphs
        .iter()
        .any(|glyph| glyph.face == fonts::DEVANAGARI));
    let mut pixels = vec![0; 600 * 60 * 4];
    let mut canvas = crate::canvas::Canvas::new(&mut pixels, 600, 60, 1);
    let ink = 0xffffffff; // theme-ratchet: content; any opaque ink shows drawn text.
    assert!(text.draw(&mut canvas, 5, 40, source, 22.0, ink) > 0);
    assert!(pixels.iter().any(|&byte| byte != 0));
}
