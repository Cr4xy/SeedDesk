//! Refresh-deadline reporting for the hot-reloadable Desktop generation.
//! Uses the fastest display's deadline in canonical state because one response can update multiple
//! outputs and must be ready for all of them.

use crate::stall_client::{
    FrameContext, FrameGuard, FrameSite, FrameTrigger, FrameView, Reporter, SeedDeskComponent,
};
use crate::{build_id, BrokerRequest, DesktopDisplay, DesktopEvent, Rect};

pub(super) struct Monitor {
    reporter: Reporter,
}

/// Whether the lock screen, machine lock, or desktop administrator password
/// prompt holds the keyboard in `request`'s state. Nothing is timed while any
/// of those stands.
#[must_use]
pub(super) fn private_request(request: &BrokerRequest) -> bool {
    let state = match request {
        BrokerRequest::Hello { .. } => return false,
        BrokerRequest::Restore { state, .. }
        | BrokerRequest::Key { state, .. }
        | BrokerRequest::Event { state, .. } => state,
    };
    state.appearance.lock_screen || state.appearance.credential_prompt || state.power.lock_required
}

impl Monitor {
    #[must_use]
    pub(super) fn new() -> Self {
        Self {
            reporter: Reporter::new(
                SeedDeskComponent::Desktop,
                build_id(),
                thread_cpu_nanoseconds,
            ),
        }
    }

    /// Begin timing a stateful request. Hello carries no display inventory and
    /// produces no shell frame, so it has no guessed deadline; private
    /// lock-screen and credential-prompt requests are not timed either.
    #[must_use]
    pub(super) fn request(&self, request: &BrokerRequest) -> Option<FrameGuard> {
        if private_request(request) {
            return None;
        }
        let (state, trigger) = match request {
            BrokerRequest::Hello { .. } => return None,
            BrokerRequest::Restore { state, .. } => (state, FrameTrigger::Restore),
            BrokerRequest::Key { state, .. } => (state, FrameTrigger::Keyboard),
            BrokerRequest::Event { state, event } => (state, event_trigger(event)),
        };
        fastest_display_context(&state.outputs, &state.displays, trigger)
            .map(|context| self.reporter.frame(context))
    }
}

fn thread_cpu_nanoseconds() -> Option<u64> {
    let reading = seeddesk_core::clock::measurement_cpu(seeddesk_core::clock::CpuClock::Thread)?;
    u64::try_from(reading.as_nanos()).ok()
}

fn event_trigger(event: &DesktopEvent) -> FrameTrigger {
    match event {
        DesktopEvent::RemoteInput { payload, .. } => event_trigger(payload),
        DesktopEvent::InputStreamEnded { .. } => FrameTrigger::Application,
        DesktopEvent::PointerMotion { .. }
        | DesktopEvent::PointerButton { .. }
        | DesktopEvent::PointerAxis { .. }
        | DesktopEvent::TouchpadSwipe { .. }
        | DesktopEvent::PointerCursorChanged
        | DesktopEvent::PointerAssistanceChanged { .. }
        | DesktopEvent::PointerAssistResult { .. }
        | DesktopEvent::DragStateChanged { .. } => FrameTrigger::Pointer,
        DesktopEvent::WidgetPickRequested { .. }
        | DesktopEvent::WidgetPickCancelled { .. }
        | DesktopEvent::WindowProcessPickRequested { .. }
        | DesktopEvent::WindowProcessPickCancelled { .. }
        | DesktopEvent::WidgetInspection { .. }
        | DesktopEvent::UiInventoryRequested { .. }
        | DesktopEvent::WidgetInventory { .. } => FrameTrigger::Inspection,
        DesktopEvent::StateChanged
        | DesktopEvent::WindowOverlayInput { .. }
        | DesktopEvent::WindowMoveRequested { .. }
        | DesktopEvent::WindowStateRequested { .. }
        | DesktopEvent::WindowProbe { .. }
        | DesktopEvent::WindowForceQuit { .. }
        | DesktopEvent::WindowFrameUnavailable { .. }
        | DesktopEvent::WindowRedrawn { .. }
        | DesktopEvent::WindowArrived { .. }
        | DesktopEvent::WindowActivationRequested { .. }
        | DesktopEvent::WindowAttentionRequested { .. } => FrameTrigger::Window,
        DesktopEvent::Clock { .. } | DesktopEvent::Frames { .. } => FrameTrigger::Clock,
        DesktopEvent::DisplayConfigurationChanged | DesktopEvent::Wake { .. } => {
            FrameTrigger::Animation
        }
        DesktopEvent::ActivationTokenReady { .. }
        | DesktopEvent::DesktopIntentRetained { .. }
        | DesktopEvent::ClipboardRead { .. }
        | DesktopEvent::ClipboardConverted { .. }
        | DesktopEvent::ClipboardPreservationFailed { .. }
        | DesktopEvent::ClipboardHistoryChanged
        | DesktopEvent::ClipboardHistoryFailed { .. }
        | DesktopEvent::TransferMediationRequested { .. }
        | DesktopEvent::TransferMediationDelivery { .. }
        | DesktopEvent::TransferMediationEnded { .. }
        | DesktopEvent::DesktopServiceRequest { .. }
        | DesktopEvent::DesktopServiceSubscriptionRestored { .. }
        | DesktopEvent::DesktopServiceRequestClosed { .. }
        | DesktopEvent::ServiceSocketAdopted { .. }
        | DesktopEvent::ServiceSocketRevoked { .. } => FrameTrigger::Service,
        DesktopEvent::DesktopCaptureStarted { .. }
        | DesktopEvent::DesktopImageCaptured { .. }
        | DesktopEvent::DesktopCaptureAudioLost { .. }
        | DesktopEvent::DesktopCaptureEnded { .. } => FrameTrigger::Capture,
        DesktopEvent::KeyboardChanged
        | DesktopEvent::TargetGeometryChanged
        | DesktopEvent::TextInput { .. }
        | DesktopEvent::TextInputReset { .. }
        | DesktopEvent::TextInputKey { .. } => FrameTrigger::Keyboard,
        DesktopEvent::InputRouting { input } => match input {
            seeddesk_core::desktop_protocol::InputRoutingEvent::Touch { .. }
            | seeddesk_core::desktop_protocol::InputRoutingEvent::Tablet { .. }
            | seeddesk_core::desktop_protocol::InputRoutingEvent::ClientContact { .. } => {
                FrameTrigger::Pointer
            }
            _ => FrameTrigger::Keyboard,
        },
        DesktopEvent::PowerChanged
        | DesktopEvent::BackgroundWorkChanged
        | DesktopEvent::PowerCompleted { .. }
        | DesktopEvent::SessionDirectiveRefused
        | DesktopEvent::SessionAuthenticationPrompt { .. }
        | DesktopEvent::SessionAuthenticated { .. }
        | DesktopEvent::SessionSuspending => FrameTrigger::Session,
        DesktopEvent::IdleInhibitorsChanged
        | DesktopEvent::ApplicationLaunchFailed { .. }
        | DesktopEvent::LaunchWaitsForAnswer { .. }
        | DesktopEvent::OperationalNotice { .. }
        | DesktopEvent::ThemeSynthVoices { .. }
        | DesktopEvent::ApplicationExited { .. }
        | DesktopEvent::ApplicationSessionControlChanged
        | DesktopEvent::PreparedExecutablesChanged
        | DesktopEvent::PersistentStateSaved { .. }
        | DesktopEvent::PersistentStateRead { .. }
        | DesktopEvent::PointerDevices { .. }
        | DesktopEvent::TabletDevices { .. }
        | DesktopEvent::BackgroundJobEnded { .. } => FrameTrigger::Application,
    }
}

fn fastest_display_context(
    outputs: &[Rect],
    displays: &[DesktopDisplay],
    trigger: FrameTrigger,
) -> Option<FrameContext> {
    outputs
        .iter()
        .zip(displays)
        .filter_map(|(output, display)| {
            let refresh_millihertz = u32::try_from(display.mode.refresh_mhz).ok()?;
            (refresh_millihertz > 0).then_some(FrameContext {
                site: FrameSite::ShellUpdate,
                trigger,
                view: FrameView::DesktopShell,
                refresh_millihertz,
                logical_width: output.width,
                logical_height: output.height,
                scale_percent: u16::try_from(display.scale_percent.clamp(25, 800)).unwrap_or(100),
                monitored: true,
            })
        })
        .max_by_key(|context| context.refresh_millihertz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DisplayMode;

    fn display(refresh_millihertz: i32, scale_percent: u32, primary: bool) -> DesktopDisplay {
        let mode = DisplayMode {
            width: 3_840,
            height: 2_160,
            refresh_mhz: refresh_millihertz,
        };
        DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            orientation: Default::default(),
            mirror_of: None,
            name: format!("fixture-{refresh_millihertz}"),
            modes: vec![mode],
            mode,
            scale_percent,
            primary,
        }
    }

    #[test]
    fn a_shell_update_uses_the_fastest_real_display_deadline_and_context() {
        let context = fastest_display_context(
            &[
                Rect {
                    x: 0,
                    y: 0,
                    width: 1_920,
                    height: 1_080,
                },
                Rect {
                    x: 1_920,
                    y: 0,
                    width: 1_966,
                    height: 823,
                },
            ],
            &[display(60_000, 100, true), display(165_000, 175, false)],
            FrameTrigger::Pointer,
        )
        .expect("a monitored shell update");

        assert_eq!(
            context,
            FrameContext {
                site: FrameSite::ShellUpdate,
                trigger: FrameTrigger::Pointer,
                view: FrameView::DesktopShell,
                refresh_millihertz: 165_000,
                logical_width: 1_966,
                logical_height: 823,
                scale_percent: 175,
                monitored: true,
            }
        );
    }

    #[test]
    fn a_shell_with_no_real_display_has_no_guessed_deadline() {
        assert!(fastest_display_context(&[], &[], FrameTrigger::Update).is_none());
        assert!(fastest_display_context(
            &[Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            }],
            &[display(0, 100, true)],
            FrameTrigger::Update,
        )
        .is_none());
    }

    #[test]
    fn private_request_matches_lock_screen_credential_prompt_and_lock_required() {
        use seeddesk_core::desktop_protocol::{
            KeyInputSource, KeyPress, ShortcutKeyState, ShortcutModifiers, DESKTOP_API_VERSION,
        };
        use seeddesk_core::model::Point;

        let sample_key = KeyPress {
            press_serial: 1,
            modifiers: ShortcutModifiers::default(),
            other_modifiers: false,
            physical_modifiers: None,
            evdev_code: 30,
            keysym: 0,
            state: ShortcutKeyState::Pressed,
            broker_owned: false,
            remote: false,
            text: Some('a'),
        };
        let hello = BrokerRequest::Hello {
            api_version: DESKTOP_API_VERSION,
            session_home: "/home/fixture".to_owned(),
            session_user: "fixture".to_owned(),
            seeddesk_checkout: None,
        };
        assert!(!private_request(&hello));

        let base = crate::desktop::tests::screen_state(Point { x: 0.0, y: 0.0 }, &[]);
        let key_req = |state| BrokerRequest::Key {
            state,
            key: sample_key,
            source: KeyInputSource::Physical,
        };
        let event_req = |state| BrokerRequest::Event {
            state,
            event: DesktopEvent::StateChanged,
        };
        let restore_req = |state| BrokerRequest::Restore {
            state,
            repository_catalog: None,
        };

        assert!(!private_request(&key_req(base.clone())));
        assert!(!private_request(&event_req(base.clone())));
        assert!(!private_request(&restore_req(base.clone())));

        let mut locked = base.clone();
        locked.appearance.lock_screen = true;
        assert!(private_request(&key_req(locked.clone())));
        assert!(private_request(&event_req(locked.clone())));
        assert!(private_request(&restore_req(locked)));

        let mut prompt = base.clone();
        prompt.appearance.credential_prompt = true;
        assert!(private_request(&key_req(prompt.clone())));
        assert!(private_request(&event_req(prompt.clone())));
        assert!(private_request(&restore_req(prompt)));

        let mut required = base;
        required.power.lock_required = true;
        assert!(private_request(&key_req(required.clone())));
        assert!(private_request(&event_req(required.clone())));
        assert!(private_request(&restore_req(required)));
    }
}
