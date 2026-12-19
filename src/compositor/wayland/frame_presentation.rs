//! What the window covering a whole display asks of that display's frames.
//!
//! Two standard hints reach the broker here. `wp_content_type_v1`, served by
//! Smithay, says a surface shows a game, a video or a photo.
//! `wp_tearing_control_v1`, served below, says a surface would rather have its
//! frames shown at once than wait for vertical blank. Both are double-buffered
//! surface state applied on commit, and both are hints: the broker may ignore
//! them, and the person's display settings decide whether adaptive sync is
//! used at all.
//!
//! A display is *immersive* while one presented window covers all of it and
//! that window is fullscreen or declares game or video content. Only then may
//! the display vary its refresh rate, and only that window's tearing hint is
//! honoured. Anything else on the display — a window beside it, or a window
//! stacked above part of it — keeps ordinary vsync presentation.

use super::*;
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type as ContentType;
pub(crate) use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1,
    wp_tearing_control_v1::{self, WpTearingControlV1},
};
use smithay::wayland::content_type::ContentTypeSurfaceCachedState;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

pub(crate) const TEARING_CONTROL_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PresentationHint {
    #[default]
    Vsync,
    Async,
}

/// Double-buffered tearing hint, applied with the surface's commit.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SurfaceTearingHint {
    hint: PresentationHint,
}

impl smithay::wayland::compositor::Cacheable for SurfaceTearingHint {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Default)]
struct TearingControlAttached(AtomicBool);

pub(crate) struct TearingControlData {
    surface: smithay::reexports::wayland_server::Weak<WlSurface>,
}

fn set_pending_hint(surface: &WlSurface, hint: PresentationHint) {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceTearingHint>()
            .pending()
            .hint = hint;
    });
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for WaylandState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpTearingControlManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for WaylandState {
    fn request(
        _: &mut Self,
        _: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } => {
                let duplicate = smithay::wayland::compositor::with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(TearingControlAttached::default);
                    states
                        .data_map
                        .get::<TearingControlAttached>()
                        .unwrap()
                        .0
                        .swap(true, AtomicOrdering::Relaxed)
                });
                if duplicate {
                    manager.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "the surface already has a tearing control object",
                    );
                    return;
                }
                init.init(
                    id,
                    TearingControlData {
                        surface: surface.downgrade(),
                    },
                );
            }
            wp_tearing_control_manager_v1::Request::Destroy => {}
            _ => unreachable!("tearing control manager version 1 has no other request"),
        }
    }
}

impl Dispatch<WpTearingControlV1, TearingControlData> for WaylandState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &TearingControlData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Ok(surface) = data.surface.upgrade() else {
            return;
        };
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                // An unknown value is a newer hint this version cannot honour;
                // vsync is always a correct presentation.
                let hint = match hint.into_result() {
                    Ok(wp_tearing_control_v1::PresentationHint::Async) => PresentationHint::Async,
                    _ => PresentationHint::Vsync,
                };
                set_pending_hint(&surface, hint);
            }
            wp_tearing_control_v1::Request::Destroy => {}
            _ => unreachable!("tearing control version 1 has no other request"),
        }
    }

    fn destroyed(
        _: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        _: &WpTearingControlV1,
        data: &TearingControlData,
    ) {
        // The protocol resets the hint to vsync on the surface's next commit
        // and lets a new tearing-control object be created for it.
        let Ok(surface) = data.surface.upgrade() else {
            return;
        };
        set_pending_hint(&surface, PresentationHint::Vsync);
        smithay::wayland::compositor::with_states(&surface, |states| {
            if let Some(attached) = states.data_map.get::<TearingControlAttached>() {
                attached.0.store(false, AtomicOrdering::Relaxed);
            }
        });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputPresentation {
    /// One fullscreen window, or one declaring game or video content, covers
    /// the whole display.
    pub(crate) immersive: bool,
    pub(crate) tearing: bool,
}

pub(crate) fn output_presentation(
    covers_output: bool,
    fullscreen: bool,
    content: ContentType,
    hint: PresentationHint,
) -> OutputPresentation {
    let immersive =
        covers_output && (fullscreen || matches!(content, ContentType::Game | ContentType::Video));
    OutputPresentation {
        immersive,
        tearing: immersive && hint == PresentationHint::Async,
    }
}

fn covers(window: Rect, output: Rect) -> bool {
    window.x <= output.x
        && window.y <= output.y
        && window.right() >= output.right()
        && window.bottom() >= output.bottom()
}

impl WaylandState {
    /// The presentation the topmost presented window intersecting `output`
    /// asks for. A display nothing covers whole is never immersive.
    pub(crate) fn output_presentation(&self, output: Rect) -> OutputPresentation {
        let Some(window) = self.windows.iter().rev().find(|window| {
            window.presented() && logical_intersection(window.rectangle, output).is_some()
        }) else {
            return OutputPresentation::default();
        };
        let Some(surface) = window.surface() else {
            return OutputPresentation::default();
        };
        let (content, hint) = smithay::wayland::compositor::with_states(&surface, |states| {
            (
                *states
                    .cached_state
                    .get::<ContentTypeSurfaceCachedState>()
                    .current()
                    .content_type(),
                states
                    .cached_state
                    .get::<SurfaceTearingHint>()
                    .current()
                    .hint,
            )
        });
        output_presentation(
            covers(window.rectangle, output),
            window.presentation.fullscreen,
            content,
            hint,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_covering_fullscreen_or_declared_game_window_is_immersive() {
        use PresentationHint::{Async, Vsync};
        let cases = [
            (true, true, ContentType::None, Vsync, true, false),
            (true, false, ContentType::Game, Async, true, true),
            (true, false, ContentType::Video, Vsync, true, false),
            (true, false, ContentType::Photo, Async, false, false),
            (true, false, ContentType::None, Async, false, false),
            (false, true, ContentType::Game, Async, false, false),
        ];
        for (covers_output, fullscreen, content, hint, immersive, tearing) in cases {
            assert_eq!(
                output_presentation(covers_output, fullscreen, content, hint),
                OutputPresentation { immersive, tearing },
                "covers={covers_output} fullscreen={fullscreen} content={content:?} hint={hint:?}"
            );
        }
    }

    #[test]
    fn covering_means_every_edge_of_the_display() {
        let output = Rect {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
        };
        assert!(covers(output, output));
        assert!(covers(
            Rect {
                x: 1900,
                y: -10,
                width: 2600,
                height: 1460
            },
            output
        ));
        assert!(!covers(
            Rect {
                height: 1439,
                ..output
            },
            output
        ));
    }
}
