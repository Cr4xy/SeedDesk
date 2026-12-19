//! Settings' Accessibility page asking for, and changing, the assistance the
//! desktop itself gives (`seeddesk_ui::accessibility::service`): the screen
//! reader, screen magnification and the keyboard aids.

use super::*;
use seeddesk_ui::accessibility::service::{self as accessibility_service, Aids, Change};

pub(super) fn accessibility_aids(state: &DesktopState) -> Aids {
    let zoom = persistent_state(state).zoom;
    let bounce = persistent_state(state).bounce_keys;
    let slow = persistent_state(state).slow_keys;
    Aids {
        screen_reader: screen_reader_on(state),
        screen_reader_installed: crate::screen_reader::screen_reader_program().is_some(),
        zoom: zoom.on,
        zoom_percent: zoom.percent,
        zoom_follow: zoom.follow,
        zoom_tracking: zoom_target(state).tracking,
        bounce_keys: bounce.on,
        bounce_delay_ms: bounce.delay_ms,
        bounce_behavior: bounce.behavior,
        sticky_keys: persistent_state(state).sticky_keys,
        slow_keys: slow.on,
        slow_delay_ms: slow.delay_ms,
        mouse_keys: persistent_state(state).mouse_keys,
        dwell: persistent_state(state).dwell.normalized(),
        dwell_status: dwell_status(),
    }
}

/// Answer the Accessibility page. Only Settings asks; the broker names the
/// application, so no other program can turn the screen reader on.
pub(super) fn handle_accessibility_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Some(call) =
        decode_service_call::<accessibility_service::Request>(body, descriptor, |call| {
            call.service == accessibility_service::SERVICE
                && call.version == accessibility_service::VERSION
        })
    else {
        return accessibility_answer(
            request,
            &accessibility_service::Reply::Unavailable {
                reason:
                    "Settings and the desktop need matching versions. Close and reopen Settings."
                        .into(),
            },
        );
    };
    let effect = match call.change {
        Some(Change::ScreenReader { on }) if on != screen_reader_on(state) => {
            toggle_screen_reader(state)
        }
        Some(Change::Zoom { on, percent }) => {
            choose_zoom(state, on, percent);
            DesktopAction::None
        }
        Some(Change::ZoomEnabled { on }) => {
            let current = persistent_state(state).zoom;
            choose_zoom(state, on, current.percent);
            DesktopAction::None
        }
        Some(Change::ZoomPercent { percent }) => {
            let current = persistent_state(state).zoom;
            choose_zoom(state, current.on, percent);
            DesktopAction::None
        }
        Some(Change::ZoomFollow { follow }) => {
            choose_zoom_follow(state, follow);
            DesktopAction::None
        }
        Some(Change::BounceKeys { on, delay_ms }) => {
            choose_bounce_keys(state, on, delay_ms);
            DesktopAction::None
        }
        Some(Change::BounceEnabled { on }) => {
            let current = persistent_state(state).bounce_keys;
            choose_bounce_keys(state, on, current.delay_ms);
            DesktopAction::None
        }
        Some(Change::BounceDelay { delay_ms }) => {
            let current = persistent_state(state).bounce_keys;
            choose_bounce_keys(state, current.on, delay_ms);
            DesktopAction::None
        }
        Some(Change::BounceBehavior { behavior }) => {
            choose_bounce_behavior(state, behavior);
            DesktopAction::None
        }
        Some(Change::StickyKeys { on }) => {
            choose_sticky_keys(state, on);
            DesktopAction::None
        }
        Some(Change::SlowKeys { on, delay_ms }) => {
            choose_slow_keys(state, on, delay_ms);
            DesktopAction::None
        }
        Some(Change::SlowEnabled { on }) => {
            let current = persistent_state(state).slow_keys;
            choose_slow_keys(state, on, current.delay_ms);
            DesktopAction::None
        }
        Some(Change::SlowDelay { delay_ms }) => {
            let current = persistent_state(state).slow_keys;
            choose_slow_keys(state, current.on, delay_ms);
            DesktopAction::None
        }
        Some(Change::MouseKeys { on }) => choose_mouse_keys(state, on),
        Some(Change::Dwell { settings }) => choose_dwell(state, settings),
        Some(Change::DwellControl { control }) => control_dwell(state, control),
        _ => DesktopAction::None,
    };
    let reply = accessibility_service::Reply::Current {
        aids: accessibility_aids(state),
    };
    desktop_actions([accessibility_answer(request, &reply), effect])
}

fn accessibility_answer(request: u64, reply: &accessibility_service::Reply) -> DesktopAction {
    json_service_reply(request, reply)
}
