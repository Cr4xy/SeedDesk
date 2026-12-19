//! Claims 3/4-finger swipes via DesktopState::claimed_swipe_fingers while leaving 2-finger swipes
//! to apps; locks direction after initial travel.
//! Desktop switches follow fingers (disabled under Reduce motion until lift), window switcher stays
//! open while walked, and other actions run on lift or flick.

use super::*;
use seeddesk_core::desktop_protocol::{InputTime, TouchpadSwipeStage};
use std::collections::VecDeque;

/// How far the fingers travel before a swipe decides which way it goes, in
/// the touchpad's pointer units.
const DECIDE_DISTANCE: f64 = 16.0;
/// How far the fingers travel, the way the swipe goes, for an action that
/// runs when they lift.
const ACT_DISTANCE: f64 = 60.0;
/// How far the fingers travel to carry a desktop switch all the way. A long
/// stroke across a laptop's touchpad.
const SWITCH_DISTANCE: f64 = 400.0;
/// How far the fingers travel sideways to walk the window switcher one
/// window on.
const SWITCHER_STEP: f64 = 70.0;
/// How fast fingers lifting count as a flick that finishes what they began,
/// however little of it they did, in pointer units a second.
const FLICK_SPEED: f64 = 500.0;
/// How far back the speed of the fingers is measured when they lift.
const FLICK_WINDOW_MICROS: u64 = 80_000;

/// The window switcher: a swipe's own choice rather than a catalogued
/// action, because only a swipe can hold it open while it is walked.
pub(super) const WINDOW_SWITCHER_ACTION: &str = "@window-switcher";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Swipe {
    pub(super) fingers: u32,
    pub(super) direction: ArrowDirection,
}

/// Every swipe Settings offers, in the order it lists them.
pub(super) const SWIPES: [Swipe; 8] = {
    use ArrowDirection::*;
    [
        Swipe {
            fingers: 3,
            direction: Left,
        },
        Swipe {
            fingers: 3,
            direction: Right,
        },
        Swipe {
            fingers: 3,
            direction: Up,
        },
        Swipe {
            fingers: 3,
            direction: Down,
        },
        Swipe {
            fingers: 4,
            direction: Left,
        },
        Swipe {
            fingers: 4,
            direction: Right,
        },
        Swipe {
            fingers: 4,
            direction: Up,
        },
        Swipe {
            fingers: 4,
            direction: Down,
        },
    ]
};

impl Swipe {
    pub(super) fn id(self) -> &'static str {
        use ArrowDirection::*;
        match (self.fingers, self.direction) {
            (3, Left) => "three-left",
            (3, Right) => "three-right",
            (3, Up) => "three-up",
            (3, Down) => "three-down",
            (4, Left) => "four-left",
            (4, Right) => "four-right",
            (4, Up) => "four-up",
            _ => "four-down",
        }
    }

    pub(super) fn from_id(id: &str) -> Option<Self> {
        SWIPES.into_iter().find(|swipe| swipe.id() == id)
    }

    pub(super) fn name(self) -> &'static str {
        use ArrowDirection::*;
        match (self.fingers, self.direction) {
            (3, Left) => "Swipe left with three fingers",
            (3, Right) => "Swipe right with three fingers",
            (3, Up) => "Swipe up with three fingers",
            (3, Down) => "Swipe down with three fingers",
            (4, Left) => "Swipe left with four fingers",
            (4, Right) => "Swipe right with four fingers",
            (4, Up) => "Swipe up with four fingers",
            _ => "Swipe down with four fingers",
        }
    }

    /// What the swipe does until the person chooses otherwise. The content
    /// follows the fingers: swiping left brings in what stands to the
    /// right, the next desktop.
    pub(super) fn default_action(self) -> &'static str {
        use ArrowDirection::*;
        match (self.fingers, self.direction) {
            (3, Left) => "next-desktop",
            (3, Right) => "previous-desktop",
            (3, Up) => WINDOW_SWITCHER_ACTION,
            (3, Down) => "start-menu",
            (4, Left) => "take-to-next-desktop",
            (4, Right) => "take-to-previous-desktop",
            (4, Up) => "maximize",
            _ => "minimize",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TouchpadGesturePreferences {
    pub(super) enabled: bool,
    /// Chosen actions by swipe identity; an empty action is nothing. A
    /// swipe left out does what it does by default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) actions: BTreeMap<String, String>,
}

impl Default for TouchpadGesturePreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            actions: BTreeMap::new(),
        }
    }
}

impl TouchpadGesturePreferences {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(super) fn action(&self, swipe: Swipe) -> &str {
        self.actions
            .get(swipe.id())
            .map_or(swipe.default_action(), String::as_str)
    }
}

/// The swipe under way, from its first finger movement to its lifting.
/// Nothing of it outlives the generation following it.
#[derive(Clone, Debug)]
struct Following {
    fingers: u32,
    travel: (f64, f64),
    /// Recent movements, for the speed the fingers lift at.
    recent: VecDeque<(u64, f64, f64)>,
    stage: Stage,
}

#[derive(Clone, Debug)]
enum Stage {
    Undecided,
    /// It works nothing: a curtain or a modal prompt stood over the desktop
    /// when it began, or its way does nothing.
    Ignored,
    Switching {
        direction: ArrowDirection,
        target: usize,
    },
    /// It holds the window switcher open; `carried` is the sideways travel
    /// not yet spent walking it.
    Switcher {
        carried: f64,
    },
    OnLift {
        direction: ArrowDirection,
        action: String,
    },
}

thread_local! {
    static SWIPE: RefCell<Option<Following>> = const { RefCell::new(None) };
}

pub(super) fn touchpad_gesture_preferences(state: &DesktopState) -> TouchpadGesturePreferences {
    persistent_state(state).touchpad_gestures.clone()
}

/// Claims the finger counts any swipe is given to, every answer: none at all
/// while the person turned swipes off, so that programs have them.
pub(super) fn settle_touchpad_gestures(state: &mut DesktopState) {
    let preferences = touchpad_gesture_preferences(state);
    let mut claimed = Vec::new();
    if preferences.enabled {
        for swipe in SWIPES {
            if !preferences.action(swipe).is_empty() && !claimed.contains(&swipe.fingers) {
                claimed.push(swipe.fingers);
            }
        }
    }
    if state.claimed_swipe_fingers != claimed {
        state.claimed_swipe_fingers = claimed;
    }
}

pub(super) fn touchpad_swipe(
    state: &mut DesktopState,
    stage: TouchpadSwipeStage,
    time: InputTime,
) -> DesktopAction {
    match stage {
        TouchpadSwipeStage::Begin { fingers } => {
            // A swipe never lifted, because its generation went before it
            // did, ends here as given up.
            give_up(state);
            let free = InteractionRoute::of(state).pointer() == InteractionOwner::Shell
                && !generation_state(state).locked();
            SWIPE.with(|swipe| {
                *swipe.borrow_mut() = Some(Following {
                    fingers,
                    travel: (0.0, 0.0),
                    recent: VecDeque::new(),
                    stage: if free {
                        Stage::Undecided
                    } else {
                        Stage::Ignored
                    },
                });
            });
            DesktopAction::None
        }
        TouchpadSwipeStage::Update { dx, dy } => {
            if !dx.is_finite() || !dy.is_finite() {
                return DesktopAction::None;
            }
            moved(state, dx, dy, time.micros);
            DesktopAction::None
        }
        TouchpadSwipeStage::End { cancelled } => {
            let Some(following) = SWIPE.with(|swipe| swipe.borrow_mut().take()) else {
                return DesktopAction::None;
            };
            lifted(state, following, cancelled, time.micros)
        }
    }
}

/// Gives up a swipe the desktop can no longer follow: what it holds runs
/// back, and nothing it would have done when lifted happens.
pub(super) fn give_up(state: &mut DesktopState) {
    if let Some(following) = SWIPE.with(|swipe| swipe.borrow_mut().take()) {
        let _ = lifted(state, following, true, 0);
    }
}

fn moved(state: &mut DesktopState, dx: f64, dy: f64, micros: u64) {
    let Some(mut following) = SWIPE.with(|swipe| swipe.borrow_mut().take()) else {
        return;
    };
    following.travel.0 += dx;
    following.travel.1 += dy;
    following.recent.push_back((micros, dx, dy));
    while following
        .recent
        .front()
        .is_some_and(|(at, _, _)| micros.saturating_sub(*at) > FLICK_WINDOW_MICROS)
    {
        following.recent.pop_front();
    }
    // A curtain or a prompt coming up over a swipe takes it from the
    // desktop: what it holds runs back, and it does nothing more.
    if !matches!(following.stage, Stage::Ignored)
        && (InteractionRoute::of(state).pointer() != InteractionOwner::Shell
            || generation_state(state).locked())
    {
        let _ = lifted(state, following.clone(), true, 0);
        following.stage = Stage::Ignored;
    }
    if matches!(following.stage, Stage::Undecided)
        && following.travel.0.hypot(following.travel.1) >= DECIDE_DISTANCE
    {
        following.stage = decide(state, following.fingers, following.travel);
    }
    match &mut following.stage {
        Stage::Switching { direction, target } => {
            let progress = (along(*direction, following.travel) / SWITCH_DISTANCE) as f32;
            let from = current_desktop(state);
            window_bend::follow_desktop_switch(
                from,
                *target,
                &windows_leaving_with_switch(state),
                &windows_arriving_with_switch(state, *target),
                progress,
            );
        }
        Stage::Switcher { carried } => {
            *carried += dx;
            if switcher_state(state).is_none() {
                following.stage = Stage::Ignored;
            } else {
                while carried.abs() >= SWITCHER_STEP {
                    let backward = carried.is_sign_negative();
                    step_switcher(state, backward);
                    *carried -= SWITCHER_STEP.copysign(*carried);
                }
            }
        }
        _ => {}
    }
    SWIPE.with(|swipe| *swipe.borrow_mut() = Some(following));
}

fn decide(state: &mut DesktopState, fingers: u32, travel: (f64, f64)) -> Stage {
    let direction = if travel.0.abs() >= travel.1.abs() {
        if travel.0 < 0.0 {
            ArrowDirection::Left
        } else {
            ArrowDirection::Right
        }
    } else if travel.1 < 0.0 {
        ArrowDirection::Up
    } else {
        ArrowDirection::Down
    };
    let preferences = touchpad_gesture_preferences(state);
    let action = preferences.action(Swipe { fingers, direction }).to_owned();
    if action.is_empty() {
        return Stage::Ignored;
    }
    if action == WINDOW_SWITCHER_ACTION {
        open_switcher(state, false);
        return if switcher_state(state).is_some() {
            Stage::Switcher { carried: 0.0 }
        } else {
            Stage::Ignored
        };
    }
    let sideways = matches!(direction, ArrowDirection::Left | ArrowDirection::Right);
    let step = catalogue_action(state, &action).and_then(|catalogued| match catalogued.command {
        DesktopCommand::StepDesktop { forward } => Some(forward),
        _ => None,
    });
    if let (true, Some(forward)) = (sideways, step) {
        if window_bend::desktop_switch_can_follow() {
            if let Some(target) = neighbouring_desktop(state, current_desktop(state), forward) {
                return Stage::Switching { direction, target };
            }
            return Stage::Ignored;
        }
    }
    Stage::OnLift { direction, action }
}

fn along(direction: ArrowDirection, travel: (f64, f64)) -> f64 {
    match direction {
        ArrowDirection::Left => -travel.0,
        ArrowDirection::Right => travel.0,
        ArrowDirection::Up => -travel.1,
        ArrowDirection::Down => travel.1,
    }
}

fn lifting_speed(following: &Following, direction: ArrowDirection, micros: u64) -> f64 {
    let Some((first, _, _)) = following.recent.front() else {
        return 0.0;
    };
    let span = micros.saturating_sub(*first).max(10_000);
    let (dx, dy) = following
        .recent
        .iter()
        .fold((0.0, 0.0), |(x, y), (_, dx, dy)| (x + dx, y + dy));
    along(direction, (dx, dy)) * 1_000_000.0 / span as f64
}

fn lifted(
    state: &mut DesktopState,
    following: Following,
    cancelled: bool,
    micros: u64,
) -> DesktopAction {
    match &following.stage {
        Stage::Undecided | Stage::Ignored => DesktopAction::None,
        Stage::Switching { direction, target } => {
            let progress = along(*direction, following.travel) / SWITCH_DISTANCE;
            let speed = lifting_speed(&following, *direction, micros);
            let commit = !cancelled
                && progress > 0.0
                && (speed >= FLICK_SPEED || (progress >= 0.5 && speed > -FLICK_SPEED));
            if commit {
                enter_virtual_desktop(state, *target);
            }
            window_bend::release_desktop_switch(motion_clock(), commit, None);
            DesktopAction::None
        }
        Stage::Switcher { .. } => {
            close_switcher(
                state,
                if cancelled {
                    SwitcherEnd::Cancel
                } else {
                    SwitcherEnd::Switch
                },
            );
            DesktopAction::None
        }
        Stage::OnLift { direction, action } => {
            let far = along(*direction, following.travel) >= ACT_DISTANCE
                || lifting_speed(&following, *direction, micros) >= FLICK_SPEED;
            if cancelled || !far {
                return DesktopAction::None;
            }
            catalogue_action(state, action).map_or(DesktopAction::None, |catalogued| {
                run_desktop_command(state, catalogued.command, None)
            })
        }
    }
}

pub(super) const TOUCHPAD_GESTURES_SERVICE: &str = "touchpad_gestures";
pub(super) const TOUCHPAD_GESTURES_SERVICE_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum TouchpadGesturesRequest {
    Query {
        service: String,
        version: u32,
    },
    Enable {
        service: String,
        version: u32,
        enabled: bool,
    },
    /// `swipe` does `action` from now on: a catalogued action's identity,
    /// the window switcher, or empty for nothing. No action puts back what
    /// the swipe does by default.
    Choose {
        service: String,
        version: u32,
        swipe: String,
        #[serde(default)]
        action: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SwipeRow {
    pub(super) swipe: String,
    pub(super) name: String,
    pub(super) action: String,
    pub(super) action_name: String,
    pub(super) default: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SwipeChoice {
    pub(super) action: String,
    pub(super) name: String,
    pub(super) place: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum TouchpadGesturesReply {
    TouchpadGestures {
        version: u32,
        enabled: bool,
        swipes: Vec<SwipeRow>,
        /// Everything a swipe can be given, nothing first.
        choices: Vec<SwipeChoice>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn touchpad_gestures_reply(request: u64, reply: &TouchpadGesturesReply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(reply).expect("serialize the bounded touchpad gestures reply"),
    }
}

fn touchpad_gestures_unavailable(request: u64, reason: &str) -> DesktopAction {
    touchpad_gestures_reply(
        request,
        &TouchpadGesturesReply::Unavailable {
            version: TOUCHPAD_GESTURES_SERVICE_VERSION,
            reason: ui_text(reason),
        },
    )
}

fn swipe_choices(state: &DesktopState) -> Vec<SwipeChoice> {
    let mut choices = vec![
        SwipeChoice {
            action: String::new(),
            name: ui_static("Nothing").to_owned(),
            place: String::new(),
        },
        SwipeChoice {
            action: WINDOW_SWITCHER_ACTION.to_owned(),
            name: ui_static("Walk the window switcher").to_owned(),
            place: ui_static("Window").to_owned(),
        },
    ];
    choices.extend(catalogue(state).into_iter().map(|action| SwipeChoice {
        action: action.id,
        name: action.name,
        place: action.place,
    }));
    choices
}

fn touchpad_gestures_standing(state: &DesktopState) -> TouchpadGesturesReply {
    let preferences = touchpad_gesture_preferences(state);
    let choices = swipe_choices(state);
    let swipes = SWIPES
        .into_iter()
        .map(|swipe| {
            let action = preferences.action(swipe).to_owned();
            let action_name = choices
                .iter()
                .find(|choice| choice.action == action)
                .map_or_else(
                    || ui_static("An action this desktop no longer has").to_owned(),
                    |choice| choice.name.clone(),
                );
            SwipeRow {
                swipe: swipe.id().to_owned(),
                name: ui_static(swipe.name()).to_owned(),
                default: action == swipe.default_action(),
                action,
                action_name,
            }
        })
        .collect();
    TouchpadGesturesReply::TouchpadGestures {
        version: TOUCHPAD_GESTURES_SERVICE_VERSION,
        enabled: preferences.enabled,
        swipes,
        choices,
    }
}

/// Answer the Touchpad gestures page, and carry out what it asked for. Only
/// an authenticated Settings launch is routed here; a choice takes effect
/// with the answer, whose settling claims the finger counts it now needs.
pub(super) fn handle_touchpad_gestures_service_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<TouchpadGesturesRequest>(body) else {
        return touchpad_gestures_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (service, version) = match &call {
        TouchpadGesturesRequest::Query { service, version }
        | TouchpadGesturesRequest::Enable {
            service, version, ..
        }
        | TouchpadGesturesRequest::Choose {
            service, version, ..
        } => (service.as_str(), *version),
    };
    if descriptor
        || service != TOUCHPAD_GESTURES_SERVICE
        || version != TOUCHPAD_GESTURES_SERVICE_VERSION
    {
        return touchpad_gestures_unavailable(
            request,
            "Settings and this desktop do not agree about touchpad gestures. Close and \
             reopen Settings, then try again.",
        );
    }
    match call {
        TouchpadGesturesRequest::Query { .. } => {}
        TouchpadGesturesRequest::Enable { enabled, .. } => {
            if !enabled {
                give_up(state);
            }
            update_persistent_state(state, |persistent| {
                persistent.touchpad_gestures.enabled = enabled;
            });
        }
        TouchpadGesturesRequest::Choose { swipe, action, .. } => {
            let Some(swipe) = Swipe::from_id(&swipe) else {
                return touchpad_gestures_unavailable(
                    request,
                    "This desktop does not know that swipe. Close and reopen Settings, then \
                     try again.",
                );
            };
            if let Some(action) = &action {
                if !action.is_empty()
                    && action != WINDOW_SWITCHER_ACTION
                    && catalogue_action(state, action).is_none()
                {
                    return touchpad_gestures_unavailable(
                        request,
                        "That action is not available any more. Choose another one.",
                    );
                }
            }
            update_persistent_state(state, |persistent| {
                let actions = &mut persistent.touchpad_gestures.actions;
                match action.filter(|action| action != swipe.default_action()) {
                    Some(action) => {
                        actions.insert(swipe.id().to_owned(), action);
                    }
                    None => {
                        actions.remove(swipe.id());
                    }
                }
            });
        }
    }
    settle_touchpad_gestures(state);
    touchpad_gestures_reply(request, &touchpad_gestures_standing(state))
}
