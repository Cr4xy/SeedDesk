use super::*;

/// A bounded cause of an application start failure; diagnostic chains stay in the broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationLaunchFailureKind {
    UnknownApplication,
    ProgramUnavailable,
    Busy,
    PreparationFailed,
    StartFailed,
    /// A sandboxed app with internet access whose network connection could
    /// not be set up; it was never let run without it.
    NetworkUnavailable,
}

/// Why a source-dependent clipboard could not be kept after its source closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardPreservationFailureKind {
    MemoryUnavailable,
    StorageFull,
    StorageUnavailable,
    SourceStopped,
    SourceUnreadable,
    TooManyFormats,
    Busy,
}

/// What the person's choice of a window in a whole-window pick is for, so
/// the desktop can tell them what clicking a window will do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowPickPurpose {
    /// A program, such as Task Manager, asked to find the process behind the
    /// window; the broker resolves it from display-server credentials.
    FindProcess,
    /// Take Over in the Mutator: the window is offered to a chat's agent to
    /// control, once the person allows it there.
    AgentControl,
}

/// Input-source time; seat suspension retires `epoch` even though the monotonic clock continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputTime {
    pub epoch: u64,
    pub micros: u64,
}

impl InputTime {
    pub fn elapsed_since(self, earlier: Self) -> Option<std::time::Duration> {
        (self.epoch != 0 && self.epoch == earlier.epoch)
            .then(|| self.micros.checked_sub(earlier.micros))
            .flatten()
            .map(std::time::Duration::from_micros)
    }
}

#[cfg(test)]
mod input_time_tests {
    use super::*;

    #[test]
    fn source_intervals_require_one_forward_nonzero_epoch_and_keep_microseconds() {
        let first = InputTime {
            epoch: 1,
            micros: 1_000_001,
        };
        assert_eq!(
            InputTime {
                epoch: 1,
                micros: 1_160_002
            }
            .elapsed_since(first),
            Some(std::time::Duration::from_micros(160_001))
        );
        assert_eq!(
            InputTime {
                epoch: 2,
                micros: 1_160_002
            }
            .elapsed_since(first),
            None
        );
        assert_eq!(
            InputTime {
                epoch: 1,
                micros: 1_000_000
            }
            .elapsed_since(first),
            None
        );
        assert_eq!(
            InputTime {
                epoch: 0,
                micros: 0
            }
            .elapsed_since(InputTime {
                epoch: 0,
                micros: 0
            }),
            None
        );
        let press = PointerPress {
            sequence: 3,
            time: first,
            button: 272,
            position: Point { x: 1.0, y: 2.0 },
        };
        for origin in [
            MovePressOrigin::ImplicitGrab(press),
            MovePressOrigin::CurrentHeld(press),
        ] {
            let encoded = serde_json::to_string(&origin).unwrap();
            assert_eq!(
                serde_json::from_str::<MovePressOrigin>(&encoded).unwrap(),
                origin
            );
        }
    }
}

/// Receipt provenance only, not permission; check any outer `RemoteInput` envelope first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButtonOrigin {
    Native,
    /// Synthesized on device loss/disable to end a hold; never a physical approval gesture.
    NativeRetirement,
    MouseKeys {
        /// Shares sequence and age with the originating physical key press; `None` on release.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_press: Option<u64>,
    },
    /// Produced by a remote session or a generation accessibility action.
    Synthesized,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub enum TouchpadSwipeStage {
    Begin {
        fingers: u32,
    },
    /// The fingers moved by this much since the last step.
    Update {
        dx: f64,
        dy: f64,
    },
    /// The fingers lifted, or the swipe was given up: by libinput, when
    /// another finger came down or one lifted early, or by the broker.
    End {
        cancelled: bool,
    },
}

/// Physical/emulated sources use separate epochs; `sequence` includes unrequested presses and never
/// grants local consent.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerPress {
    pub sequence: u64,
    pub time: InputTime,
    pub button: u32,
    pub position: Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "press",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum MovePressOrigin {
    /// The native request named this live implicit grab's serial.
    ImplicitGrab(PointerPress),
    /// X11 provides no serial; this is the currently held button, not proof of the triggering
    /// press.
    CurrentHeld(PointerPress),
}

impl MovePressOrigin {
    pub fn press(self) -> PointerPress {
        match self {
            Self::ImplicitGrab(press) | Self::CurrentHeld(press) => press,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutKeyState {
    Pressed,
    Released,
}

/// Civil wall-clock reading in the broker's local time zone.
/// The broker owns the time source and tzdb so generations stay deterministic without calendar
/// arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallClockTime {
    pub year: i32,
    /// 1 through 12.
    pub month: u8,
    /// 1 through 31.
    pub day: u8,
    /// 0 through 23.
    pub hour: u8,
    pub minute: u8,
    /// 0 through 60; 60 only inside a leap second.
    pub second: u8,
}

/// Frames scanned out on one display over a sampling interval (a broker-owned display fact like its
/// mode).
/// Turning counts into rates and displaying them is generation policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayFrameCount {
    /// The [`DesktopDisplay::name`] these frames were scanned out on.
    pub display: String,
    /// Frames whose page flip completed on that display during the interval.
    pub presented: u32,
}

/// The most voices one [`DesktopEvent::ThemeSynthVoices`] carries.
pub const MAX_THEME_SYNTH_VOICES: usize = 64;

/// One voice the theme's world module asked for, as the render daemon handed it over: a bounded
/// description, never samples. The generation brings each number into its range before playing it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSynthVoice {
    /// 0 sine, 1 triangle, 2 saw, 3 struck body, 4 filtered noise.
    pub waveform: u8,
    pub frequency_hz: f32,
    pub duration_ms: f32,
    pub gain: f32,
    pub attack_ms: f32,
    pub decay_ms: f32,
    pub brightness: f32,
    pub pan: f32,
}

fn deserialize_theme_synth_voices<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ThemeSynthVoice>, D::Error> {
    struct Voices;
    impl<'de> serde::de::Visitor<'de> for Voices {
        type Value = Vec<ThemeSynthVoice>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "at most {MAX_THEME_SYNTH_VOICES} voices")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut voices = Vec::new();
            while let Some(voice) = sequence.next_element()? {
                if voices.len() == MAX_THEME_SYNTH_VOICES {
                    return Err(serde::de::Error::invalid_length(voices.len() + 1, &self));
                }
                voices.push(voice);
            }
            Ok(voices)
        }
    }
    deserializer.deserialize_seq(Voices)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopEvent {
    /// One reference to the same generation's original input evidence, or a
    /// refusal. Neither this reply nor its receipt supplies a new gesture.
    DesktopIntentRetained {
        request: u64,
        intent: Option<DesktopIntentId>,
    },
    /// One answer to the same generation's deliberate-input token request.
    /// None is a refusal, never permission to choose another target.
    ActivationTokenReady {
        request: u64,
        target: ActivationTokenTarget,
        token: Option<String>,
    },
    /// One complete engine batch, attested against the local context it saw.
    TextInput {
        transaction: seeddesk_ui_contract::composition::Transaction,
        /// Broker-monotonic batch identity, distinct from the engine serial.
        sequence: u64,
    },
    /// The engine withdrew or was suspended; committed text stays intact.
    TextInputReset {
        target: seeddesk_ui_contract::composition::Target,
        /// A complete batch queued before this engine reset or destruction.
        after_transaction: Option<u64>,
    },
    /// An authorized engine returned a key to a compositor-local field.
    TextInputKey {
        target: seeddesk_ui_contract::composition::Target,
        key: KeyPress,
        /// A preceding batch queued before the broker received its new context.
        after_transaction: Option<u64>,
    },

    /// One exceptional broker refusal that the shell should explain through
    /// its ordinary notification UI. The broker supplies the operational
    /// facts; the generation owns placement and notification lifetime.
    OperationalNotice {
        summary: String,
        body: String,
    },
    /// Canonical windows, shell surfaces or outputs changed in the running
    /// session. Reconcile placement without restoring a generation: local
    /// input and authentication still belong to the active worker.
    StateChanged,
    WindowOverlayInput {
        overlay: u64,
        input: WindowOverlayInput,
    },
    /// A canonical toplevel adopted by the broker; matching `DesktopWindow` carries authenticated
    /// provenance and client-declared parent.
    /// `desktop_initiated` attests only the first window of a direct foreground op (service
    /// launches must redeem a token); generation decides focus.
    WindowArrived {
        window: u64,
        desktop_initiated: bool,
    },
    /// Fenced to one service grant; nested `RemoteInput` envelopes are refused.
    RemoteInput {
        input: u64,
        payload: Box<DesktopEvent>,
    },
    InputStreamEnded {
        input: u64,
    },
    PointerMotion {
        position: Point,
    },
    PointerAssistanceChanged {
        state: DesktopPointerAssistance,
    },
    PointerAssistResult {
        request: u64,
        accepted: bool,
    },
    PointerButton {
        origin: PointerButtonOrigin,
        position: Point,
        button: u32,
        state: DesktopPointerButtonState,
        source_time: InputTime,
        press_sequence: u64,
        /// Canonical window owning the broker's pointer-focused surface.
        #[serde(deserialize_with = "Option::deserialize")]
        target_window: Option<u64>,
    },
    /// Vertical pointer-axis frame; positive matches Wayland client direction.
    /// Magnitude is preserved for both touchpad and wheel (use sign for stepping).
    PointerAxis {
        vertical: f64,
    },
    /// Swipes claimed in `claimed_swipe_fingers` are hidden from clients and cancelled on session
    /// protection; deltas are libinput accelerated pointer units.
    TouchpadSwipe {
        stage: TouchpadSwipeStage,
        source_time: InputTime,
    },
    /// A standard application inhibitor was added, removed, disconnected, or
    /// changed visibility. The complete bounded account is in
    /// [`DesktopState::idle_inhibitors`]; the event carries no caller content.
    IdleInhibitorsChanged,
    /// Client cursor ask changed in [`DesktopState::pointer_cursor`]; carries no client content.
    /// Sent only when no other event already delivered the updated state.
    PointerCursorChanged,
    /// A Wayland client asked the desktop to begin one modal widget pick.
    /// The opaque identity is broker-owned and is returned unchanged in every
    /// query and completion action.
    WidgetPickRequested {
        picker: u64,
    },
    /// The requesting client destroyed its pick object before a selection was
    /// made.  A desktop showing that picker must withdraw it.
    WidgetPickCancelled {
        picker: u64,
    },
    /// The desktop was asked to begin one modal pick of a whole window. The
    /// generation chooses and highlights a canonical window; the broker then
    /// does what `purpose` names with it.
    WindowProcessPickRequested {
        picker: u64,
        purpose: WindowPickPurpose,
    },
    /// The requesting client destroyed its process-pick object before a
    /// window was chosen. A desktop showing that picker must withdraw it.
    WindowProcessPickCancelled {
        picker: u64,
    },
    /// A window answered the query the generation issued, or had no provider
    /// able to answer.  Application-supplied geometry has already been
    /// validated and translated into desktop scene coordinates by the broker.
    WidgetInspection {
        picker: u64,
        query: u32,
        window: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        inspection: Option<WidgetInspection>,
    },
    /// Trusted operational tooling requested one bounded source-aware UI
    /// snapshot. No public Wayland client can mint this request identity.
    UiInventoryRequested {
        request: u64,
    },
    /// One application window answered an inventory query, explicitly did
    /// not implement the opt-in provider, or could not answer it now.
    WidgetInventory {
        request: u64,
        query: u32,
        window: u64,
        reply: WidgetInventoryProviderReply,
    },
    /// Reply to [`DesktopAction::ReadClipboard`] echoing `request` unchanged.
    /// `content` is `None` when no requested media type was offered, the holder never wrote it, or
    /// the data was not valid text as offered.
    ClipboardRead {
        request: u64,
        #[serde(deserialize_with = "Option::deserialize")]
        content: Option<ClipboardText>,
    },
    /// One exact broker-owned data-device drag began or ended. The canonical
    /// snapshot/delta remains current truth if transitions are queued together.
    /// When `active` is false and a drop was accepted by a canonical window,
    /// `dropped_window` names that exact receiving window; a cancelled,
    /// refused, or non-window drop leaves it absent.
    DragStateChanged {
        drag: ActiveDrag,
        active: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dropped_window: Option<u64>,
    },
    /// Client interactive move request; broker verifies the native implicit grab, while X11
    /// provides only current-held button evidence in `move_origin`.
    /// For `xdg-toplevel-drag`, `grab_offset` holds the client anchor; whether and how the window
    /// moves is generation policy.
    WindowMoveRequested {
        window: u64,
        button: u32,
        #[serde(deserialize_with = "Option::deserialize")]
        move_origin: Option<MovePressOrigin>,
        /// Pointer-to-window-origin offsets from `xdg-toplevel-drag`.
        /// Absent for ordinary moves, where the generation computes offsets from pointer position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grab_offset: Option<Point>,
        /// Present only for a move attached to this exact data-device drag.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        drag_id: Option<DesktopDragId>,
    },
    /// Client request to change window-management state of its mapped window.
    /// Broker resolves the canonical window and forwards the unanswered ask; generation policy
    /// decides whether, how, and where it changes.
    WindowStateRequested {
        window: u64,
        request: WindowStateRequest,
    },
    WindowProbe {
        window: u64,
        client_connection: u64,
        token: u64,
        outcome: WindowProbeOutcome,
    },
    WindowForceQuit {
        window: u64,
        client_connection: u64,
        outcome: WindowForceQuitOutcome,
    },
    /// Client presented a valid `xdg_activation_v1` token (identity, serial, seat, surface, target,
    /// age, app ID checked) which the broker consumes before emitting.
    /// Whether the target is focused, restored, raised, or marked for attention is generation
    /// policy.
    WindowActivationRequested {
        window: u64,
    },
    /// A live client asks for attention without requesting activation. The
    /// generation decides whether to mark it and clears the mark on focus.
    WindowAttentionRequested {
        window: u64,
    },
    /// The wall-clock second changed. Sent only to a generation whose
    /// manifest declares `wall_clock` interest; whether and where the time is
    /// shown is generation policy.
    Clock {
        time: WallClockTime,
    },
    /// 1Hz renderer stats (same tick as `Clock`) sent only when manifest declares
    /// `frame_statistics`; desktop composes on damage, not continuously.
    /// Counts cover only the interval since the previous tick and are never carried forward across
    /// withheld reports.
    Frames {
        /// How long the interval was, measured on the monotonic clock so a
        /// wall clock that steps never distorts a rate derived from it.
        interval_micros: u64,
        /// Every display the broker was driving when the interval ended.
        displays: Vec<DisplayFrameCount>,
    },
    /// The broker updated the temporary display lease or its outcome.
    DisplayConfigurationChanged,
    /// Timer requested via [`DesktopState::wake_after_micros`] is due with no other event.
    /// Returning a state that requests no further wake-up ends the sequence.
    Wake {
        /// Monotonic microseconds since the previous `Wake` (including round-trip) or since first
        /// armed.
        elapsed_micros: u64,
    },
    /// Reply to [`DesktopAction::AuthenticateSession`] echoing `attempt`; exactly one arrives per
    /// action regardless of duration.
    /// Stale attempts the desktop has moved on from are expected and should be ignored.
    SessionAuthenticationPrompt {
        attempt: u64,
        prompt: SessionPrompt,
    },
    SessionAuthenticated {
        attempt: u64,
        outcome: AuthenticationOutcome,
    },
    /// Withdraw front-session capabilities synchronously before VT switch; there is no inverse
    /// resume event.
    SessionSuspending,
    /// Keyboard resource continuity or its effective layout changed.
    KeyboardChanged,
    /// Actual current-owner geometry changed. Unlike a keyboard replacement,
    /// this does not retire held keys or input continuity.
    TargetGeometryChanged,
    InputRouting {
        input: InputRoutingEvent,
    },
    TabletDevices {
        #[serde(rename = "devices")]
        event: TabletDevicesEvent,
    },
    PowerChanged,
    /// One admitted power operation completed. Independent workers retain
    /// each reply until delivery; the snapshot's last_result is only a summary.
    PowerCompleted {
        result: PowerResult,
    },
    /// An account power-off or reboot command failed. The login remains live;
    /// generation policy presents the refusal without discarding its lock.
    SessionDirectiveRefused,
    /// A hint to read the exact broker-owned executable snapshot in this state.
    /// The result remains retained until a response adopting that state returns.
    PreparedExecutablesChanged,
    /// Broker-owned background-work protection availability changed. The exact
    /// state is in [`DesktopState::background_work_unavailable`].
    BackgroundWorkChanged,
    PersistentStateSaved {
        /// The exact explicit request carried by this write, including a
        /// refused queue admission. Ordinary automatic writes leave it absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<PersistentWriteId>,
        state: serde_json::Value,
        error: Option<String>,
    },
    PointerDevices {
        request: Option<u64>,
        inventory: PointerDeviceInventory,
        error: Option<String>,
    },
    /// Bounded relay message where the broker derived `application_id` from kernel credentials and
    /// process ancestry.
    /// `body` is opaque bytes whose protocol and policy belong solely to the generation.
    TransferMediationRequested {
        mediation: Box<TransferMediationRequest>,
    },
    TransferMediationDelivery {
        request: u64,
        outcome: TransferMediationDelivery,
    },
    TransferMediationEnded {
        request: u64,
        reason: TransferMediationEnd,
    },
    DesktopServiceRequest {
        request: u64,
        /// Broker-authenticated peer at the relay socket.
        /// Apps cannot claim `ActiveDesktop`: that requires kernel peer PID == the exact generation
        /// process owned by the broker.
        source: DesktopServiceRequestSource,
        /// `None` means unconfined (or Control Desktop); `Some(NetworkCapability::None)` means
        /// confined with no network or unreadable caller.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confined_network: Option<Box<crate::desktop_protocol::NetworkCapability>>,
        application_id: String,
        /// Exact broker-derived launch/process scope for this call. A handle
        /// owned by another private bus is never equivalent merely because its
        /// application label or D-Bus unique name happens to match.
        application_instance: DesktopApplicationInstance,
        /// Optional persistent identity authenticated independently from the
        /// launch family. Unknown descendants and unverifiable sandboxes have
        /// none; their exact runtime owner above still controls resources.
        #[serde(default)]
        principal: Option<crate::service_principal::DesktopServicePrincipal>,
        /// True only when the broker verified a native relay's executable/process/domain and live
        /// delegated incarnation (independent of `principal`).
        /// Legacy, direct application, and unverified relay calls are false.
        #[serde(default)]
        authenticated_relay: bool,
        /// Exact declared image of the authenticated live caller, retained independently of the
        /// launcher.
        /// Generation still owns source policy, install/recipe checks, and activation authority
        /// after caller exit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authenticated_image: Option<Box<crate::launch_image::AuthenticatedImage>>,
        /// Bounded, kernel-read description of the processes behind the call,
        /// for a generation that has to tell a person who is asking. It is
        /// descriptive only and never authorizes remembered permission.
        origin: DesktopServiceOrigin,
        body: Vec<u8>,
        /// Whether the call carried its one allowed descriptor.  The
        /// descriptor stays broker-owned until a capture/image action consumes
        /// it, and is closed with the request on every other path.
        descriptor: bool,
    },
    /// Result of retaining the exact pending request's endpoint. No resource
    /// paths or descriptors cross the generation protocol.
    ServiceSocketAdopted {
        request: u64,
        application_instance: DesktopApplicationInstance,
        outcome: DesktopServiceSocketOutcome,
    },
    /// The endpoint is already shut down and absent from canonical inventory.
    ServiceSocketRevoked {
        lease: DesktopServiceSocketLease,
        reason: DesktopServiceSocketRevocation,
    },
    /// The application-side service call disappeared before the generation
    /// answered it.  This is the cancellation primitive for any asynchronous
    /// service built over the relay.
    DesktopServiceRequestClosed {
        request: u64,
    },
    /// Output is fenced across generation replacement until re-established with the same ID;
    /// omitting it closes the socket.
    DesktopServiceSubscriptionRestored {
        request: u64,
    },
    /// Result of an explicit reread. None denotes a missing file: keep the
    /// current session choices. Only the generation interprets this value.
    PersistentStateRead {
        state: Option<serde_json::Value>,
        error: Option<String>,
    },
    /// A start attempt failed before it became a running application. The
    /// generation retires only this context and answers the initiating press.
    ApplicationLaunchFailed {
        application_id: String,
        launch_context: u64,
        reason: ApplicationLaunchFailureKind,
        /// What the tool that failed said, bounded plain text, for the causes
        /// whose notice gives it ([`ApplicationLaunchFailureKind::NetworkUnavailable`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A launch now waits for the person's answer
    /// ([`DesktopState::open_path_links`]), so nothing of it draws until then.
    LaunchWaitsForAnswer {
        application_id: String,
        launch_context: u64,
    },
    /// One broker-tracked launch has ended. Generation-owned services use its
    /// exact identity to withdraw consent and stop resources; an application
    /// ID alone cannot close another concurrently running instance.
    ApplicationExited {
        application_id: String,
        application_instance: DesktopApplicationInstance,
        /// Opaque context from [`DesktopAction::LaunchApplication`], or 0 if uncorrelated.
        /// Needed to identify launches that exit before opening any window (which lack
        /// [`DesktopWindow::launch_context`]).
        launch_context: u64,
        outcome: ApplicationExitOutcome,
        process_role: ApplicationProcessRole,
        /// Exact identity probed from the bundled executable installed in the
        /// active registry. System applications carry none and therefore
        /// cannot be mistaken for a SeedDesk-built artifact.
        build_id: Option<String>,
        /// Present only when the broker durably wrote the safe half of a
        /// bounded frozen evidence capsule for this failure.
        incident_id: Option<String>,
        occurred_unix_ms: u64,
        lifetime_millis: u64,
    },
    /// Generic capture stream accepted source/destination and wrote its first frame.
    /// Emitted only for the generic start action; the older registered-recorder action keeps its
    /// own event sequence.
    DesktopCaptureStarted {
        capture: u64,
    },
    /// A one-shot capture has finished writing its image descriptor, or was
    /// refused without writing anything.
    DesktopImageCaptured {
        capture: u64,
        width: u32,
        height: u32,
        outcome: DesktopCaptureOutcome,
    },
    /// Private application bus changed an inhibitor or end-session participant; see
    /// [`DesktopState::application_session_control`].
    /// Carries no caller-supplied label or reason into diagnostics.
    ApplicationSessionControlChanged,
    /// A selected audio source stopped while the video continues.
    DesktopCaptureAudioLost {
        capture: u64,
        loss: DesktopCaptureAudioLoss,
    },
    /// A window retained its last complete image after a card withdrawal.
    WindowFrameUnavailable {
        window: u64,
    },
    /// Window presented on its own transform (e.g. during a move/transition) redrew at a new
    /// logical-pixel size.
    /// Sent only on size changes, never for a stationary window.
    WindowRedrawn {
        window: u64,
        width: i32,
        height: i32,
    },
    /// Emitted only after the consuming program exits, so any output file it wrote is finished.
    DesktopCaptureEnded {
        capture: u64,
        /// Frames the stream handed over in its whole life.
        frames: u64,
        outcome: DesktopCaptureOutcome,
        #[serde(default)]
        audio_lost: Vec<DesktopCaptureAudioLoss>,
    },
    /// One bounded registered background job has exited or reached its
    /// broker-enforced deadline. Exactly one answer follows every accepted
    /// job, carrying the generation's opaque handle back unchanged.
    BackgroundJobEnded {
        job: u64,
        outcome: BackgroundJobOutcome,
    },
    /// Result of a declared clipboard conversion; emitted once per broker-started conversion
    /// (cached subsequent pastes emit nothing).
    /// Carries outcome only, never the converted bytes.
    ClipboardConverted {
        target_mime_type: String,
        /// The selection this ran against, as the broker counts selections. A
        /// desktop that copied something else while the program ran can see
        /// that the answer is about what came before.
        revision: u64,
        outcome: ClipboardConversionOutcome,
    },
    /// A complete source-independent copy could not be retained. Diagnostic
    /// chains stay in the broker; the generation explains this bounded cause.
    ClipboardPreservationFailed {
        reason: ClipboardPreservationFailureKind,
    },
    /// The clipboard history changed: a copy was kept, saved, restored or
    /// forgotten. The complete account is in
    /// [`DesktopState::clipboard_history`]; the event carries no content.
    ClipboardHistoryChanged,
    /// Writing a copy to the clipboard history or forgetting one failed. The
    /// copy stays where it was; diagnostic chains stay in the broker.
    ClipboardHistoryFailed {
        reason: ClipboardHistoryFailureKind,
    },
    /// Voices the active theme's world module started, at most [`MAX_THEME_SYNTH_VOICES`]. Sent
    /// only while the session is unlocked and Event sounds is on; whether and how they sound is
    /// the generation's.
    ThemeSynthVoices {
        #[serde(deserialize_with = "deserialize_theme_synth_voices")]
        voices: Vec<ThemeSynthVoice>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardHistoryFailureKind {
    /// A copy could not be written to disk, so it is not kept.
    SaveFailed,
    /// A kept copy could not be read back, so it was not put on the
    /// clipboard.
    RestoreFailed,
    ForgetFailed,
}

/// Broker-authenticated peer class for a desktop-service request (distinct from
/// [`DesktopServiceOrigin`], which is descriptive only).
/// Only this value authorizes which generation-owned service protocol may decode the opaque body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopServiceRequestSource {
    /// Only for desktop_access on a verified relay of a confined launch.
    DesktopAccess {
        inspect: bool,
        control: bool,
    },
    Application,
    ActiveDesktop,
}

impl DesktopEvent {
    /// Payload-free event discriminant used in rejection logs.
    /// Avoids writing sensitive payloads (pointer positions, clock readings) into the journal.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::DesktopIntentRetained { .. } => "desktop_intent_retained",
            Self::ActivationTokenReady { .. } => "activation_token_ready",
            Self::TextInput { .. } => "text_input",
            Self::TextInputReset { .. } => "text_input_reset",
            Self::TextInputKey { .. } => "text_input_key",
            Self::OperationalNotice { .. } => "operational_notice",
            Self::StateChanged => "state_changed",
            Self::RemoteInput { .. } => "remote_input",
            Self::InputStreamEnded { .. } => "input_stream_ended",
            Self::PointerMotion { .. } => "pointer_motion",
            Self::PointerAssistanceChanged { .. } => "pointer_assistance_changed",
            Self::PointerAssistResult { .. } => "pointer_assist_result",
            Self::PointerButton { .. } => "pointer_button",
            Self::PointerAxis { .. } => "pointer_axis",
            Self::TouchpadSwipe { .. } => "touchpad_swipe",
            Self::IdleInhibitorsChanged => "idle_inhibitors_changed",
            Self::PointerCursorChanged => "pointer_cursor_changed",
            Self::WidgetPickRequested { .. } => "widget_pick_requested",
            Self::WidgetPickCancelled { .. } => "widget_pick_cancelled",
            Self::WindowProcessPickRequested { .. } => "window_process_pick_requested",
            Self::WindowProcessPickCancelled { .. } => "window_process_pick_cancelled",
            Self::WidgetInspection { .. } => "widget_inspection",
            Self::UiInventoryRequested { .. } => "ui_inventory_requested",
            Self::WidgetInventory { .. } => "widget_inventory",
            Self::ClipboardRead { .. } => "clipboard_read",
            Self::DragStateChanged { .. } => "drag_state_changed",
            Self::WindowMoveRequested { .. } => "window_move_requested",
            Self::WindowStateRequested { .. } => "window_state_requested",
            Self::WindowProbe { .. } => "window_probe",
            Self::WindowForceQuit { .. } => "window_force_quit",
            Self::WindowOverlayInput { .. } => "window_overlay_input",
            Self::WindowArrived { .. } => "window_arrived",
            Self::WindowActivationRequested { .. } => "window_activation_requested",
            Self::WindowAttentionRequested { .. } => "window_attention_requested",
            Self::Clock { .. } => "clock",
            Self::Frames { .. } => "frames",
            Self::DisplayConfigurationChanged => "display_configuration_changed",
            Self::Wake { .. } => "wake",
            Self::SessionAuthenticationPrompt { .. } => "session_authentication_prompt",
            Self::SessionAuthenticated { .. } => "session_authenticated",
            Self::PowerChanged => "power_changed",
            Self::PowerCompleted { .. } => "power_completed",
            Self::SessionDirectiveRefused => "session_directive_refused",
            Self::PreparedExecutablesChanged => "prepared_executables_changed",
            Self::BackgroundWorkChanged => "background_work_changed",
            Self::SessionSuspending => "session_suspending",
            Self::KeyboardChanged => "keyboard_changed",
            Self::TargetGeometryChanged => "target_geometry_changed",
            Self::InputRouting { .. } => "input_routing",
            Self::TabletDevices { .. } => "tablet_devices",
            Self::PersistentStateSaved { .. } => "persistent_state_saved",
            Self::PersistentStateRead { .. } => "persistent_state_read",
            Self::PointerDevices { .. } => "pointer_devices",
            Self::TransferMediationRequested { .. } => "transfer_mediation_requested",
            Self::TransferMediationDelivery { .. } => "transfer_mediation_delivery",
            Self::TransferMediationEnded { .. } => "transfer_mediation_ended",
            Self::DesktopServiceRequest { .. } => "desktop_service_request",
            Self::ServiceSocketAdopted { .. } => "service_socket_adopted",
            Self::ServiceSocketRevoked { .. } => "service_socket_revoked",
            Self::DesktopServiceRequestClosed { .. } => "desktop_service_request_closed",
            Self::DesktopServiceSubscriptionRestored { .. } => {
                "desktop_service_subscription_restored"
            }
            Self::ApplicationLaunchFailed { .. } => "application_launch_failed",
            Self::LaunchWaitsForAnswer { .. } => "launch_waits_for_answer",
            Self::ApplicationExited { .. } => "application_exited",
            Self::DesktopCaptureStarted { .. } => "desktop_capture_started",
            Self::DesktopImageCaptured { .. } => "desktop_image_captured",
            Self::ApplicationSessionControlChanged => "application_session_control_changed",
            Self::WindowFrameUnavailable { .. } => "window_frame_unavailable",
            Self::WindowRedrawn { .. } => "window_redrawn",
            Self::DesktopCaptureAudioLost { .. } => "desktop_capture_audio_lost",
            Self::DesktopCaptureEnded { .. } => "desktop_capture_ended",
            Self::BackgroundJobEnded { .. } => "background_job_ended",
            Self::ClipboardPreservationFailed { .. } => "clipboard_preservation_failed",
            Self::ClipboardHistoryChanged => "clipboard_history_changed",
            Self::ClipboardHistoryFailed { .. } => "clipboard_history_failed",
            Self::ClipboardConverted { .. } => "clipboard_converted",
            Self::ThemeSynthVoices { .. } => "theme_synth_voices",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn theme_synth_voices_travel_whole_and_a_longer_burst_is_refused() {
        let event = |count| DesktopEvent::ThemeSynthVoices {
            voices: vec![
                ThemeSynthVoice {
                    waveform: 4,
                    frequency_hz: 440.5,
                    duration_ms: 100.0,
                    gain: 0.5,
                    attack_ms: 1.0,
                    decay_ms: 50.0,
                    brightness: 0.25,
                    pan: -1.0,
                };
                count
            ],
        };
        let most = event(MAX_THEME_SYNTH_VOICES);
        let json = serde_json::to_string(&most).unwrap();
        assert_eq!(serde_json::from_str::<DesktopEvent>(&json).unwrap(), most);
        let more = serde_json::to_string(&event(MAX_THEME_SYNTH_VOICES + 1)).unwrap();
        assert!(serde_json::from_str::<DesktopEvent>(&more).is_err());
    }

    /// The event kind travels into the journal beside a rejection. It must stay
    /// a fixed name rather than the event, because the payloads carry pointer
    /// positions and clock readings that no diagnosis needs.
    #[test]
    fn every_desktop_event_kind_is_a_distinct_payload_free_name() {
        let target = seeddesk_ui_contract::composition::Target {
            identity: 1,
            revision: 1,
        };
        let events = [
            DesktopEvent::DesktopIntentRetained {
                request: 9,
                intent: None,
            },
            DesktopEvent::ActivationTokenReady {
                request: 9,
                target: ActivationTokenTarget::Process {
                    pid: 10,
                    start_ticks: 11,
                },
                token: None,
            },
            DesktopEvent::TextInput {
                sequence: 1,
                transaction: seeddesk_ui_contract::composition::Transaction {
                    target,
                    serial: 1,
                    update: seeddesk_ui_contract::composition::Update {
                        commit: Some("private".into()),
                        ..Default::default()
                    },
                },
            },
            DesktopEvent::TextInputReset {
                target,
                after_transaction: Some(1),
            },
            DesktopEvent::TextInputKey {
                target,
                after_transaction: Some(1),
                key: KeyPress {
                    press_serial: 0,
                    keysym: 0,
                    other_modifiers: false,
                    physical_modifiers: None,
                    evdev_code: 16,
                    state: ShortcutKeyState::Pressed,
                    modifiers: ShortcutModifiers::default(),
                    broker_owned: false,
                    remote: true,
                    text: Some('q'),
                },
            },
            DesktopEvent::OperationalNotice {
                summary: "Application 123 was closed".into(),
                body: "Application 456 exceeded the surface nesting limit".into(),
            },
            DesktopEvent::PointerMotion {
                position: Point { x: 1.0, y: 2.0 },
            },
            DesktopEvent::PointerButton {
                origin: crate::desktop_protocol::PointerButtonOrigin::Native,
                source_time: crate::desktop_protocol::InputTime {
                    epoch: 1,
                    micros: 1_000_000,
                },
                press_sequence: 1,

                position: Point { x: 1.0, y: 2.0 },
                button: 272,
                state: DesktopPointerButtonState::Pressed,
                target_window: Some(9),
            },
            DesktopEvent::PointerAxis { vertical: -1.0 },
            DesktopEvent::ThemeSynthVoices { voices: Vec::new() },
            DesktopEvent::TouchpadSwipe {
                stage: TouchpadSwipeStage::Update { dx: 3.0, dy: -1.0 },
                source_time: crate::desktop_protocol::InputTime {
                    epoch: 1,
                    micros: 2_000_000,
                },
            },
            DesktopEvent::WidgetPickRequested { picker: 17 },
            DesktopEvent::WidgetPickCancelled { picker: 17 },
            DesktopEvent::WindowProcessPickRequested {
                picker: 18,
                purpose: WindowPickPurpose::FindProcess,
            },
            DesktopEvent::WindowProcessPickCancelled { picker: 18 },
            DesktopEvent::WidgetInspection {
                picker: 17,
                query: 4,
                window: 9,
                inspection: None,
            },
            DesktopEvent::UiInventoryRequested { request: 91 },
            DesktopEvent::WidgetInventory {
                request: 91,
                query: 4,
                window: 9,
                reply: WidgetInventoryProviderReply::Unsupported,
            },
            DesktopEvent::DragStateChanged {
                drag: ActiveDrag {
                    id: DesktopDragId(9),
                    native_files: true,
                },
                active: true,
                dropped_window: None,
            },
            DesktopEvent::WindowMoveRequested {
                drag_id: None,
                move_origin: None,

                window: 9,
                button: 272,
                grab_offset: None,
            },
            DesktopEvent::WindowStateRequested {
                window: 9,
                request: WindowStateRequest::Minimize,
            },
            DesktopEvent::WindowArrived {
                window: 9,
                desktop_initiated: true,
            },
            DesktopEvent::WindowActivationRequested { window: 9 },
            DesktopEvent::WindowAttentionRequested { window: 9 },
            DesktopEvent::Clock {
                time: WallClockTime {
                    year: 2026,
                    month: 8,
                    day: 7,
                    hour: 15,
                    minute: 24,
                    second: 45,
                },
            },
            DesktopEvent::Frames {
                interval_micros: 1_000_000,
                displays: Vec::new(),
            },
            DesktopEvent::Wake {
                elapsed_micros: 16_000,
            },
            DesktopEvent::ApplicationLaunchFailed {
                application_id: "payload-42".to_owned(),
                launch_context: 42,
                reason: ApplicationLaunchFailureKind::StartFailed,
                detail: None,
            },
            DesktopEvent::LaunchWaitsForAnswer {
                application_id: "payload-42".to_owned(),
                launch_context: 42,
            },
            DesktopEvent::PersistentStateRead {
                state: Some(serde_json::json!({"payload": 42})),
                error: Some("payload-42".to_owned()),
            },
            DesktopEvent::ClipboardPreservationFailed {
                reason: ClipboardPreservationFailureKind::SourceUnreadable,
            },
            DesktopEvent::ClipboardHistoryChanged,
            DesktopEvent::BackgroundWorkChanged,
            DesktopEvent::ClipboardHistoryFailed {
                reason: ClipboardHistoryFailureKind::SaveFailed,
            },
        ];
        let names = events.iter().map(DesktopEvent::kind).collect::<Vec<_>>();
        let unique = names.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            unique.len(),
            names.len(),
            "every kind must be tellable apart"
        );
        for (event, name) in events.iter().zip(names) {
            assert!(!name.is_empty());
            let encoded = serde_json::to_string(event).expect("an event serializes");
            assert!(
                !name.contains(|character: char| character.is_ascii_digit()),
                "a kind must carry no payload, but {name} came from {encoded}"
            );
        }
        let drag = ActiveDrag {
            id: DesktopDragId(9),
            native_files: true,
        };
        let began = DesktopEvent::DragStateChanged {
            drag,
            active: true,
            dropped_window: None,
        };
        let ended = DesktopEvent::DragStateChanged {
            drag,
            active: false,
            dropped_window: None,
        };
        let dropped = DesktopEvent::DragStateChanged {
            drag,
            active: false,
            dropped_window: Some(12),
        };
        assert_eq!(began.kind(), ended.kind());
        assert_eq!(began.kind(), dropped.kind());
        for (event, active, expected_window) in [
            (began, true, None),
            (ended, false, None),
            (dropped, false, Some(12)),
        ] {
            let encoded = serde_json::to_value(&event).expect("drag state serializes");
            assert_eq!(encoded["active"], active);
            assert_eq!(
                encoded.get("dropped_window").is_some(),
                expected_window.is_some()
            );
            assert!(matches!(
                serde_json::from_value::<DesktopEvent>(encoded),
                Ok(DesktopEvent::DragStateChanged {
                    drag: actual,
                    active: state,
                    dropped_window,
                }) if actual == drag && state == active && dropped_window == expected_window
            ));
        }
    }
}
