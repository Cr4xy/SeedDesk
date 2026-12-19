//! Policy for scaling fixed-resolution game surfaces (e.g. Proton/Wine) into their windows.
//! Programs are allowlisted by client class, main-window title prefix, and fixed size so fixed-size
//! dialogs are never stretched.

use seeddesk_core::{
    desktop_protocol::{ContentScaling, DesktopState, DesktopWindow, WindowContentFit, WindowSize},
    model::Rect,
};

struct FixedPictureProgram {
    client_app_id: &'static str,
    /// Required because Wine shares the game's client_app_id across helper windows.
    title_prefix: &'static str,
    scaling: ContentScaling,
}

const FIXED_PICTURE_PROGRAMS: &[FixedPictureProgram] = &[
    // Steam/Proton shares steam_app_881100 across Wine helpers; Noita renders unscaled at top-left
    // and expects pixelated scaling.
    FixedPictureProgram {
        client_app_id: "steam_app_881100",
        title_prefix: "Noita",
        scaling: ContentScaling::Pixelated,
    },
];

/// Returns the fixed picture size only for a drawn, standalone (unowned) main window matching an
/// allowlisted program's title prefix and declaring a single size.
pub fn fixed_picture_size(window: &DesktopWindow) -> Option<WindowSize> {
    fixed_picture(window).map(|(size, _)| size)
}

fn fixed_picture(window: &DesktopWindow) -> Option<(WindowSize, &'static FixedPictureProgram)> {
    let program = FIXED_PICTURE_PROGRAMS
        .iter()
        .find(|program| program.client_app_id == window.client_app_id)?;
    if !window.mapped || window.parent.is_some() || !window.title.starts_with(program.title_prefix)
    {
        return None;
    }
    Some((window.size_limits.fixed()?, program))
}

/// Builds content-fit presentation without instructing the client to resize; crops from the surface
/// origin to the fixed picture size so client padding is cut off rather than scaled.
pub fn window_content_fit(window: &DesktopWindow) -> Option<WindowContentFit> {
    let (size, program) = fixed_picture(window)?;
    Some(WindowContentFit {
        client: None,
        source: Rect {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        },
        scaling: program.scaling,
    })
}

/// Recomputes every window's content fit purely from current state during scene composition so late
/// titles, resolution changes, and replaced generations converge identically.
pub fn settle_window_content_fits(state: &mut DesktopState) {
    for window in &mut state.windows {
        let fit = window_content_fit(window);
        if window.presentation.content_fit != fit {
            window.presentation.content_fit = fit;
        }
    }
}
