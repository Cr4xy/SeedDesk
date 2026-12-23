//! Screen reader, magnification, and keyboard aids use the desktop accessibility service with
//! single-field updates merged server-side in one turn.
//! High contrast, reduced motion, and pointer size use appearance read-modify-CAS over the exact
//! read revision so concurrent edits are refused rather than overwritten.

use crate::localization::{text as t, Failure, Failures};
use crate::pages::saved_appearance::{self, Relay};

use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::accessibility::service::{
    self as accessibility, Aids, Change, ZoomFollow, ZoomTracking,
};
use seeddesk_ui::appearance::{CursorSize, Preferences, Snapshot};

// The new GUI uses these exact action IDs; parsing/validation stays here.
pub const DWELL_DELAY_CHOICES: [(u32, &str); 4] = [
    (600, "dwell-delay-600"),
    (1000, "dwell-delay-1000"),
    (1500, "dwell-delay-1500"),
    (2000, "dwell-delay-2000"),
];
pub const DWELL_RADIUS_CHOICES: [(u32, &str); 3] = [
    (4, "dwell-radius-4"),
    (8, "dwell-radius-8"),
    (16, "dwell-radius-16"),
];

const ZOOM_FOLLOW_CHOICES: [(&str, &str, ZoomFollow); 3] = [
    ("zoom-follow-pointer", "Follow pointer", ZoomFollow::Pointer),
    (
        "zoom-follow-focus",
        "Follow keyboard focus",
        ZoomFollow::KeyboardFocus,
    ),
    (
        "zoom-follow-caret",
        "Follow text cursor",
        ZoomFollow::TextCaret,
    ),
];

pub struct Settings {
    relay: Relay,
    aids: Option<Aids>,
    appearance: Option<Snapshot>,
    failures: Failures,
}

impl Settings {
    pub fn new() -> Self {
        Self {
            relay: saved_appearance::desktop(),
            aids: None,
            appearance: None,
            failures: Failures::default(),
        }
    }

    fn call<T: serde::de::DeserializeOwned>(
        &mut self,
        request: &impl serde::Serialize,
    ) -> Result<T, Failure> {
        saved_appearance::call(&mut self.relay, request)
    }

    fn ask_aids(&mut self, change: Option<Change>) -> Result<(), Failure> {
        let reason = match self.call(&accessibility::Request::new(change)) {
            Ok(accessibility::Reply::Current { aids }) => {
                self.aids = Some(aids);
                return Ok(());
            }
            Ok(accessibility::Reply::Unavailable { reason }) => reason.into(),
            Err(reason) => reason,
        };
        self.aids = None;
        Err(reason)
    }

    /// Ask for `change` once. One that was refused, or never answered, leaves unknown what the
    /// desktop does now, so the page reads that rather than showing what it did before.
    fn change_aids(&mut self, change: Change) {
        if let Err(reason) = self.ask_aids(Some(change)) {
            self.failures.refuse(reason);
            if let Err(reason) = self.ask_aids(None) {
                self.failures.read(Err(reason));
            }
        }
    }

    fn read(&mut self) {
        let aids = self.ask_aids(None);
        let appearance = self.ask_appearance();
        self.failures.read(aids.and(appearance));
    }

    fn dwell_action(&mut self, id: &str) {
        use seeddesk_ui::accessibility::dwell::{DwellAction, DwellControl};
        let Some(aids) = self.aids else {
            return;
        };
        let mut settings = aids.dwell;
        let control = match id {
            "dwell-pause" => Some(DwellControl::Pause),
            "dwell-resume" => Some(DwellControl::Resume),
            "dwell-cancel" => Some(DwellControl::Cancel),
            "dwell-primary" => Some(DwellControl::SelectAction {
                action: DwellAction::PrimaryClick,
            }),
            "dwell-secondary" => Some(DwellControl::SelectAction {
                action: DwellAction::SecondaryClick,
            }),
            "dwell-drag" => Some(DwellControl::SelectAction {
                action: DwellAction::Drag,
            }),
            _ => None,
        };
        if let Some(control) = control {
            if aids.dwell.on {
                self.change_aids(Change::DwellControl { control });
            }
            return;
        }
        if id == "dwell-on" {
            settings.on = !aids.dwell.on;
        } else if let Some((delay, _)) =
            DWELL_DELAY_CHOICES.iter().find(|(_, action)| *action == id)
        {
            settings.delay_ms = *delay;
        } else if let Some((radius, _)) = DWELL_RADIUS_CHOICES
            .iter()
            .find(|(_, action)| *action == id)
        {
            settings.tolerance_px = *radius;
        } else {
            return;
        }
        if settings != aids.dwell {
            self.change_aids(Change::Dwell { settings });
        }
    }

    /// This page shows its last service reply; it does not subscribe or poll.
    fn zoom_tracking_text(&self) -> &'static str {
        t(match self.aids {
            None if self.failures.unread() => {
                "Magnification status is unavailable. Refresh to try again."
            }
            None => "Magnification status has not been read yet.",
            Some(aids) => match aids.zoom_tracking {
                ZoomTracking::Disabled => "Last checked: magnification is off.",
                ZoomTracking::Pointer => "Last checked: following pointer.",
                ZoomTracking::Following => match aids.zoom_follow {
                    ZoomFollow::Pointer => "Last checked: following pointer.",
                    ZoomFollow::KeyboardFocus => "Last checked: following keyboard focus.",
                    ZoomFollow::TextCaret => "Last checked: following text cursor.",
                },
                ZoomTracking::Unavailable => {
                    "Last checked: target position unavailable; following pointer."
                }
                ZoomTracking::Offscreen => "Last checked: target is offscreen; following pointer.",
            },
        })
    }

    fn ask_appearance(&mut self) -> Result<(), Failure> {
        saved_appearance::read(&mut self.relay, &mut self.appearance)
    }

    fn change_appearance(&mut self, change: impl FnOnce(&mut Preferences)) {
        if let Err(reason) = saved_appearance::change(&mut self.relay, &mut self.appearance, change)
        {
            self.failures.refuse(reason);
        }
    }
}

fn delay_label(held: bool, delay_ms: u32) -> String {
    if delay_ms.is_multiple_of(1000) {
        crate::localization::message(
            if held {
                "delay-held-seconds"
            } else {
                "delay-within-seconds"
            },
            &[("delay", &(delay_ms / 1000).to_string())],
        )
    } else {
        crate::localization::message(
            if held {
                "delay-held-milliseconds"
            } else {
                "delay-within-milliseconds"
            },
            &[("delay", &delay_ms.to_string())],
        )
    }
}

impl Model for Settings {
    fn view(&self) -> View {
        let mut rows = vec![
            Row::text(
                "scope",
                t("Help with reading the screen, seeing it and finding the pointer, for SeedDesk's desktop and its apps."),
            ),
            Row::group_heading("reader-heading", t("Screen reader")),
        ];
        let aids = self.aids.unwrap_or_default();
        rows.push(Row::check(
            "screen-reader",
            t("Read the screen aloud (Super+Alt+S)"),
            aids.screen_reader,
            self.aids.is_some_and(|aids| aids.screen_reader_installed),
        ));
        if self.aids.is_some_and(|aids| !aids.screen_reader_installed) {
            rows.push(
                Row::text(
                    "reader-missing",
                    t("The Orca screen reader is not installed. Install the orca package to use it."),
                )
                .indented(),
            );
        }
        rows.push(
            Row::text(
                "reader-keys",
                t("Orca reads the bar, its menus, the lock screen and SeedDesk's apps. Super+B moves the keyboard to the bar; Tab and the arrow keys walk its controls, Enter presses one and Escape gives the keyboard back."),
            )
            .indented(),
        );
        rows.push(
            Row::text(
                "reader-privacy",
                t("While Orca runs, other programs running as you can read what you type. Typing at the lock screen and in administrator prompts is never passed on."),
            )
            .indented(),
        );
        rows.push(Row::group_heading(
            "zoom-heading",
            t("Screen magnification"),
        ));
        rows.push(Row::check(
            "zoom",
            t("Magnify the screen (Super+Alt+8)"),
            aids.zoom,
            self.aids.is_some(),
        ));
        for percent in accessibility::ZOOM_STEPS {
            rows.push(
                Row::choice(
                    format!("zoom-{percent}"),
                    format!("{percent}%"),
                    aids.zoom_percent == percent,
                    self.aids.is_some(),
                )
                .in_group("zoom-amount")
                .indented(),
            );
        }
        rows.push(Row::heading("zoom-follow-heading", t("What magnification follows")).indented());
        for (id, label, follow) in ZOOM_FOLLOW_CHOICES {
            rows.push(
                Row::choice(
                    id,
                    t(label),
                    self.aids.is_some_and(|aids| aids.zoom_follow == follow),
                    self.aids.is_some(),
                )
                .in_group("zoom-follow")
                .indented(),
            );
        }
        rows.push(Row::text("zoom-tracking", self.zoom_tracking_text()).indented());
        rows.push(
            Row::text(
                "zoom-keys",
                t("Choose what magnification follows. Super+Alt+= and Super+Alt+- magnify more and less."),
            )
            .indented(),
        );
        {
            use seeddesk_ui::accessibility::dwell::{DwellAction, DwellPhase};
            // Dwell clicking: rest the pointer and what is under it is
            // pressed. The state line is what the desktop last answered,
            // never a countdown this page keeps ticking.
            let loaded = self.aids.is_some();
            let dwell = aids.dwell;
            let status = aids.dwell_status;
            rows.push(Row::group_heading("dwell-heading", t("Dwell clicking")));
            rows.push(Row::check(
                "dwell-on",
                t("Click by resting the pointer"),
                dwell.on,
                loaded,
            ));
            rows.push(Row::heading("dwell-delay-heading", t("How long to rest")).indented());
            for (delay, id) in DWELL_DELAY_CHOICES {
                let label = match delay {
                    600 => t("Click after resting 0.6 seconds"),
                    1000 => t("Click after resting 1 second"),
                    1500 => t("Click after resting 1.5 seconds"),
                    _ => t("Click after resting 2 seconds"),
                };
                rows.push(
                    Row::choice(id, label, dwell.delay_ms == delay, loaded)
                        .in_group("dwell-delay")
                        .indented(),
                );
            }
            rows.push(Row::heading("dwell-radius-heading", t("How still to rest")).indented());
            for (radius, id) in DWELL_RADIUS_CHOICES {
                let label = match radius {
                    4 => t("Rest within 4 pixels: a steady hand"),
                    8 => t("Rest within 8 pixels"),
                    _ => t("Rest within 16 pixels: a hand that shakes"),
                };
                rows.push(
                    Row::choice(id, label, dwell.tolerance_px == radius, loaded)
                        .in_group("dwell-radius")
                        .indented(),
                );
            }
            rows.push(
                Row::heading("dwell-action-heading", t("What the next rest does")).indented(),
            );
            for (id, label, action) in [
                (
                    "dwell-primary",
                    t("The next rest clicks"),
                    DwellAction::PrimaryClick,
                ),
                (
                    "dwell-secondary",
                    t("The next rest right-clicks, once"),
                    DwellAction::SecondaryClick,
                ),
                (
                    "dwell-drag",
                    t("The next rest starts a drag, once"),
                    DwellAction::Drag,
                ),
            ] {
                rows.push(
                    Row::choice(
                        id,
                        label,
                        dwell.on && status.next_action == action,
                        loaded && dwell.on,
                    )
                    .in_group("dwell-action")
                    .indented(),
                );
            }
            let paused = dwell.on && status.paused;
            rows.push(Row::text(
                "dwell-status",
                if !loaded {
                    ""
                } else if !dwell.on {
                    t("Dwell clicking is off.")
                } else {
                    match status.phase {
                        DwellPhase::Off => t("Dwell clicking is off."),
                        DwellPhase::Paused => t("Paused: resting clicks nothing until you resume, here or with Resume at the right edge of the screen."),
                        DwellPhase::Unavailable if status.paused => t("Paused: recovery controls are unavailable on this screen. Dwell clicking stays paused."),
                        DwellPhase::Unavailable => t("Last checked: what is under the pointer cannot be clicked by resting."),
                        DwellPhase::MoveToArm => t("Last checked: move the pointer to what you want to click."),
                        DwellPhase::Timing => t("Last checked: resting on something that will be clicked."),
                        DwellPhase::AwaitingInput => t("Last checked: the click is being carried out."),
                        DwellPhase::Dragging => t("Last checked: dragging. Rest where it should be dropped."),
                    }
                },
            ).indented());
            rows.push(
                Row::button(
                    "dwell-pause",
                    t("Pause dwell clicking"),
                    loaded && dwell.on && !paused,
                )
                .indented(),
            );
            rows.push(
                Row::button("dwell-resume", t("Resume dwell clicking"), loaded && paused)
                    .indented(),
            );
            rows.push(
                Row::button(
                    "dwell-cancel",
                    t("Cancel a right-click or drag"),
                    loaded && dwell.on,
                )
                .indented(),
            );
            rows.push(
                Row::text(
                    "dwell-help",
                    t("Resting works on the menu's apps, the bar's windows, window title bars for moving, and the controls of Settings and SeedDesk's other forms. Other apps, right-clicks and drags inside them, and copying cannot be done by resting yet. Move the pointer again before each rest; nothing is clicked twice without moving."),
                )
                .indented(),
            );
        }
        rows.push(Row::group_heading("typing-heading", t("Typing")));
        rows.push(Row::check(
            "sticky-keys",
            t("Keep Shift, Ctrl, Alt or Super pressed for the next key when tapped (sticky keys)"),
            aids.sticky_keys,
            self.aids.is_some(),
        ));
        rows.push(Row::check(
            "mouse-keys",
            t("Move the pointer with the keypad (mouse keys)"),
            aids.mouse_keys,
            self.aids.is_some(),
        ));
        rows.push(
            Row::text(
                "mouse-keys-help",
                t("With mouse keys, 8, 4, 6 and 2 move the pointer and 7, 9, 1 and 3 move it diagonally. 5 clicks, + double-clicks, 0 holds the button down and . lets it go. /, * and - choose the left, middle and right button."),
            )
            .indented(),
        );
        rows.push(Row::check(
            "slow-keys",
            t("Count a key only once it has been held (slow keys)"),
            aids.slow_keys,
            self.aids.is_some(),
        ));
        for delay in accessibility::SLOW_DELAYS_MS {
            rows.push(
                Row::choice(
                    format!("slow-{delay}"),
                    delay_label(true, delay),
                    aids.slow_delay_ms == delay,
                    self.aids.is_some(),
                )
                .in_group("slow-delay")
                .indented(),
            );
        }
        rows.push(Row::check(
            "bounce-keys",
            t("Ignore a key pressed again too soon (bounce keys)"),
            aids.bounce_keys,
            self.aids.is_some(),
        ));
        for delay in accessibility::BOUNCE_DELAYS_MS {
            rows.push(
                Row::choice(
                    format!("bounce-{delay}"),
                    delay_label(false, delay),
                    aids.bounce_delay_ms == delay,
                    self.aids.is_some(),
                )
                .in_group("bounce-delay")
                .indented(),
            );
        }
        rows.push(Row::heading("bounce-behavior-heading", t("Which keys to ignore")).indented());
        for (id, label, behavior) in [
            (
                "bounce-last",
                t("Only the key just let go"),
                accessibility::BounceBehavior::LastReleased,
            ),
            (
                "bounce-each",
                t("Each key on its own"),
                accessibility::BounceBehavior::EachKey,
            ),
        ] {
            rows.push(
                Row::choice(
                    id,
                    label,
                    aids.bounce_behavior == behavior,
                    self.aids.is_some(),
                )
                .in_group("bounce-behavior")
                .indented(),
            );
        }
        let appearance = self.appearance.as_ref().map(|saved| &saved.preferences);
        rows.push(Row::group_heading("seeing-heading", t("Seeing the screen")));
        rows.push(Row::check(
            "high-contrast",
            t("High contrast"),
            appearance.is_some_and(|preferences| preferences.high_contrast),
            appearance.is_some(),
        ));
        rows.push(
            Row::text(
                "contrast-coverage",
                t("High contrast darkens SeedDesk's surfaces to black and lifts its text and edges towards white. Other programs keep their own colors."),
            )
            .indented(),
        );
        rows.push(Row::check(
            "reduced-motion",
            t("Reduce motion"),
            appearance.is_some_and(|preferences| preferences.reduced_motion),
            appearance.is_some(),
        ));
        rows.push(
            Row::text(
                "motion-coverage",
                t("Menus, windows and notifications appear and go at once, buttons change color in one step, and nothing on the desktop, in SeedDesk's apps or in the Mutator floats, flashes or slides. Other programs keep their own animations."),
            )
            .indented(),
        );
        rows.push(Row::check(
            "screen-effects",
            t("Screen effects"),
            appearance.is_some_and(|preferences| preferences.screen_effects),
            appearance.is_some(),
        ));
        rows.push(
            Row::text(
                "effects-coverage",
                t("Some themes lay scanlines, grain, a vignette or a slow sweep of light over the whole screen. Turn this off to see the screen without them. Ctrl+Alt+Shift+E also turns them off until SeedDesk restarts."),
            )
            .indented(),
        );
        rows.push(Row::group_heading("pointer-heading", t("Pointer size")));
        let size = appearance.map(|preferences| preferences.cursor_size);
        for percent in CursorSize::OFFERED {
            let offered = CursorSize::from_percent(percent);
            let label = if offered.is_standard() {
                crate::localization::message("pointer-standard", &[("size", &offered.label())])
            } else {
                offered.label()
            };
            rows.push(
                Row::choice(
                    format!("pointer-{percent}"),
                    label,
                    size == Some(offered),
                    appearance.is_some(),
                )
                .in_group("pointer-size"),
            );
        }
        rows.push(Row::button("refresh", t("Refresh"), true));
        View {
            title: t("Accessibility").into(),
            rows,
            notice: self.failures.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if let Some((_, _, follow)) = ZOOM_FOLLOW_CHOICES
            .iter()
            .find(|(choice, _, _)| *choice == id)
        {
            // Disabled/unread controls never turn an assumed default into a write.
            if self.aids.is_some() {
                self.failures.acted();
                self.change_aids(Change::ZoomFollow { follow: *follow });
            }
            return;
        }
        self.failures.acted();
        if id.starts_with("dwell-") {
            self.dwell_action(&id);
            return;
        }
        match id.as_str() {
            "screen-reader" => {
                let on = !self.aids.unwrap_or_default().screen_reader;
                self.change_aids(Change::ScreenReader { on });
            }
            "high-contrast" => {
                let on = !self
                    .appearance
                    .as_ref()
                    .is_some_and(|saved| saved.preferences.high_contrast);
                self.change_appearance(|preferences| preferences.high_contrast = on);
            }
            "reduced-motion" => {
                let on = !self
                    .appearance
                    .as_ref()
                    .is_some_and(|saved| saved.preferences.reduced_motion);
                self.change_appearance(|preferences| preferences.reduced_motion = on);
            }
            "screen-effects" => {
                let on = !self
                    .appearance
                    .as_ref()
                    .is_some_and(|saved| saved.preferences.screen_effects);
                self.change_appearance(|preferences| preferences.screen_effects = on);
            }
            "zoom" => {
                let aids = self.aids.unwrap_or_default();
                self.change_aids(Change::ZoomEnabled { on: !aids.zoom });
            }
            "bounce-keys" => {
                let aids = self.aids.unwrap_or_default();
                self.change_aids(Change::BounceEnabled {
                    on: !aids.bounce_keys,
                });
            }
            "bounce-last" | "bounce-each" => {
                let behavior = if id == "bounce-each" {
                    accessibility::BounceBehavior::EachKey
                } else {
                    accessibility::BounceBehavior::LastReleased
                };
                self.change_aids(Change::BounceBehavior { behavior });
            }
            "sticky-keys" => {
                let on = !self.aids.unwrap_or_default().sticky_keys;
                self.change_aids(Change::StickyKeys { on });
            }
            "mouse-keys" => {
                let on = !self.aids.unwrap_or_default().mouse_keys;
                self.change_aids(Change::MouseKeys { on });
            }
            "slow-keys" => {
                let aids = self.aids.unwrap_or_default();
                self.change_aids(Change::SlowEnabled {
                    on: !aids.slow_keys,
                });
            }
            "refresh" => self.refresh(),
            other if other.starts_with("slow-") => {
                if let Some(delay_ms) = other
                    .strip_prefix("slow-")
                    .and_then(|delay| delay.parse::<u32>().ok())
                    .filter(|delay| accessibility::SLOW_DELAYS_MS.contains(delay))
                {
                    self.change_aids(Change::SlowDelay { delay_ms });
                }
            }
            other if other.starts_with("bounce-") => {
                if let Some(delay_ms) = other
                    .strip_prefix("bounce-")
                    .and_then(|delay| delay.parse::<u32>().ok())
                    .filter(|delay| accessibility::BOUNCE_DELAYS_MS.contains(delay))
                {
                    self.change_aids(Change::BounceDelay { delay_ms });
                }
            }
            other if other.starts_with("zoom-") => {
                if let Some(percent) = other
                    .strip_prefix("zoom-")
                    .and_then(|percent| percent.parse::<u32>().ok())
                    .filter(|percent| accessibility::ZOOM_STEPS.contains(percent))
                {
                    self.change_aids(Change::ZoomPercent { percent });
                }
            }
            other => {
                if let Some(percent) = other
                    .strip_prefix("pointer-")
                    .and_then(|percent| percent.parse::<u32>().ok())
                    .filter(|percent| CursorSize::OFFERED.contains(percent))
                {
                    self.change_appearance(|preferences| {
                        preferences.cursor_size = CursorSize::from_percent(percent);
                    });
                }
            }
        }
    }

    fn refresh(&mut self) {
        self.read();
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_settings_ui::test_support::form_helpers::{self, press};
    use seeddesk_ui::appearance::service::{
        Operation, Reply as AppearanceReply, Request as AppearanceRequest,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Desktop {
        aids: Aids,
        saved: Snapshot,
        applied: Vec<u64>,
        changes: Vec<Option<Change>>,
    }

    fn settings_on(desktop: Arc<Mutex<Desktop>>) -> Settings {
        let mut settings = Settings::new();
        settings.relay = Box::new(move |body| {
            let mut desktop = desktop.lock().unwrap();
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["service"] == accessibility::SERVICE {
                let request: accessibility::Request = serde_json::from_slice(body).unwrap();
                desktop.changes.push(request.change);
                match request.change {
                    Some(Change::ScreenReader { on }) => desktop.aids.screen_reader = on,
                    Some(Change::Zoom { on, percent }) => {
                        desktop.aids.zoom = on;
                        desktop.aids.zoom_percent = percent;
                    }
                    Some(Change::ZoomEnabled { on }) => desktop.aids.zoom = on,
                    Some(Change::ZoomPercent { percent }) => desktop.aids.zoom_percent = percent,
                    Some(Change::ZoomFollow { follow }) => desktop.aids.zoom_follow = follow,
                    Some(Change::BounceKeys { on, delay_ms }) => {
                        desktop.aids.bounce_keys = on;
                        desktop.aids.bounce_delay_ms = delay_ms;
                    }
                    Some(Change::BounceEnabled { on }) => desktop.aids.bounce_keys = on,
                    Some(Change::BounceDelay { delay_ms }) => {
                        desktop.aids.bounce_delay_ms = delay_ms
                    }
                    Some(Change::BounceBehavior { behavior }) => {
                        desktop.aids.bounce_behavior = behavior
                    }
                    Some(Change::StickyKeys { on }) => desktop.aids.sticky_keys = on,
                    Some(Change::MouseKeys { on }) => desktop.aids.mouse_keys = on,
                    Some(Change::SlowKeys { on, delay_ms }) => {
                        desktop.aids.slow_keys = on;
                        desktop.aids.slow_delay_ms = delay_ms;
                    }
                    Some(Change::SlowEnabled { on }) => desktop.aids.slow_keys = on,
                    Some(Change::SlowDelay { delay_ms }) => desktop.aids.slow_delay_ms = delay_ms,
                    Some(Change::Dwell { settings }) => desktop.aids.dwell = settings,
                    Some(Change::DwellControl { control }) => {
                        use seeddesk_ui::accessibility::dwell::{DwellControl, DwellPhase};
                        match control {
                            DwellControl::Pause => {
                                desktop.aids.dwell_status.phase = DwellPhase::Paused;
                                desktop.aids.dwell_status.paused = true;
                            }
                            DwellControl::Resume => {
                                desktop.aids.dwell_status.phase = DwellPhase::MoveToArm;
                                desktop.aids.dwell_status.paused = false;
                            }
                            DwellControl::SelectAction { action } => {
                                desktop.aids.dwell_status.next_action = action
                            }
                            DwellControl::Cancel => {}
                        }
                    }
                    None => {}
                }
                return Ok(serde_json::to_vec(&accessibility::Reply::Current {
                    aids: desktop.aids,
                })
                .unwrap());
            }
            let request: AppearanceRequest = serde_json::from_slice(body).unwrap();
            let reply = match request.operation {
                Operation::Query => AppearanceReply::Current {
                    snapshot: desktop.saved.clone(),
                    outputs: Vec::new(),
                    warnings: Vec::new(),
                },
                Operation::Apply {
                    expected,
                    preferences,
                } if expected == desktop.saved.revision => {
                    desktop.applied.push(expected);
                    desktop.saved.revision += 1;
                    desktop.saved.preferences = preferences;
                    AppearanceReply::Pending { job: 1 }
                }
                Operation::Apply { .. } => AppearanceReply::Unavailable {
                    reason: "changed elsewhere".into(),
                },
                Operation::Poll { .. } => AppearanceReply::Saved {
                    snapshot: desktop.saved.clone(),
                },
                Operation::Import { .. } => unreachable!("the page imports nothing"),
            };
            Ok(serde_json::to_vec(&reply).unwrap())
        });
        settings
    }

    #[track_caller]
    fn shown_controls(
        window: &mut seeddesk_app_window::shell::test::TestWindow<crate::Settings>,
    ) -> std::collections::BTreeMap<String, (i64, String)> {
        let inventory = crate::shell::inspect::inventory(&mut window.app_mut().shell, 512).unwrap();
        inventory["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|node| {
                Some((
                    node["control_id"].as_str()?.to_owned(),
                    (
                        node["region"]["spans"][0]["rectangle"]["x"].as_i64()?,
                        node["role"].as_str()?.to_owned(),
                    ),
                ))
            })
            .collect()
    }

    #[test]
    fn in_the_window_each_aid_is_a_check_box_with_its_amounts_standing_in_under_it() {
        let desktop = Arc::new(Mutex::new(Desktop {
            aids: Aids {
                slow_keys: true,
                ..Aids::default()
            },
            ..Desktop::default()
        }));
        let mut settings = settings_on(desktop);
        settings.refresh();
        let mut window = crate::test_support::open_page_window(
            900,
            1400,
            crate::page::PageId::Accessibility,
            Box::new(crate::form::FormPage::new(
                seeddesk_app_drawing::text::Text::new().unwrap(),
                "Accessibility",
                Box::new(settings),
                Box::new(|| {}),
            )),
            true,
        );
        let check = |shown: &std::collections::BTreeMap<String, (i64, String)>,
                     aids: &[&str],
                     amounts: &[(&str, &str)]| {
            let at = |id: &str| {
                shown
                    .get(id)
                    .unwrap_or_else(|| panic!("{id} is shown: {shown:?}"))
                    .clone()
            };
            for aid in aids {
                assert_eq!(at(aid).1, "checkbox", "{aid} is on or off");
                assert_eq!(at(aid).0, at(aids[0]).0, "{aid} lines up");
            }
            for (amount, aid) in amounts {
                assert_eq!(at(amount).1, "radio_button", "{amount}");
                assert!(
                    at(amount).0 > at(aid).0,
                    "{amount} stands in under {aid}: {:?} against {:?}",
                    at(amount),
                    at(aid)
                );
            }
        };
        let page = crate::shell::layout::page(&window.app().shell);
        let mut shown = std::collections::BTreeMap::new();
        for _ in 0..30 {
            shown.extend(shown_controls(&mut window));
            window.hover(page).wheel(5, false);
        }
        check(
            &shown,
            &[
                "screen-reader",
                "zoom",
                "dwell-on",
                "sticky-keys",
                "mouse-keys",
                "slow-keys",
                "bounce-keys",
            ],
            &[
                ("zoom-300", "zoom"),
                ("zoom-follow-pointer", "zoom"),
                ("dwell-delay-1000", "dwell-on"),
                ("slow-300", "slow-keys"),
                ("bounce-300", "bounce-keys"),
                ("bounce-each", "bounce-keys"),
            ],
        );
    }

    fn row(settings: &Settings, id: &str) -> Row {
        form_helpers::require_row(&settings.view(), id).clone()
    }

    #[test]
    fn dwell_actions_validate_offered_values_and_session_controls_never_enable_the_aid() {
        use seeddesk_ui::accessibility::dwell::{DwellAction, DwellPhase};
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        press(&mut settings, "dwell-resume");
        assert!(!desktop.lock().unwrap().aids.dwell.on);
        press(&mut settings, "dwell-delay-1");
        assert_eq!(desktop.lock().unwrap().aids.dwell.delay_ms, 1000);
        press(&mut settings, "dwell-on");
        press(&mut settings, "dwell-delay-1500");
        press(&mut settings, "dwell-radius-16");
        press(&mut settings, "dwell-secondary");
        press(&mut settings, "dwell-pause");
        let aids = desktop.lock().unwrap().aids;
        assert!(aids.dwell.on);
        assert_eq!(aids.dwell.delay_ms, 1500);
        assert_eq!(aids.dwell.tolerance_px, 16);
        assert_eq!(aids.dwell_status.next_action, DwellAction::SecondaryClick);
        assert_eq!(aids.dwell_status.phase, DwellPhase::Paused);
        press(&mut settings, "dwell-resume");
        assert_eq!(
            desktop.lock().unwrap().aids.dwell_status.phase,
            DwellPhase::MoveToArm
        );
        press(&mut settings, "dwell-on");
        press(&mut settings, "dwell-resume");
        assert!(!desktop.lock().unwrap().aids.dwell.on);
        assert!(
            desktop.lock().unwrap().applied.is_empty(),
            "dwell never saves appearance preferences"
        );
    }
    #[test]
    fn the_page_turns_the_reader_on_and_saves_contrast_and_pointer_size_over_the_newest_choices() {
        let desktop = Arc::new(Mutex::new(Desktop {
            aids: Aids {
                screen_reader_installed: true,
                zoom_percent: 200,
                ..Aids::default()
            },
            ..Desktop::default()
        }));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        assert!(row(&settings, "screen-reader").enabled);
        press(&mut settings, "screen-reader");
        assert!(desktop.lock().unwrap().aids.screen_reader);
        assert_eq!(
            row(&settings, "screen-reader").kind,
            seeddesk_control_ui::RowKind::Check(true)
        );

        press(&mut settings, "zoom-300");
        assert!(!desktop.lock().unwrap().aids.zoom);
        assert_eq!(desktop.lock().unwrap().aids.zoom_percent, 300);
        press(&mut settings, "zoom");
        assert!(desktop.lock().unwrap().aids.zoom);
        assert_eq!(
            row(&settings, "zoom-300").kind,
            seeddesk_control_ui::RowKind::Choice(true)
        );

        assert_eq!(
            row(&settings, "bounce-last").label,
            "Only the key just let go"
        );
        press(&mut settings, "bounce-each");
        assert_eq!(
            desktop.lock().unwrap().aids.bounce_behavior,
            accessibility::BounceBehavior::EachKey
        );
        press(&mut settings, "bounce-keys");
        press(&mut settings, "bounce-1000");
        assert!(desktop.lock().unwrap().aids.bounce_keys);
        assert_eq!(desktop.lock().unwrap().aids.bounce_delay_ms, 1000);
        assert_eq!(row(&settings, "bounce-1000").label, "Within 1 s");
        assert_eq!(
            row(&settings, "bounce-each").kind,
            seeddesk_control_ui::RowKind::Choice(true)
        );
        settings.refresh();
        assert_eq!(
            row(&settings, "bounce-each").kind,
            seeddesk_control_ui::RowKind::Choice(true)
        );
        press(&mut settings, "bounce-last");
        assert_eq!(
            desktop.lock().unwrap().aids.bounce_behavior,
            accessibility::BounceBehavior::LastReleased
        );
        press(&mut settings, "mouse-keys");
        assert!(desktop.lock().unwrap().aids.mouse_keys);
        press(&mut settings, "sticky-keys");
        press(&mut settings, "slow-600");
        press(&mut settings, "slow-keys");
        {
            let desktop = desktop.lock().unwrap();
            assert!(desktop.aids.sticky_keys);
            assert!(desktop.aids.slow_keys);
            assert_eq!(desktop.aids.slow_delay_ms, 600);
        }
        assert_eq!(row(&settings, "slow-600").label, "Held for 600 ms");

        desktop.lock().unwrap().saved.revision = 4;
        desktop.lock().unwrap().saved.preferences.text_size =
            seeddesk_ui::appearance::TextSize::from_percent(120);
        press(&mut settings, "high-contrast");
        press(&mut settings, "pointer-200");
        let desktop = desktop.lock().unwrap();
        assert_eq!(
            desktop.applied,
            [4, 5],
            "each save names the revision it read"
        );
        assert!(desktop.saved.preferences.high_contrast);
        assert_eq!(desktop.saved.preferences.cursor_size.percent(), 200);
        assert_eq!(desktop.saved.preferences.text_size.percent(), 120);
        assert_eq!(
            row(&settings, "pointer-200").kind,
            seeddesk_control_ui::RowKind::Choice(true)
        );
        assert_eq!(settings.view().notice, None);
    }

    /// Mutually exclusive options must share one radio group so arrow keys cycle them, while
    /// standalone switches have no group so arrows skip past them.
    #[test]
    fn exclusive_options_are_radio_groups_and_switches_stand_alone() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop);
        settings.refresh();
        let view = settings.view();
        let group = |id: &str| {
            view.rows
                .iter()
                .find(|row| row.id == id)
                .unwrap_or_else(|| panic!("no row {id}"))
                .group
                .clone()
        };
        let follow: Vec<_> = ZOOM_FOLLOW_CHOICES
            .iter()
            .map(|(id, _, _)| group(id))
            .collect();
        assert_eq!(follow, vec![Some("zoom-follow".to_owned()); 3]);
        for percent in accessibility::ZOOM_STEPS {
            assert_eq!(
                group(&format!("zoom-{percent}")).as_deref(),
                Some("zoom-amount")
            );
        }
        assert_eq!(group("pointer-100").as_deref(), Some("pointer-size"));
        for switch in [
            "dwell-on",
            "zoom",
            "screen-reader",
            "sticky-keys",
            "mouse-keys",
            "slow-keys",
            "bounce-keys",
            "high-contrast",
            "reduced-motion",
            "screen-effects",
        ] {
            assert_eq!(group(switch), None, "{switch} is a switch of its own");
            let row = view.rows.iter().find(|row| row.id == switch).unwrap();
            assert!(
                matches!(row.kind, seeddesk_control_ui::RowKind::Check(_)),
                "{switch} is on or off, so it is a check box, not a radio button"
            );
            assert_eq!(row.indent, 0);
        }
        let indent = |id: &str| view.rows.iter().find(|row| row.id == id).unwrap().indent;
        for dependent in accessibility::SLOW_DELAYS_MS
            .iter()
            .map(|delay| format!("slow-{delay}"))
            .chain(
                accessibility::BOUNCE_DELAYS_MS
                    .iter()
                    .map(|delay| format!("bounce-{delay}")),
            )
            .chain(
                accessibility::ZOOM_STEPS
                    .iter()
                    .map(|percent| format!("zoom-{percent}")),
            )
            .chain(
                ZOOM_FOLLOW_CHOICES
                    .iter()
                    .map(|(id, _, _)| (*id).to_owned()),
            )
            .chain(DWELL_DELAY_CHOICES.iter().map(|(_, id)| (*id).to_owned()))
            .chain(DWELL_RADIUS_CHOICES.iter().map(|(_, id)| (*id).to_owned()))
            .chain(
                [
                    "bounce-last",
                    "bounce-each",
                    "dwell-primary",
                    "dwell-pause",
                    "mouse-keys-help",
                ]
                .map(str::to_owned),
            )
        {
            assert_eq!(indent(&dependent), 1, "{dependent} stands in under its aid");
        }
        assert_eq!(indent("pointer-100"), 0, "the pointer's size stands alone");
        // Every choice of one group is one of a single set: no group mixes
        // two settings.
        for row in &view.rows {
            if let Some(group) = &row.group {
                assert!(
                    matches!(row.kind, seeddesk_control_ui::RowKind::Choice(_)),
                    "{} in {group} is a choice",
                    row.id
                );
            }
        }
    }

    #[test]
    fn follow_choices_use_the_service_and_preserve_magnification_on_and_amount() {
        let desktop = Arc::new(Mutex::new(Desktop {
            aids: Aids {
                zoom_percent: 300,
                ..Aids::default()
            },
            ..Desktop::default()
        }));
        let mut settings = settings_on(desktop.clone());
        for (id, _, _) in ZOOM_FOLLOW_CHOICES {
            assert!(!row(&settings, id).enabled);
            press(&mut settings, id);
        }
        assert!(desktop.lock().unwrap().changes.is_empty());
        settings.refresh();
        for (id, _, follow) in ZOOM_FOLLOW_CHOICES {
            press(&mut settings, id);
            {
                let desktop = desktop.lock().unwrap();
                assert_eq!(
                    desktop.changes.last(),
                    Some(&Some(Change::ZoomFollow { follow }))
                );
                assert_eq!(desktop.aids.zoom_follow, follow);
                assert!(!desktop.aids.zoom);
                assert_eq!(desktop.aids.zoom_percent, 300);
            }
            for (other, _, value) in ZOOM_FOLLOW_CHOICES {
                assert!(row(&settings, other).enabled);
                assert_eq!(
                    row(&settings, other).kind,
                    seeddesk_control_ui::RowKind::Choice(value == follow)
                );
            }
        }
        press(&mut settings, "zoom");
        press(&mut settings, "zoom-400");
        press(&mut settings, "zoom-follow-focus");
        let desktop = desktop.lock().unwrap();
        assert!(desktop.aids.zoom);
        assert_eq!(desktop.aids.zoom_percent, 400);
        assert_eq!(desktop.aids.zoom_follow, ZoomFollow::KeyboardFocus);
    }

    #[test]
    fn stale_amount_and_enabled_actions_send_only_the_intended_field_once() {
        for current_on in [false, true] {
            for (amount_id, expected) in [
                ("zoom-400", Change::ZoomPercent { percent: 400 }),
                ("slow-1000", Change::SlowDelay { delay_ms: 1000 }),
                ("bounce-1000", Change::BounceDelay { delay_ms: 1000 }),
            ] {
                let desktop = Arc::new(Mutex::new(Desktop::default()));
                let mut settings = settings_on(desktop.clone());
                {
                    let mut desk = desktop.lock().unwrap();
                    desk.aids.zoom = !current_on;
                    desk.aids.slow_keys = !current_on;
                    desk.aids.bounce_keys = !current_on;
                }
                settings.refresh();
                {
                    let mut desk = desktop.lock().unwrap();
                    desk.aids.zoom = current_on;
                    desk.aids.slow_keys = current_on;
                    desk.aids.bounce_keys = current_on;
                    desk.changes.clear();
                }
                press(&mut settings, amount_id);
                let desk = desktop.lock().unwrap();
                assert_eq!(
                    desk.changes,
                    [Some(expected)],
                    "one mutation, no preflight query"
                );
                assert_eq!(desk.aids.zoom, current_on);
                assert_eq!(desk.aids.slow_keys, current_on);
                assert_eq!(desk.aids.bounce_keys, current_on);
            }

            for (id, expected) in [
                ("zoom", Change::ZoomEnabled { on: current_on }),
                ("slow-keys", Change::SlowEnabled { on: current_on }),
                ("bounce-keys", Change::BounceEnabled { on: current_on }),
            ] {
                let desktop = Arc::new(Mutex::new(Desktop {
                    aids: Aids {
                        zoom: !current_on,
                        slow_keys: !current_on,
                        bounce_keys: !current_on,
                        zoom_percent: 200,
                        slow_delay_ms: 300,
                        bounce_delay_ms: 300,
                        ..Aids::default()
                    },
                    ..Desktop::default()
                }));
                let mut settings = settings_on(desktop.clone());
                settings.refresh();
                {
                    let mut desk = desktop.lock().unwrap();
                    desk.aids.zoom_percent = 600;
                    desk.aids.slow_delay_ms = 1000;
                    desk.aids.bounce_delay_ms = 1000;
                    desk.changes.clear();
                }
                press(&mut settings, id);
                let desk = desktop.lock().unwrap();
                assert_eq!(desk.changes, [Some(expected)]);
                assert_eq!(desk.aids.zoom_percent, 600);
                assert_eq!(desk.aids.slow_delay_ms, 1000);
                assert_eq!(desk.aids.bounce_delay_ms, 1000);
            }
        }
    }

    #[test]
    fn an_older_desktops_refusal_never_falls_back_to_a_cached_compound_change() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let mut settings = Settings::new();
        settings.aids = Some(Aids::default());
        settings.relay = Box::new(move |body| {
            recorded
                .lock()
                .unwrap()
                .push(serde_json::from_slice::<accessibility::Request>(body).unwrap());
            Ok(serde_json::to_vec(&accessibility::Reply::Unavailable {
                reason:
                    "Settings and the desktop need matching versions. Close and reopen Settings."
                        .into(),
            })
            .unwrap())
        });
        press(&mut settings, "zoom-400");
        let requests = calls.lock().unwrap();
        assert!(
            requests[1..].iter().all(|request| request.change.is_none()),
            "the change is sent once, and after it the page only reads"
        );
        assert_eq!(
            requests[0].change,
            Some(Change::ZoomPercent { percent: 400 })
        );
        assert!(settings.aids.is_none());
        assert!(settings
            .view()
            .notice
            .unwrap()
            .contains("matching versions"));
    }

    #[test]
    fn a_refused_change_is_said_until_the_person_acts_and_the_page_shows_what_stands() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        assert_eq!(settings.refresh_within(), None);
        let mut working = std::mem::replace(&mut settings.relay, Box::new(|_| unreachable!()));
        settings.relay = Box::new(move |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            if request["service"] == accessibility::SERVICE && !request["change"].is_null() {
                return Ok(serde_json::to_vec(&accessibility::Reply::Unavailable {
                    reason: "Not now.".into(),
                })
                .unwrap());
            }
            working(body)
        });
        press(&mut settings, "sticky-keys");
        assert_eq!(settings.view().notice.as_deref(), Some("Not now."));
        let sticky = row(&settings, "sticky-keys");
        assert!(sticky.enabled, "what stands was read again");
        assert_eq!(sticky.kind, seeddesk_control_ui::RowKind::Check(false));
        settings.refresh();
        assert_eq!(settings.view().notice.as_deref(), Some("Not now."));
        press(&mut settings, "refresh");
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn tracking_is_a_query_snapshot_and_distinguishes_missing_service_from_missing_geometry() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        assert_eq!(
            row(&settings, "zoom-tracking").label,
            "Magnification status has not been read yet."
        );
        for (tracking, follow, label) in [
            (
                ZoomTracking::Disabled,
                ZoomFollow::TextCaret,
                "Last checked: magnification is off.",
            ),
            (
                ZoomTracking::Pointer,
                ZoomFollow::Pointer,
                "Last checked: following pointer.",
            ),
            (
                ZoomTracking::Following,
                ZoomFollow::KeyboardFocus,
                "Last checked: following keyboard focus.",
            ),
            (
                ZoomTracking::Following,
                ZoomFollow::TextCaret,
                "Last checked: following text cursor.",
            ),
            (
                ZoomTracking::Unavailable,
                ZoomFollow::TextCaret,
                "Last checked: target position unavailable; following pointer.",
            ),
            (
                ZoomTracking::Offscreen,
                ZoomFollow::KeyboardFocus,
                "Last checked: target is offscreen; following pointer.",
            ),
        ] {
            let previous = row(&settings, "zoom-tracking").label;
            {
                let mut desktop = desktop.lock().unwrap();
                desktop.aids.zoom = tracking != ZoomTracking::Disabled;
                desktop.aids.zoom_tracking = tracking;
                desktop.aids.zoom_follow = follow;
            }
            assert_eq!(
                row(&settings, "zoom-tracking").label,
                previous,
                "view does not poll or claim a newer status"
            );
            settings.refresh();
            assert_eq!(row(&settings, "zoom-tracking").label, label);
            for (id, _, _) in ZOOM_FOLLOW_CHOICES {
                assert!(
                    row(&settings, id).enabled,
                    "a working service still offers choices when geometry is absent"
                );
            }
        }
        assert!(desktop.lock().unwrap().changes.iter().all(Option::is_none));
        settings.relay = Box::new(|_| Err("service unavailable".into()));
        settings.refresh();
        assert_eq!(
            row(&settings, "zoom-tracking").label,
            "Magnification status is unavailable. Refresh to try again."
        );
        for (id, _, _) in ZOOM_FOLLOW_CHOICES {
            assert!(!row(&settings, id).enabled);
            press(&mut settings, id);
        }
        assert_eq!(
            settings.view().notice.as_deref(),
            Some("service unavailable")
        );
    }

    #[test]
    fn the_page_saves_reduced_motion_and_turns_it_off_again() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        assert_eq!(
            row(&settings, "reduced-motion").kind,
            seeddesk_control_ui::RowKind::Check(false)
        );
        press(&mut settings, "reduced-motion");
        assert!(desktop.lock().unwrap().saved.preferences.reduced_motion);
        assert_eq!(
            row(&settings, "reduced-motion").kind,
            seeddesk_control_ui::RowKind::Check(true)
        );
        press(&mut settings, "reduced-motion");
        assert!(!desktop.lock().unwrap().saved.preferences.reduced_motion);
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn the_page_turns_screen_effects_off_and_on_again() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop.clone());
        settings.refresh();
        assert_eq!(
            row(&settings, "screen-effects").kind,
            seeddesk_control_ui::RowKind::Check(true)
        );
        press(&mut settings, "screen-effects");
        assert!(!desktop.lock().unwrap().saved.preferences.screen_effects);
        assert_eq!(
            row(&settings, "screen-effects").kind,
            seeddesk_control_ui::RowKind::Check(false)
        );
        press(&mut settings, "screen-effects");
        assert!(desktop.lock().unwrap().saved.preferences.screen_effects);
        assert_eq!(settings.view().notice, None);
    }

    #[test]
    fn a_host_without_orca_offers_no_switch_and_an_unreachable_desktop_claims_nothing() {
        let desktop = Arc::new(Mutex::new(Desktop::default()));
        let mut settings = settings_on(desktop);
        settings.refresh();
        assert!(!row(&settings, "screen-reader").enabled);
        assert!(settings
            .view()
            .rows
            .iter()
            .any(|row| row.id == "reader-missing"));

        let mut unreachable = Settings::new();
        unreachable.refresh();
        let view = unreachable.view();
        assert!(view.notice.is_some());
        assert!(view
            .rows
            .iter()
            .filter(|row| row.id != "refresh")
            .all(|row| !row.enabled));
        assert!(
            !view.rows.iter().any(|row| row.id == "reader-missing"),
            "nothing is claimed about a host it could not ask"
        );
    }
}

#[cfg(test)]
mod pending_query_tests {
    use super::*;
    use seeddesk_ui::appearance::service::{
        self as appearance_service, Operation, Reply as AppearanceReply,
        Request as AppearanceRequest,
    };
    #[test]
    fn accessibility_reads_follow_pending_queries_to_current() {
        let mut settings = Settings::new();
        let mut polls = 0;
        settings.relay = Box::new(move |body| {
            let request: AppearanceRequest = serde_json::from_slice(body).unwrap();
            let reply = match request.operation {
                Operation::Query => AppearanceReply::Pending { job: 17 },
                Operation::Poll { job: 17 } => {
                    polls += 1;
                    if polls < 3 {
                        AppearanceReply::Pending { job: 17 }
                    } else {
                        AppearanceReply::Current {
                            snapshot: Snapshot::default(),
                            outputs: Vec::new(),
                            warnings: Vec::new(),
                        }
                    }
                }
                _ => panic!("only the current query is polled"),
            };
            Ok(serde_json::to_vec(&reply).unwrap())
        });
        assert_eq!(settings.ask_appearance(), Ok(()));
        assert!(settings.appearance.is_some());
    }

    /// The desktop's appearance service returns generic wording for reload and replaced-revision
    /// conflicts.
    /// Settings substitutes its own advice for those two cases (on both reads and writes) and
    /// passes other errors through verbatim.
    #[test]
    fn reload_and_replaced_answers_get_settings_own_advice() {
        use crate::localization::{
            APPEARANCE_ANSWER_GONE, APPEARANCE_RELOADED, APPEARANCE_UNCONFIRMED,
        };
        use appearance_service::{RELOADED, REPLACED};
        for (reason, read, shown) in [
            (RELOADED, APPEARANCE_RELOADED, APPEARANCE_RELOADED),
            (REPLACED, APPEARANCE_ANSWER_GONE, APPEARANCE_UNCONFIRMED),
            (
                "Another appearance change is being saved.",
                "Another appearance change is being saved.",
                "Another appearance change is being saved.",
            ),
        ] {
            let unavailable = || AppearanceReply::Unavailable {
                reason: reason.into(),
            };
            let mut settings = Settings::new();
            settings.relay = Box::new(move |body| {
                let request: AppearanceRequest = serde_json::from_slice(body).unwrap();
                let reply = match request.operation {
                    Operation::Query => AppearanceReply::Pending { job: 3 },
                    Operation::Poll { .. } => unavailable(),
                    _ => panic!("only reading is asked"),
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            });
            let refused = settings.ask_appearance().unwrap_err();
            assert_eq!(refused.render(), read);

            let mut settings = Settings::new();
            settings.relay = Box::new(move |body| {
                let request: AppearanceRequest = serde_json::from_slice(body).unwrap();
                let reply = match request.operation {
                    Operation::Query => AppearanceReply::Current {
                        snapshot: Snapshot::default(),
                        outputs: Vec::new(),
                        warnings: Vec::new(),
                    },
                    Operation::Apply { .. } => AppearanceReply::Pending { job: 4 },
                    Operation::Poll { job: 4 } => unavailable(),
                    _ => panic!("only reading and one change are asked"),
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            });
            settings.change_appearance(|preferences| preferences.high_contrast = true);
            assert_eq!(settings.failures.notice().as_deref(), Some(shown));
        }
    }
}

#[cfg(test)]
#[path = "localization_tests.rs"]
mod localization_tests;
