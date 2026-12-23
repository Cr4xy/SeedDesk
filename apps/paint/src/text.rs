//! The words on the window, drawn with the shared app text.
//!
//! Paint labels every tool, every command, and the readout that says how large
//! the picture is and which pixel the pointer is on, at the shared theme's
//! text sizes, which the person's text size preference scales. The face, the
//! rasterizer and the glyph cache are the shared crate's.

pub use seeddesk_app_drawing::text::{Align, Text};

#[cfg(test)]
mod tests {
    use super::Text;

    #[test]
    fn every_word_this_window_says_can_be_drawn_in_this_face() {
        // Include runtime-formatted strings with special glyphs (×, …, #) so the font
        // glyph-coverage check covers them too.
        let text = Text::new().expect("a font");
        let mut spoken = vec![
            crate::TITLE.to_owned(),
            "1024 × 768".to_owned(),
            "#2e3440".to_owned(),
            "Resize…".to_owned(),
        ];
        spoken.extend(
            crate::tool::Tool::ALL
                .iter()
                .map(|tool| (*tool).label().to_owned()),
        );
        spoken.extend(
            crate::app::Command::ALL
                .iter()
                .map(|command| (*command).label().to_owned()),
        );
        spoken.extend(
            crate::app::Command::ALL
                .iter()
                .map(|command| (*command).hint().to_owned()),
        );
        spoken.extend(
            crate::tool::Tool::ALL
                .iter()
                .map(|tool| (*tool).hint().to_owned()),
        );
        // Instantiate App layout targets to extract dynamic hover-panel copy (both toggle states
        // and size meanings) absent from static label tables.
        let mut app = crate::app::App::start().expect("a window");
        app.resized(1100, 760, 1);
        app.choose_tool(crate::tool::Tool::Rectangle);
        let layout = app.layout();
        let mut targets: Vec<crate::app::Target> = layout
            .commands
            .iter()
            .chain(layout.zoom.iter())
            .map(|(command, _)| crate::app::Target::Command(*command))
            .collect();
        targets.extend(
            layout
                .tools
                .iter()
                .map(|(tool, _)| crate::app::Target::Tool(*tool)),
        );
        targets.extend(
            layout
                .sizes
                .iter()
                .map(|(size, _)| crate::app::Target::Size(*size)),
        );
        targets.push(crate::app::Target::Filled);
        for filled in [false, true] {
            app.settings.filled = filled;
            for target in &targets {
                let area = layout.area_of(*target).expect("the control has a box");
                app.pointer_moved(f64::from(area.x) + 1.0, f64::from(area.y) + 1.0);
                app.tick(0);
                app.tick(10_000);
                let tip = app.tip().expect("the control is named");
                spoken.push(tip.name);
                spoken.push(tip.detail.to_owned());
            }
        }
        for line in spoken {
            assert!(text.can_draw(&line), "the face cannot draw all of {line:?}");
        }
    }
}
