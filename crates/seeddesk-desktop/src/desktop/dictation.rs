use super::*;

use seeddesk_core::desktop_protocol::{
    InputRoutingAction, KeyInputLease, KeyInputTarget, MAX_INSERTED_TEXT_BYTES,
};

// Local-only dictation via apps/dictation: it sees no keys, gets no IM/virtual-keyboard protocol or
// keyboard lease, and only starts or downloads once enabled in Settings.
// Words are accepted only from the watch-holding launch for the active shortcut-started session,
// sanitized, and typed via broker InsertText into the window focused at shortcut press.

pub(super) const DICTATION_APPLICATION_ID: &str = "dictation";
pub(super) const DICTATION_SERVICE: &str = "dictation";
pub(super) const DICTATION_SERVICE_VERSION: u32 = 1;
/// The H of Super+H, held to dictate, and of Super+Shift+H, pressed to start
/// and again to finish. Windows answers the same key with its voice typing.
pub(super) const DICTATION_EVDEV_CODE: u32 = 35;
pub(super) const DICTATION_HOLD_ID: &str = "dictation-hold";
pub(super) const DICTATION_TOGGLE_ID: &str = "dictation";
/// Clock ticks — seconds — before a helper that ended without being asked is
/// started again, so a helper that cannot start does not restart in a loop.
const RESTART_TICKS: u32 = 10;
/// The most text one session may type. Five minutes of fast speech is a few
/// thousand characters; anything larger is not something a person said.
pub(super) const MAX_DICTATED_TEXT_BYTES: usize = 16 * 1024;

/// The languages a person may dictate in: automatic recognition, and every
/// language SeedDesk's own interface offers, by the speech model's names.
pub(super) const DICTATION_LANGUAGES: [&str; 15] = [
    "auto", "en", "de", "fr", "es", "pt", "it", "nl", "pl", "ru", "uk", "tr", "zh", "ko", "ja",
];

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DictationModel {
    Fast,
    #[default]
    Balanced,
    Accurate,
}

impl DictationModel {
    pub(super) fn service_name(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Accurate => "accurate",
        }
    }

    pub(super) fn from_service_name(name: &str) -> Option<Self> {
        match name {
            "fast" => Some(Self::Fast),
            "balanced" => Some(Self::Balanced),
            "accurate" => Some(Self::Accurate),
            _ => None,
        }
    }
}

/// What the person chose on Settings' Dictation page. Kept with their other
/// durable choices; a desktop written before dictation existed leaves it out,
/// which is off.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields, default)]
pub(super) struct DictationChoice {
    pub(super) enabled: bool,
    pub(super) model: DictationModel,
    /// One of [`DICTATION_LANGUAGES`]; anything else reads as `auto`.
    pub(super) language: String,
}

impl Default for DictationChoice {
    fn default() -> Self {
        Self {
            enabled: false,
            model: DictationModel::default(),
            language: "auto".to_owned(),
        }
    }
}

impl DictationChoice {
    pub(super) fn language(&self) -> &str {
        if DICTATION_LANGUAGES.contains(&self.language.as_str()) {
            &self.language
        } else {
            "auto"
        }
    }
}

/// The helper's standing watch: the request the broker keeps its socket by,
/// and the launch that holds it. Only that launch's words are taken.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DictationWatch {
    pub(super) request: u64,
    pub(super) instance: DesktopApplicationInstance,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DictationModelProblem {
    Network,
    Disk,
    /// What arrived was not the model it should have been.
    Damaged,
    /// The model is there and could not be opened.
    Unreadable,
}

impl DictationModelProblem {
    fn service_name(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Disk => "disk",
            Self::Damaged => "damaged",
            Self::Unreadable => "unreadable",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DictationModelState {
    /// Nothing said yet: the helper is starting, or is reading the model.
    #[default]
    Unknown,
    Downloading {
        done: u64,
        total: u64,
    },
    Ready,
    Failed {
        problem: DictationModelProblem,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DictationPhase {
    /// The microphone is open. `hold` is the key whose letting go finishes,
    /// for the hold-to-talk shortcut; the toggle has none.
    Listening { hold: Option<u32> },
    /// The microphone is closed and the helper is turning what it heard
    /// into text.
    Writing,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DictationSession {
    pub(super) id: u64,
    pub(super) lease: KeyInputLease,
    pub(super) phase: DictationPhase,
    /// The recording reached the two-minute ceiling and finished on its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) limit_reached: bool,
}

/// What this desktop knows about dictation while it runs. Kept through a
/// successful generation reload, as the broker keeps the helper's socket.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields, default)]
pub(super) struct DictationState {
    pub(super) watch: Option<DictationWatch>,
    /// Clock ticks until the helper may be started again.
    pub(super) wait: u32,
    pub(super) model: DictationModelState,
    pub(super) session: Option<DictationSession>,
    /// The last session identity handed out, so a late answer to an earlier
    /// session can never be mistaken for the current one.
    pub(super) last_session: u64,
}

/// What the dictation overlay says. Listening and Writing stand for as long
/// as they are true; the rest are ordinary notices that count down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dictation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DictationNotice {
    Listening,
    Writing,
    /// Recording hit the two-minute ceiling and what was captured is being
    /// written.
    LimitWriting,
    Off,
    Starting,
    Downloading,
    NotReady,
    /// No program window holds the keyboard, so there is nowhere to type.
    NoField,
    Busy,
    NothingHeard,
    NoMicrophone,
    Failed,
    /// The person moved to another window while it was being written, so
    /// the text went onto the clipboard instead.
    Copied,
    /// Recording finished automatically at the two-minute ceiling.
    LimitReached,
    /// The helper stopped in the middle of a dictation.
    Stopped,
}

pub(super) fn dictation_notice_label(notice: DictationNotice) -> &'static str {
    match notice {
        DictationNotice::Listening => ui_static("Listening. Speak now"),
        DictationNotice::Writing => ui_static("Writing what you said"),
        DictationNotice::LimitWriting => ui_static("Two-minute limit reached. Writing now"),
        DictationNotice::Off => ui_static("Dictation is off. Turn it on in Settings"),
        DictationNotice::Starting => ui_static("Dictation is starting. Try again soon"),
        DictationNotice::Downloading => ui_static("The speech model is still downloading"),
        DictationNotice::NotReady => ui_static("The speech model is not ready. See Settings"),
        DictationNotice::NoField => ui_static("Click into a text field, then dictate"),
        DictationNotice::Busy => ui_static("Still writing what you said"),
        DictationNotice::NothingHeard => ui_static("Nothing was heard"),
        DictationNotice::NoMicrophone => ui_static("No microphone could be used"),
        DictationNotice::Failed => ui_static("What you said could not be written"),
        DictationNotice::Copied => ui_static("You moved away. The text was copied"),
        DictationNotice::LimitReached => ui_static("Dictation stopped at the two-minute limit"),
        DictationNotice::Stopped => ui_static("Dictation stopped unexpectedly"),
    }
}

pub(super) fn dictation_notice_name(notice: DictationNotice) -> &'static str {
    match notice {
        DictationNotice::Listening => "dictation_listening",
        DictationNotice::Writing => "dictation_writing",
        DictationNotice::LimitWriting => "dictation_limit_writing",
        DictationNotice::Off => "dictation_off",
        DictationNotice::Starting => "dictation_starting",
        DictationNotice::Downloading => "dictation_downloading",
        DictationNotice::NotReady => "dictation_not_ready",
        DictationNotice::NoField => "dictation_no_field",
        DictationNotice::Busy => "dictation_busy",
        DictationNotice::NothingHeard => "dictation_nothing_heard",
        DictationNotice::NoMicrophone => "dictation_no_microphone",
        DictationNotice::Failed => "dictation_failed",
        DictationNotice::Copied => "dictation_copied",
        DictationNotice::LimitReached => "dictation_limit_reached",
        DictationNotice::Stopped => "dictation_stopped",
    }
}

impl DictationNotice {
    pub(super) fn follows_session(self) -> bool {
        matches!(self, Self::Listening | Self::Writing | Self::LimitWriting)
    }
}

pub(super) fn dictation_choice(state: &DesktopState) -> DictationChoice {
    persistent_state(state).dictation.clone()
}

fn dictation_on(state: &DesktopState) -> bool {
    persistent_state(state).dictation.enabled
}

fn dictation_state(state: &DesktopState) -> DictationState {
    generation_state(state).dictation.clone()
}

fn update_dictation(state: &mut DesktopState, update: impl FnOnce(&mut DictationState)) {
    update_generation_state(state, |generation| update(&mut generation.dictation));
}

fn event(body: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&body).expect("a dictation event")
}

fn quit_message(remove: bool) -> Vec<u8> {
    event(serde_json::json!({ "event": "quit", "remove": remove }))
}

fn tell_helper(state: &DesktopState, body: serde_json::Value) -> DesktopAction {
    match generation_state(state).dictation.watch {
        Some(watch) => DesktopAction::SendDesktopServiceEvent {
            request: watch.request,
            body: event(body),
        },
        None => DesktopAction::None,
    }
}

/// Polled every clock tick (also counting down restart backoff); the helper registry entry belongs
/// to the repository app, and this desktop only starts it in the background when enabled and
/// disconnected.
pub(super) fn settle_dictation(state: &mut DesktopState) -> DesktopAction {
    // The microphone never stays open behind the lock screen. Locking ends
    // a dictation in the same answer; this covers a lock that arrived any
    // other way.
    let ended = if generation_state(state).locked() {
        cancel_dictation(state)
    } else {
        keep_dictation_overlay(state);
        DesktopAction::None
    };
    let dictation = dictation_state(state);
    if !dictation_on(state) || dictation.watch.is_some() {
        return ended;
    }
    if dictation.wait > 0 {
        update_dictation(state, |dictation| dictation.wait -= 1);
        return ended;
    }
    update_dictation(state, |dictation| dictation.wait = RESTART_TICKS);
    let mut action = launch_application(
        DICTATION_APPLICATION_ID,
        Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        LaunchSize::Program,
        BTreeMap::new(),
    );
    if let DesktopAction::LaunchApplication {
        activation_source, ..
    } = &mut action
    {
        *activation_source = LaunchActivationSource::Background;
    }
    desktop_actions([ended, action])
}

pub(super) fn reconcile_dictation(state: &mut DesktopState) -> DesktopAction {
    if dictation_on(state) {
        settle_dictation(state)
    } else {
        stop_dictation_helper(state, false)
    }
}

/// End any dictation and tell the helper to finish, removing the model when
/// `remove`. The helper's words are refused from here on.
fn stop_dictation_helper(state: &mut DesktopState, remove: bool) -> DesktopAction {
    let ended = end_session(state, None);
    let watch = dictation_state(state).watch;
    update_dictation(state, |dictation| {
        dictation.watch = None;
        dictation.model = DictationModelState::Unknown;
    });
    desktop_actions([
        ended,
        watch.map_or(DesktopAction::None, |watch| {
            DesktopAction::AnswerDesktopServiceRequest {
                request: watch.request,
                body: quit_message(remove),
            }
        }),
    ])
}

pub(super) fn dictation_subscription_restored(state: &DesktopState, request: u64) -> DesktopAction {
    let dictation = &generation_state(state).dictation;
    if dictation.watch.map(|watch| watch.request) != Some(request) || !dictation_on(state) {
        return DesktopAction::None;
    }
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: run_message(state),
    }
}

fn run_message(state: &DesktopState) -> Vec<u8> {
    event(serde_json::json!({
        "event": "run",
        "model": dictation_choice(state).model.service_name(),
    }))
}

pub(super) fn dictation_request_closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    if dictation_state(state).watch.map(|watch| watch.request) != Some(request) {
        return DesktopAction::None;
    }
    let active = dictation_state(state).session.is_some();
    update_dictation(state, |dictation| {
        dictation.watch = None;
        dictation.model = DictationModelState::Unknown;
        dictation.wait = RESTART_TICKS;
    });
    if active {
        let _ = end_session(state, Some(DictationNotice::Stopped));
    }
    DesktopAction::None
}

fn end_session(state: &mut DesktopState, notice: Option<DictationNotice>) -> DesktopAction {
    let Some(session) = dictation_state(state).session else {
        return DesktopAction::None;
    };
    let cancel = tell_helper(
        state,
        serde_json::json!({ "event": "cancel", "session": session.id }),
    );
    update_dictation(state, |dictation| dictation.session = None);
    match notice {
        Some(notice) => show_feedback(state, FeedbackKind::Dictation(notice)),
        None => clear_dictation_overlay(state),
    }
    cancel
}

/// Close the microphone and forget the dictation under way. Locking calls
/// this in the same answer that raises the curtain.
pub(super) fn cancel_dictation(state: &mut DesktopState) -> DesktopAction {
    end_session(state, None)
}

fn clear_dictation_overlay(state: &mut DesktopState) {
    let standing = generation_state(state)
        .feedback
        .as_ref()
        .is_some_and(|notice| {
            matches!(&notice.kind, FeedbackKind::Dictation(notice) if notice.follows_session())
        });
    if standing {
        update_generation_state(state, |generation| generation.feedback = None);
    }
}

/// While a dictation is under way its overlay stands, even after another
/// key's notice took its place for a moment: an open microphone is always
/// shown.
pub(super) fn keep_dictation_overlay(state: &mut DesktopState) {
    let Some(session) = generation_state(state).dictation.session else {
        return;
    };
    let wanted = match session.phase {
        DictationPhase::Listening { .. } => DictationNotice::Listening,
        DictationPhase::Writing if session.limit_reached => DictationNotice::LimitWriting,
        DictationPhase::Writing => DictationNotice::Writing,
    };
    let shown = generation_state(state)
        .feedback
        .as_ref()
        .is_some_and(|notice| notice.kind == FeedbackKind::Dictation(wanted));
    if !shown {
        show_feedback(state, FeedbackKind::Dictation(wanted));
    }
}

/// A dictation shortcut was pressed: Super+H held (`hold` names its key) or
/// Super+Shift+H, which starts a dictation and finishes it again.
pub(super) fn dictation_shortcut(state: &mut DesktopState, hold: Option<u32>) -> DesktopAction {
    match dictation_state(state).session.map(|session| session.phase) {
        Some(DictationPhase::Listening { .. }) => {
            // A second press of either shortcut finishes what the first began.
            finish_listening(state)
        }
        Some(DictationPhase::Writing) => {
            show_feedback(state, FeedbackKind::Dictation(DictationNotice::Busy));
            DesktopAction::None
        }
        None => start_dictation(state, hold),
    }
}

fn start_dictation(state: &mut DesktopState, hold: Option<u32>) -> DesktopAction {
    let refusal = if !dictation_on(state) {
        Some(DictationNotice::Off)
    } else if dictation_state(state).watch.is_none() {
        Some(DictationNotice::Starting)
    } else {
        match dictation_state(state).model {
            DictationModelState::Ready => None,
            DictationModelState::Downloading { .. } | DictationModelState::Unknown => {
                Some(DictationNotice::Downloading)
            }
            DictationModelState::Failed { .. } => Some(DictationNotice::NotReady),
        }
    };
    if let Some(refusal) = refusal {
        show_feedback(state, FeedbackKind::Dictation(refusal));
        return DesktopAction::None;
    }
    let lease = match state.input_routing.keyboard_target {
        Some(lease) if matches!(lease.target, KeyInputTarget::Window { .. }) => lease,
        _ => {
            show_feedback(state, FeedbackKind::Dictation(DictationNotice::NoField));
            return DesktopAction::None;
        }
    };
    let id = dictation_state(state).last_session + 1;
    update_dictation(state, |dictation| {
        dictation.last_session = id;
        dictation.session = Some(DictationSession {
            id,
            lease,
            phase: DictationPhase::Listening { hold },
            limit_reached: false,
        });
    });
    show_feedback(state, FeedbackKind::Dictation(DictationNotice::Listening));
    tell_helper(
        state,
        serde_json::json!({
            "event": "listen",
            "session": id,
            "language": dictation_choice(state).language(),
        }),
    )
}

fn finish_listening(state: &mut DesktopState) -> DesktopAction {
    let Some(session) = dictation_state(state).session else {
        return DesktopAction::None;
    };
    if !matches!(session.phase, DictationPhase::Listening { .. }) {
        return DesktopAction::None;
    }
    update_dictation(state, |dictation| {
        if let Some(session) = &mut dictation.session {
            session.phase = DictationPhase::Writing;
        }
    });
    show_feedback(state, FeedbackKind::Dictation(DictationNotice::Writing));
    tell_helper(
        state,
        serde_json::json!({ "event": "stop", "session": session.id }),
    )
}

pub(super) fn dictation_key_released(state: &mut DesktopState, code: u32) -> Option<DesktopAction> {
    let session = dictation_state(state).session?;
    (session.phase == DictationPhase::Listening { hold: Some(code) })
        .then(|| finish_listening(state))
}

/// Sanitizes helper text before typing: converts newlines/tabs to spaces, drops other control
/// chars, collapses space runs, and trims ends so the helper can never inject Return, Backspace, or
/// Escape.
pub(super) fn dictated_text(text: &str) -> String {
    let mut typed = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            space = !typed.is_empty();
            continue;
        }
        if character.is_control() {
            continue;
        }
        if space {
            typed.push(' ');
            space = false;
        }
        typed.push(character);
    }
    typed
}

/// Split `text` into insertions the broker accepts, each at most
/// [`MAX_INSERTED_TEXT_BYTES`] and cut between characters.
fn insertions(text: &str, target: KeyInputLease) -> Vec<DesktopAction> {
    let mut actions = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(MAX_INSERTED_TEXT_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, after) = rest.split_at(end);
        actions.push(DesktopAction::InputRouting {
            input: InputRoutingAction::InsertText {
                text: piece.to_owned(),
                target,
            },
        });
        rest = after;
    }
    actions
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum SettingsCall {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        enabled: bool,
        model: String,
        language: String,
    },
    Retry {
        service: String,
        version: u32,
    },
    /// Turn dictation off and delete the downloaded model.
    Remove {
        service: String,
        version: u32,
    },
}

impl SettingsCall {
    fn addressed(&self) -> bool {
        let (Self::Query { service, version }
        | Self::Set {
            service, version, ..
        }
        | Self::Retry { service, version }
        | Self::Remove { service, version }) = self;
        service == DICTATION_SERVICE && *version == DICTATION_SERVICE_VERSION
    }
}

fn refused(request: u64, reason: &str) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: event(serde_json::json!({
            "result": "refused",
            "version": DICTATION_SERVICE_VERSION,
            "reason": reason,
        })),
    }
}

fn settings_reply(state: &DesktopState) -> serde_json::Value {
    let choice = dictation_choice(state);
    let dictation = dictation_state(state);
    let download = if !choice.enabled {
        serde_json::json!({ "state": "off" })
    } else if dictation.watch.is_none() {
        serde_json::json!({ "state": "starting" })
    } else {
        match dictation.model {
            DictationModelState::Unknown => serde_json::json!({ "state": "starting" }),
            DictationModelState::Downloading { done, total } => {
                serde_json::json!({ "state": "downloading", "done": done, "total": total })
            }
            DictationModelState::Ready => serde_json::json!({ "state": "ready" }),
            DictationModelState::Failed { problem } => {
                serde_json::json!({ "state": "failed", "problem": problem.service_name() })
            }
        }
    };
    serde_json::json!({
        "result": "dictation",
        "version": DICTATION_SERVICE_VERSION,
        "enabled": choice.enabled,
        "model": choice.model.service_name(),
        "language": choice.language(),
        "download": download,
        "hold": desktop_binding_display(state, DICTATION_HOLD_ID),
        "toggle": desktop_binding_display(state, DICTATION_TOGGLE_ID),
    })
}

pub(super) fn handle_dictation_settings(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Some(call) = decode_service_call::<SettingsCall>(body, descriptor, SettingsCall::addressed)
    else {
        return refused(request, "The dictation request was refused.");
    };
    let effect = match call {
        SettingsCall::Query { .. } => DesktopAction::None,
        SettingsCall::Set {
            enabled,
            model,
            language,
            ..
        } => {
            let Some(model) = DictationModel::from_service_name(&model) else {
                return refused(request, "That speech model is not offered.");
            };
            if !DICTATION_LANGUAGES.contains(&language.as_str()) {
                return refused(request, "That language is not offered for dictation.");
            }
            let before = dictation_choice(state);
            update_persistent_state(state, |persistent| {
                persistent.dictation = DictationChoice {
                    enabled,
                    model,
                    language,
                };
            });
            if !enabled {
                stop_dictation_helper(state, false)
            } else if !before.enabled {
                update_dictation(state, |dictation| dictation.wait = 0);
                settle_dictation(state)
            } else if before.model != model {
                // A different model is a different download; until the
                // helper says otherwise it is not ready.
                let ended = end_session(state, None);
                update_dictation(state, |dictation| {
                    dictation.model = DictationModelState::Unknown;
                });
                desktop_actions([
                    ended,
                    tell_helper(
                        state,
                        serde_json::json!({ "event": "model", "model": model.service_name() }),
                    ),
                ])
            } else {
                DesktopAction::None
            }
        }
        SettingsCall::Retry { .. } => {
            if !dictation_on(state) {
                DesktopAction::None
            } else if dictation_state(state).watch.is_some() {
                update_dictation(state, |dictation| {
                    dictation.model = DictationModelState::Unknown;
                });
                tell_helper(
                    state,
                    serde_json::json!({
                        "event": "model",
                        "model": dictation_choice(state).model.service_name(),
                    }),
                )
            } else {
                update_dictation(state, |dictation| dictation.wait = 0);
                settle_dictation(state)
            }
        }
        SettingsCall::Remove { .. } => {
            if dictation_state(state).watch.is_none() {
                return refused(
                    request,
                    "Dictation is starting. Remove the speech model again in a moment.",
                );
            }
            update_persistent_state(state, |persistent| persistent.dictation.enabled = false);
            stop_dictation_helper(state, true)
        }
    };
    desktop_actions([
        effect,
        DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: event(settings_reply(state)),
        },
    ])
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum HelperCall {
    Watch {
        service: String,
        version: u32,
    },
    Model {
        service: String,
        version: u32,
        model: DictationModelState,
    },
    /// Recording reached the two-minute ceiling and stopped on its own while
    /// what was captured is being written.
    LimitReached {
        service: String,
        version: u32,
        session: u64,
    },
    Heard {
        service: String,
        version: u32,
        session: u64,
        text: String,
    },
    Failed {
        service: String,
        version: u32,
        session: u64,
        problem: HelperProblem,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum HelperProblem {
    Microphone,
    Recognition,
}

impl HelperCall {
    fn addressed(&self) -> bool {
        let (Self::Watch { service, version }
        | Self::Model {
            service, version, ..
        }
        | Self::LimitReached {
            service, version, ..
        }
        | Self::Heard {
            service, version, ..
        }
        | Self::Failed {
            service, version, ..
        }) = self;
        service == DICTATION_SERVICE && *version == DICTATION_SERVICE_VERSION
    }
}

fn answered(request: u64, result: &str) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: event(serde_json::json!({
            "result": result,
            "version": DICTATION_SERVICE_VERSION,
        })),
    }
}

/// Answer the dictation helper. The broker has already said which launch
/// this is; only the one holding the watch is listened to, and only while
/// the person has dictation on.
pub(super) fn handle_dictation_helper(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Some(call) = decode_service_call::<HelperCall>(body, descriptor, HelperCall::addressed)
    else {
        return refused(request, "The dictation request was refused.");
    };
    if let HelperCall::Watch { .. } = call {
        if !dictation_on(state) {
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: quit_message(false),
            };
        }
        let replaced = dictation_state(state).watch;
        let ended = if replaced.is_some() {
            end_session(state, Some(DictationNotice::Stopped))
        } else {
            DesktopAction::None
        };
        update_dictation(state, |dictation| {
            dictation.watch = Some(DictationWatch { request, instance });
            dictation.model = DictationModelState::Unknown;
        });
        return desktop_actions([
            ended,
            // A second helper's watch replaces the first, which finishes.
            replaced
                .filter(|old| old.request != request)
                .map_or(DesktopAction::None, |old| {
                    DesktopAction::AnswerDesktopServiceRequest {
                        request: old.request,
                        body: quit_message(false),
                    }
                }),
            DesktopAction::EstablishDesktopServiceSubscription {
                request,
                body: run_message(state),
            },
        ]);
    }
    let current = dictation_state(state)
        .watch
        .is_some_and(|watch| watch.instance == instance);
    if !dictation_on(state) || !current {
        return refused(request, "Dictation is not running.");
    }
    match call {
        HelperCall::Watch { .. } => unreachable!("answered above"),
        HelperCall::Model { model, .. } => {
            let valid = match model {
                DictationModelState::Downloading { done, total } => done <= total,
                _ => true,
            };
            if !valid {
                return refused(request, "The download state was not understood.");
            }
            update_dictation(state, |dictation| dictation.model = model);
            answered(request, "noted")
        }
        HelperCall::LimitReached { session, .. } => {
            if dictation_state(state)
                .session
                .is_none_or(|current| current.id != session)
            {
                return refused(request, "Nobody is dictating now.");
            }
            if generation_state(state).locked() {
                let ended = cancel_dictation(state);
                return desktop_actions([ended, refused(request, "The screen is locked.")]);
            }
            update_dictation(state, |dictation| {
                if let Some(current) = &mut dictation.session {
                    current.phase = DictationPhase::Writing;
                    current.limit_reached = true;
                }
            });
            show_feedback(
                state,
                FeedbackKind::Dictation(DictationNotice::LimitWriting),
            );
            answered(request, "noted")
        }
        HelperCall::Heard { session, text, .. } => {
            let Some(current) = dictation_state(state)
                .session
                .filter(|current| current.id == session)
            else {
                return refused(request, "Nobody is dictating now.");
            };
            if text.len() > MAX_DICTATED_TEXT_BYTES {
                let ended = end_session(state, Some(DictationNotice::Failed));
                return desktop_actions([ended, refused(request, "The text is too long.")]);
            }
            let typed = dictated_text(&text);
            update_dictation(state, |dictation| dictation.session = None);
            if generation_state(state).locked() {
                clear_dictation_overlay(state);
                return refused(request, "The screen is locked.");
            }
            if typed.is_empty() {
                show_feedback(
                    state,
                    FeedbackKind::Dictation(if current.limit_reached {
                        DictationNotice::LimitReached
                    } else {
                        DictationNotice::NothingHeard
                    }),
                );
                return answered(request, "empty");
            }
            if state.input_routing.keyboard_target == Some(current.lease) {
                if current.limit_reached {
                    show_feedback(
                        state,
                        FeedbackKind::Dictation(DictationNotice::LimitReached),
                    );
                } else {
                    clear_dictation_overlay(state);
                }
                let mut actions = insertions(&typed, current.lease);
                actions.push(answered(request, "typed"));
                desktop_actions(actions)
            } else {
                // What the person said is never typed into a window they
                // did not dictate into; it waits on the clipboard instead.
                show_feedback(state, FeedbackKind::Dictation(DictationNotice::Copied));
                desktop_actions([copy_text_action(typed), answered(request, "copied")])
            }
        }
        HelperCall::Failed {
            session, problem, ..
        } => {
            if dictation_state(state)
                .session
                .is_none_or(|current| current.id != session)
            {
                return refused(request, "Nobody is dictating now.");
            }
            update_dictation(state, |dictation| dictation.session = None);
            show_feedback(
                state,
                FeedbackKind::Dictation(match problem {
                    HelperProblem::Microphone => DictationNotice::NoMicrophone,
                    HelperProblem::Recognition => DictationNotice::Failed,
                }),
            );
            answered(request, "noted")
        }
    }
}

/// The generation state's dictation facts are consistent: a session needs
/// a program window's lease, and the session counter never runs backwards.
pub(super) fn validate_dictation(generation: &GenerationState) -> Result<()> {
    let dictation = &generation.dictation;
    if let Some(session) = dictation.session {
        anyhow::ensure!(
            session.id != 0 && session.id <= dictation.last_session,
            "a dictation session has an identity that was never handed out"
        );
        anyhow::ensure!(
            !session.limit_reached || session.phase == DictationPhase::Writing,
            "a dictation session at the two-minute limit must already be writing"
        );
        anyhow::ensure!(
            matches!(session.lease.target, KeyInputTarget::Window { .. }),
            "a dictation types only into a program's window"
        );
        session.lease.validate()?;
    }
    anyhow::ensure!(
        dictation.wait <= RESTART_TICKS,
        "the dictation helper's restart pause is out of range"
    );
    if let DictationModelState::Downloading { done, total } = dictation.model {
        anyhow::ensure!(done <= total, "a download cannot be past its end");
    }
    Ok(())
}
