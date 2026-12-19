use super::*;

/// Holds the independently bounded solid scene and base64-encoded aggregate
/// raster allowance, with room for canonical state and response metadata.
/// The maximum-composition serialization tests keep these limits consistent.
pub const MAX_PROTOCOL_MESSAGE_BYTES: usize = 512 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerRequest {
    Hello {
        api_version: u32,
        /// Absolute home directory of the broker's session user (privilege drop target and app
        /// `HOME`), sent once at handshake so generations use the broker's identity rather than
        /// querying passwd.
        session_home: String,
        /// Broker-owned session account name sent at handshake so generations (e.g. lock screen /
        /// [`DesktopAction::AuthenticateSession`]) do not re-derive identity from passwd.
        session_user: String,
        /// Raw bytes of SeedDesk's checkout root, when running from one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seeddesk_checkout: Option<Vec<u8>>,
    },
    Restore {
        state: DesktopState,
        #[serde(deserialize_with = "Option::deserialize")]
        repository_catalog: Option<RepositoryCatalog>,
    },
    /// Queries generation key handling against the full state; even broker-owned reload/VT escapes
    /// are still delivered (marked `broker_owned`) so the generation's tracked keyboard state stays
    /// accurate.
    Key {
        state: DesktopState,
        key: KeyPress,
        source: KeyInputSource,
    },
    Event {
        state: DesktopState,
        event: DesktopEvent,
    },
}

/// Key transition sent for both press and release—including releases of consumed or
/// [`broker_owned`](KeyPress::broker_owned) keys (whose routing answer is ignored)—so the
/// generation and [`KeyRepeatPolicy`] do not see keys stuck held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyPress {
    /// Broker identity of this local physical stroke, shared by its press and
    /// release. Zero denotes input without local stroke authority. A delayed
    /// acceptance must name this exact identity rather than a later same-code key.
    #[serde(default)]
    pub press_serial: u64,
    pub modifiers: ShortcutModifiers,
    /// Accepted ISO level-3/5 state at translation time; no source authority.
    #[serde(default)]
    pub other_modifiers: bool,
    /// Physical-device modifiers latched before queueing (None if emulated); used for local consent
    /// gestures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_modifiers: Option<ShortcutModifiers>,
    pub evdev_code: u32,
    /// XKB symbol under the accepted map, group and effective modifiers.
    /// Zero is XKB NoSymbol. Local composition consumes this rather than
    /// guessing a symbol from an evdev position or a printable character.
    #[serde(default)]
    pub keysym: u32,
    pub state: ShortcutKeyState,
    /// True for permanent broker reload/VT escapes (never sent to clients); reported so surrounding
    /// modifier releases are not misread as bare keystrokes, and generations must not assign them a
    /// second meaning.
    pub broker_owned: bool,
    /// Emulated input is never evidence of a local approval press.
    #[serde(default)]
    pub remote: bool,
    /// Excludes control chars (Return/Backspace/Esc/Tab -> None); Ctrl/Alt modifiers are not
    /// applied to the char.
    #[serde(deserialize_with = "Option::deserialize")]
    pub text: Option<char>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopResponse {
    Hello {
        manifest: GenerationManifest,
    },
    Restored {
        state: DesktopState,
    },
    /// Response to [`BrokerRequest::Key`]: `state` and `action` always apply, even when `consumed`
    /// is false or ignored for [`KeyPress::broker_owned`] keys and releases of consumed presses
    /// (preventing orphan releases to clients).
    Key {
        state: DesktopState,
        action: DesktopAction,
        consumed: bool,
        samples: Vec<GenerationSample>,
    },
    Updated {
        state: DesktopState,
        action: DesktopAction,
        samples: Vec<GenerationSample>,
    },
    Rejected {
        reason: String,
    },
}

/// One request as it crosses the pipe.
///
/// [`BrokerRequest`] is the complete request each end reasons about; this is
/// what travels. A restore hands the generation the whole desktop once, and
/// from then on a key or an event carries only the [`DesktopChanges`] since the
/// desktop the generation last answered — see `changes.rs`. The generation's
/// own private state stays in the generation and crosses the pipe only when the
/// broker asks for it with [`WireRequest::Export`], to hand it to a successor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
// Bounded deltas already dominate these variants. Keep their event inline so
// ordinary event transport needs no extra allocation for its small size gap.
#[allow(clippy::large_enum_variant)]
pub enum WireRequest {
    RuntimeExports {
        launcher: std::path::PathBuf,
    },
    BindContract {
        key: crate::desktop_contract::ContractKey,
    },
    Hello {
        api_version: u32,
        session_home: String,
        session_user: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seeddesk_checkout: Option<Vec<u8>>,
    },
    Restore {
        state: DesktopState,
        #[serde(deserialize_with = "Option::deserialize")]
        repository_catalog: Option<RepositoryCatalog>,
    },
    /// Asks the generation for its private state, which only it holds.
    Export,
    /// One-way rejection of preceding proposal; public corrections still delta from proposed view,
    /// generation rolls back opaque state.
    DiscardAnswer,
    Key {
        key: KeyPress,
        source: KeyInputSource,
        /// Monotonic device press ID shared with [`DesktopEvent::PointerButton`]'s
        /// `press_sequence`, assigned at physical arrival; None for releases or non-device input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        press_sequence: Option<u64>,
        #[serde(default, skip_serializing_if = "AdoptedAnswer::is_unknown")]
        previous: AdoptedAnswer,
        #[serde(default, skip_serializing_if = "DesktopChanges::is_empty")]
        changes: DesktopChanges,
    },
    Event {
        event: DesktopEvent,
        #[serde(default, skip_serializing_if = "AdoptedAnswer::is_unknown")]
        previous: AdoptedAnswer,
        #[serde(default, skip_serializing_if = "DesktopChanges::is_empty")]
        changes: DesktopChanges,
    },
    /// Flattened high-frequency form of [`DesktopEvent::PointerMotion`], avoiding nested tagged
    /// event/point serialization on every mouse-move frame.
    Motion {
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "AdoptedAnswer::is_unknown")]
        previous: AdoptedAnswer,
        #[serde(default, skip_serializing_if = "DesktopChanges::is_empty")]
        changes: DesktopChanges,
    },
}

/// Broker press-sequence watermark at adoption of the prior response; prevents stale-press consent
/// approval by letting generations reject physical presses numbered at or below when a prompt was
/// first shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptedAnswer {
    /// Highest press_sequence assigned when previous answer was adopted (None if unadopted or
    /// absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_press: Option<u64>,
}

impl AdoptedAnswer {
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self.at_press.is_none()
    }
}

impl WireRequest {
    #[must_use]
    pub fn event(event: DesktopEvent, previous: AdoptedAnswer, changes: DesktopChanges) -> Self {
        match event {
            DesktopEvent::PointerMotion { position } => Self::Motion {
                x: position.x,
                y: position.y,
                previous,
                changes,
            },
            event => Self::Event {
                event,
                previous,
                changes,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireResponse {
    RuntimeExports {
        publication: std::path::PathBuf,
        exports: Vec<crate::activation_exports::RuntimeExport>,
    },
    ContractBound,
    Hello {
        manifest: GenerationManifest,
    },
    Restored {
        state: DesktopState,
        /// The keyboard to install before routing any input after this restore.
        keyboard: KeyboardPolicy,
        clipboard_history: ClipboardHistoryPolicy,
        /// Initial generic text target, staged until this restore is committed.
        text_input: Option<DesktopTextInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<ThemeTag>,
    },
    Exported {
        generation_state: serde_json::Value,
    },
    Key {
        #[serde(default, skip_serializing_if = "DesktopChanges::is_empty")]
        changes: DesktopChanges,
        #[serde(default = "no_action", skip_serializing_if = "is_no_action")]
        action: DesktopAction,
        consumed: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        samples: Vec<GenerationSample>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<ThemeTag>,
    },
    Updated {
        #[serde(default, skip_serializing_if = "DesktopChanges::is_empty")]
        changes: DesktopChanges,
        #[serde(default = "no_action", skip_serializing_if = "is_no_action")]
        action: DesktopAction,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        samples: Vec<GenerationSample>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<ThemeTag>,
    },
    Rejected {
        reason: String,
    },
}

/// Privacy-bounded theme identifier for the performance snapshot's `appearance`: built-in themes
/// carry their compile-time name, while user-configured asset-repository themes are anonymized to
/// `AssetRepository`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeTag {
    BuiltIn(String),
    AssetRepository,
    Unknown,
}

fn no_action() -> DesktopAction {
    DesktopAction::None
}

fn is_no_action(action: &DesktopAction) -> bool {
    matches!(action, DesktopAction::None)
}

/// Validates generation performance samples folded into the world-readable broker snapshot; names
/// must be compile-time constants whose narrow charset prevents leaking user data like window
/// titles or documents.
pub fn validate_generation_samples(samples: &[GenerationSample]) -> Result<()> {
    if samples.len() > MAX_GENERATION_SAMPLES {
        bail!(
            "generation reported {} performance samples, which exceeds the limit of {MAX_GENERATION_SAMPLES}",
            samples.len()
        );
    }
    for sample in samples {
        if !crate::performance::valid_sample_name(&sample.name) {
            bail!("generation performance sample name is not a declared measurement name");
        }
        if sample.max_ns > sample.total_ns {
            bail!(
                "generation performance sample {} reports a maximum above its own total",
                sample.name
            );
        }
        if sample.count == 0 && sample.total_ns != 0 {
            bail!(
                "generation performance sample {} reports time without an observation",
                sample.name
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;
    fn sample(name: &str) -> GenerationSample {
        GenerationSample {
            name: name.to_owned(),
            count: 3,
            total_ns: 900,
            max_ns: 400,
        }
    }

    #[test]
    fn a_generation_response_carries_bounded_declared_samples() {
        validate_generation_samples(&[]).unwrap();
        validate_generation_samples(&[sample("scene.compose"), sample("state.migrate")]).unwrap();
        // A name that could carry what the user opened is refused outright.
        assert!(validate_generation_samples(&[sample("Untitled - Editor")]).is_err());
        assert!(validate_generation_samples(&[sample("")]).is_err());
        assert!(validate_generation_samples(
            &(0..=MAX_GENERATION_SAMPLES)
                .map(|index| sample(&format!("phase.{index}")))
                .collect::<Vec<_>>()
        )
        .is_err());
        // A total below its own maximum, or time without an observation, is a
        // mismeasurement rather than a measurement.
        assert!(validate_generation_samples(&[GenerationSample {
            name: "scene.compose".to_owned(),
            count: 1,
            total_ns: 10,
            max_ns: 11,
        }])
        .is_err());
        assert!(validate_generation_samples(&[GenerationSample {
            name: "scene.compose".to_owned(),
            count: 0,
            total_ns: 10,
            max_ns: 0,
        }])
        .is_err());
    }

    #[track_caller]
    fn roundtrip<T>(value: &T) -> String
    where
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let encoded = serde_json::to_string(value).unwrap();
        assert_eq!(serde_json::from_str::<T>(&encoded).unwrap(), *value);
        encoded
    }

    fn event_request(event: DesktopEvent) -> BrokerRequest {
        BrokerRequest::Event {
            state: state(),
            event,
        }
    }

    fn move_request(grab_offset: Option<Point>) -> BrokerRequest {
        event_request(DesktopEvent::WindowMoveRequested {
            drag_id: None,
            move_origin: None,
            window: 9,
            button: 272,
            grab_offset,
        })
    }

    #[test]
    fn protocol_round_trip_is_explicitly_tagged() {
        let request = BrokerRequest::Hello {
            api_version: DESKTOP_API_VERSION,
            session_home: "/home/seedtest".to_owned(),
            session_user: "seedtest".to_owned(),
            seeddesk_checkout: None,
        };
        assert!(roundtrip(&request).contains("\"request\":\"hello\""));
    }

    #[test]
    fn pointer_button_round_trip_preserves_the_broker_target() {
        for (target_window, origin) in [Some(9), None].into_iter().flat_map(|target| {
            [
                PointerButtonOrigin::Native,
                PointerButtonOrigin::NativeRetirement,
                PointerButtonOrigin::MouseKeys { key_press: Some(7) },
                PointerButtonOrigin::MouseKeys { key_press: None },
                PointerButtonOrigin::Synthesized,
            ]
            .into_iter()
            .map(move |origin| (target, origin))
        }) {
            let request = event_request(DesktopEvent::PointerButton {
                origin,
                source_time: crate::desktop_protocol::InputTime {
                    epoch: 1,
                    micros: 1_000_000,
                },
                press_sequence: 1,
                position: Point { x: 30.0, y: 40.0 },
                button: 272,
                state: DesktopPointerButtonState::Pressed,
                target_window,
            });
            let encoded = roundtrip(&request);
            assert!(encoded.contains("\"request\":\"event\""));
            assert!(encoded.contains("\"event\":\"pointer_button\""));
            let mut missing = serde_json::to_value(&request).unwrap();
            missing["event"].as_object_mut().unwrap().remove("origin");
            assert!(
                serde_json::from_value::<BrokerRequest>(missing).is_err(),
                "absent provenance must never become native input"
            );
        }
    }

    #[test]
    fn a_wake_is_asked_for_in_the_state_and_answered_as_its_own_event() {
        let request = event_request(DesktopEvent::Wake {
            elapsed_micros: 16_000,
        });
        assert!(roundtrip(&request).contains("\"event\":\"wake\""));
    }

    #[test]
    fn clock_event_round_trip_is_explicitly_tagged() {
        let request = event_request(DesktopEvent::Clock {
            time: WallClockTime {
                year: 2026,
                month: 8,
                day: 4,
                hour: 17,
                minute: 30,
                second: 59,
            },
        });
        assert!(roundtrip(&request).contains("\"event\":\"clock\""));
    }

    #[test]
    fn frames_event_round_trip_is_explicitly_tagged() {
        let request = event_request(DesktopEvent::Frames {
            interval_micros: 1_000_137,
            displays: vec![
                DisplayFrameCount {
                    display: "card0-DP-1".to_owned(),
                    presented: 60,
                },
                DisplayFrameCount {
                    display: "card0-HDMI-A-1".to_owned(),
                    presented: 0,
                },
            ],
        });
        assert!(roundtrip(&request).contains("\"event\":\"frames\""));
    }

    #[test]
    fn window_move_request_round_trip_is_explicitly_tagged() {
        let with_offset = move_request(Some(Point { x: 12.0, y: 34.0 }));
        let encoded = roundtrip(&with_offset);
        assert!(encoded.contains("\"event\":\"window_move_requested\""));
        assert!(encoded.contains("\"grab_offset\""));

        let without_offset = move_request(None);
        assert!(!roundtrip(&without_offset).contains("grab_offset"));

        // A message written without the field still means an ordinary move.
        let legacy = serde_json::json!({
            "request": "event",
            "state": serde_json::to_value(state()).unwrap(),
            "event": {
                "event": "window_move_requested",
                "window": 9,
                "button": 272,
                "move_origin": null
            }
        });
        assert_eq!(
            serde_json::from_value::<BrokerRequest>(legacy).unwrap(),
            without_offset
        );
    }

    #[test]
    fn session_directives_round_trip_with_explicit_tags() {
        for (directive, tag) in [
            (SessionDirective::PowerOff, "power_off"),
            (SessionDirective::Reboot, "reboot"),
            (SessionDirective::EndSession, "end_session"),
        ] {
            let encoded = roundtrip(&DesktopAction::SessionDirective { directive });
            assert!(encoded.contains("\"action\":\"session_directive\""));
            assert!(encoded.contains(&format!("\"directive\":\"{tag}\"")));
        }
    }
}

/// Permanent resource-owner escapes. Both dispatch and shortcut explanations
/// read this definition; generation policy cannot replace these operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermanentShortcut {
    Reload,
    DisableEffect,
    SwitchVt(u8),
}
impl PermanentShortcut {
    pub fn matching(modifiers: ShortcutModifiers, code: u32) -> Option<Self> {
        if modifiers.ctrl && modifiers.alt && modifiers.shift && code == 18 {
            return Some(Self::DisableEffect);
        }
        if modifiers.logo && code == 17 {
            return Some(Self::Reload);
        }
        if modifiers.ctrl && modifiers.alt {
            let vt = match code {
                59..=68 => (code - 58) as u8,
                87 => 11,
                88 => 12,
                _ => return None,
            };
            return Some(Self::SwitchVt(vt));
        }
        None
    }
    pub fn description(self) -> String {
        match self {
            Self::Reload => "Reload SeedDesk (Super+W)".to_owned(),
            Self::DisableEffect => "Turn off desktop effects (Ctrl+Alt+Shift+E)".to_owned(),
            Self::SwitchVt(vt) => format!("Switch to console {vt} (Ctrl+Alt+F{vt})"),
        }
    }
}
