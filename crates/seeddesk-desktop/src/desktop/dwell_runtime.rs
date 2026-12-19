//! Adapt actual hover facts and broker admission to the generation's dwell
//! reducer. Only settings migrate; targets, elapsed rest and holds do not.
use super::dwell_policy::{DwellEffect, DwellObservation, DwellPolicy, DwellTarget};
use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopPointerAssistance, PointerAssistRequest, PointerOperation,
};
use seeddesk_ui::accessibility::{
    dwell::{DwellAction, DwellControl, DwellSettings, DwellStatus},
    pointer::{
        PointerControl, PointerRectangle, PointerTarget, POINTER_DRAG, POINTER_PRIMARY_CLICK,
    },
};

const SHELL_OWNER: u64 = u64::MAX;

/// Actual painted geometry returned by the persistent controller GUI. Only
/// standing-scene adoption publishes it; no box is inferred from text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DwellControllerMap {
    pub identity: SurfaceIdentity,
    /// The full actual painted panel, including its noninteractive background.
    pub panel: Rect,
    pub resume: Rect,
    pub cancel: Rect,
}

fn controller_allowed(state: &DesktopState, paused: bool) -> bool {
    let route = InteractionRoute::of(state);
    route.pointer() == InteractionOwner::Shell
        && route.keyboard() == InteractionOwner::Shell
        && !seeddesk_ui::appearance::settling()
        && state.power.display_power == seeddesk_core::desktop_protocol::DisplayPower::On
        && generation_state(state).power.blank_requested
            == seeddesk_core::desktop_protocol::DisplayPower::On
        && persistent_state(state).dwell.on
        && paused
        && !route.local_only()
}

pub(super) fn dwell_controller_surface(state: &DesktopState) -> Option<SurfaceIdentity> {
    let paused = DWELL.with(|runtime| runtime.borrow().reducer.status(dwell_now()).paused);
    let visible = controller_allowed(state, paused);
    DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if !visible {
            return None;
        }
        Some(
            *runtime
                .controller_surface
                .get_or_insert_with(SurfaceIdentity::new),
        )
    })
}

/// A read of the actually adopted map, never a layout prediction. Safe for
/// ordinary pointer, keyboard and reader producers; reading creates nothing.
pub(super) fn current_dwell_controller(state: &DesktopState) -> Option<DwellControllerMap> {
    DWELL.with(|runtime| {
        let runtime = runtime.borrow();
        let paused = runtime.reducer.status(dwell_now()).paused;
        controller_allowed(state, paused)
            .then_some(runtime.controller)
            .flatten()
            .filter(|map| Some(map.identity) == runtime.controller_surface)
    })
}

pub(super) fn dwell_controller_panel_at(state: &DesktopState) -> Option<DwellControllerMap> {
    current_dwell_controller(state).filter(|map| map.panel.contains(state.pointer))
}

pub(super) fn dwell_controller_at(
    state: &DesktopState,
) -> Option<(SurfaceIdentity, PointerControl, Rect)> {
    let map = current_dwell_controller(state)?;
    [
        (PointerControl::Resume, map.resume),
        (PointerControl::Cancel, map.cancel),
    ]
    .into_iter()
    .find(|(_, rectangle)| rectangle.contains(state.pointer))
    .map(|(control, rectangle)| (map.identity, control, rectangle))
}

/// Exact IDs from this producer's adopted incarnation, reused by ordinary
/// inventory/ring/reader confirmation. Labels never confer controller policy.
pub(super) fn dwell_controller_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    if node.sources.first() != Some(&DWELL_CONTROLLER_DRAW.source()) {
        return None;
    }
    let map = current_dwell_controller(state)?;
    let control = if node.region == WidgetRegion::logical(map.resume) {
        "resume"
    } else if node.region == WidgetRegion::logical(map.cancel) {
        "cancel"
    } else if node.role == "panel" && node.region == WidgetRegion::logical(map.panel) {
        "panel"
    } else {
        return None;
    };
    Some(format!("dwell:{}:{control}", map.identity.as_str()))
}

pub(super) fn dispatch_dwell_controller(
    state: &mut DesktopState,
    identity: SurfaceIdentity,
    control: PointerControl,
    rectangle: Rect,
) -> DesktopAction {
    if dwell_controller_at(state) != Some((identity, control, rectangle)) {
        return DesktopAction::None;
    }
    let action = match control {
        PointerControl::Resume => control_dwell(state, DwellControl::Resume),
        PointerControl::Cancel => control_dwell(state, DwellControl::Cancel),
        PointerControl::Ordinary => return DesktopAction::None,
    };
    refresh_scene(state);
    action
}

/// Adoption/retirement only. GUI composition returns a candidate map in
/// SceneComposition; it must never call this publication seam while painting.
pub(super) fn publish_dwell_controller(state: &DesktopState, map: Option<DwellControllerMap>) {
    if map.is_none() {
        DWELL.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            runtime.controller = None;
            runtime.controller_surface = None;
        });
        return;
    }
    let identity = dwell_controller_surface(state);
    let map = map.filter(|map| {
        let valid = |r: Rect| {
            r.width > 0
                && r.height > 0
                && r.x.checked_add(r.width).is_some()
                && r.y.checked_add(r.height).is_some()
                && state.outputs.iter().any(|out| {
                    r.x >= out.x
                        && r.y >= out.y
                        && r.right() <= out.right()
                        && r.bottom() <= out.bottom()
                })
        };
        Some(map.identity) == identity
            && valid(map.panel)
            && rectangle_fits(map.resume, map.panel)
            && rectangle_fits(map.cancel, map.panel)
            && valid(map.resume)
            && valid(map.cancel)
            && (map.resume.right() <= map.cancel.x
                || map.cancel.right() <= map.resume.x
                || map.resume.bottom() <= map.cancel.y
                || map.cancel.bottom() <= map.resume.y)
    });
    DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.controller = map;
        if map.is_none() {
            runtime.controller_surface = None;
        }
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShellTarget {
    Button(Box<ShellButtonTarget>),
    TitleBar {
        window: u64,
        rectangle: Rect,
    },
    Controller {
        identity: SurfaceIdentity,
        control: PointerControl,
        rectangle: Rect,
    },
    MenuButton {
        output: String,
        rectangle: Rect,
    },
    MenuEntry {
        items: Rc<Vec<MenuItem>>,
        incarnation: usize,
        identity: MenuLaunchIdentity,
        item: MenuItem,
        rectangle: Rect,
    },
}

#[derive(Clone)]
struct PendingShell {
    request: u64,
    gesture: u64,
    operation: PointerOperation,
    target: ShellTarget,
    context: u64,
    motion_serial: u64,
    position: Point,
}

#[derive(Clone, Copy)]
struct AssistedWindowDrag {
    drag: WindowDrag,
    context: u64,
}

#[derive(Default)]
struct DwellRuntime {
    reducer: DwellPolicy,
    controller_surface: Option<SurfaceIdentity>,
    controller: Option<DwellControllerMap>,
    source: DesktopPointerAssistance,
    shell: Option<ShellTarget>,
    shell_serial: u64,
    shell_exhausted: bool,
    pending_shell: Option<PendingShell>,
    drag: Option<AssistedWindowDrag>,
    result: Option<(u64, bool)>,
}

thread_local! {
    static DWELL: RefCell<DwellRuntime> = RefCell::new(DwellRuntime::default());
}

pub(super) fn note_dwell_request(request: &BrokerRequest) {
    DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        match request {
            BrokerRequest::Restore { .. } => *runtime = DwellRuntime::default(),
            BrokerRequest::Event {
                event: DesktopEvent::PointerAssistanceChanged { state },
                ..
            } => runtime.source = state.clone(),
            BrokerRequest::Event {
                event: DesktopEvent::PointerAssistResult { request, accepted },
                ..
            } => runtime.result = Some((*request, *accepted)),
            _ => {}
        }
    });
}

#[cfg(test)]
thread_local! { static TEST_NOW: Cell<Option<Duration>> = const { Cell::new(None) }; }
fn dwell_now() -> Duration {
    #[cfg(test)]
    if let Some(now) = TEST_NOW.with(Cell::get) {
        return now;
    }
    seeddesk_core::clock::behaviour_monotonic()
}

pub(super) fn dwell_status() -> DwellStatus {
    DWELL.with(|runtime| {
        let runtime = runtime.borrow();
        let mut status = runtime.reducer.status(dwell_now());
        if status.paused && runtime.controller.is_none() {
            status.phase = seeddesk_ui::accessibility::dwell::DwellPhase::Unavailable;
        }
        status
    })
}

fn region_rectangle(region: &WidgetRegion) -> Option<Rect> {
    region
        .spans
        .iter()
        .filter(|span| span.coverage > 0)
        .map(|span| {
            let r = span.rectangle;
            let unit = f64::from(SCENE_UNITS_PER_PIXEL);
            let x = (f64::from(r.x) / unit).floor() as i32;
            let y = (f64::from(r.y) / unit).floor() as i32;
            Rect {
                x,
                y,
                width: (r.right() as f64 / unit).ceil() as i32 - x,
                height: (r.bottom() as f64 / unit).ceil() as i32 - y,
            }
        })
        .reduce(Rect::union)
}

fn shell_target(
    state: &DesktopState,
    controller: Option<&DwellControllerMap>,
) -> Option<(ShellTarget, Rect, u32)> {
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell
        || route.keyboard() != InteractionOwner::Shell
        || generation_state(state).drag.is_some()
        || generation_state(state).resize.is_some()
        || generation_state(state).pending_drag.is_some()
        || bar_button_press_is_carrying()
    {
        return None;
    }
    if let Some(map) = controller {
        for (rectangle, control) in [
            (map.resume, PointerControl::Resume),
            (map.cancel, PointerControl::Cancel),
        ] {
            if rectangle.contains(state.pointer) {
                return Some((
                    ShellTarget::Controller {
                        identity: map.identity,
                        control,
                        rectangle,
                    },
                    rectangle,
                    POINTER_PRIMARY_CLICK,
                ));
            }
        }
        if map.panel.contains(state.pointer) {
            // A panel background is not an ordinary target behind the aid.
            return None;
        }
    }
    if let Some((window, None)) = title_bar_at(state) {
        let window = state
            .windows
            .iter()
            .find(|candidate| candidate.id == window)?;
        if !window.presentation.maximized && !window.presentation.fullscreen {
            let rectangle = window_title_bar(window)?;
            return Some((
                ShellTarget::TitleBar {
                    window: window.id,
                    rectangle,
                },
                rectangle,
                POINTER_DRAG,
            ));
        }
    }
    let button = shell_button_at(state)?;
    let node = shell_widget_inspection(state)?.nodes.pop()?;
    let rectangle = region_rectangle(&node.region)?;
    let target = match button {
        ShellButtonTarget::Bar { .. }
        | ShellButtonTarget::Switcher { .. }
        | ShellButtonTarget::WindowList { .. } => ShellTarget::Button(Box::new(button)),
        ShellButtonTarget::Widget(_) => {
            if let Some((_, output)) = open_menu_output(state) {
                if menu_panel_rect(output).contains(state.pointer) {
                    let layout = menu_layout(output)?;
                    let row = layout
                        .rows
                        .iter()
                        .find(|row| row.rectangle.contains(state.pointer))?;
                    let items = menu_items();
                    let item = items.get(*layout.matched.get(row.matched)?)?.clone();
                    // LaunchEntry uses the system catalog, not repository rows.
                    let system = MENU_ITEMS.with(|cache| {
                        cache.borrow().as_ref().map(|(catalog, _)| catalog.clone())
                    })?;
                    let identity = menu_launch_identity(item.action, &system)?;
                    ShellTarget::MenuEntry {
                        incarnation: Rc::as_ptr(&items) as usize,
                        items,
                        identity,
                        item,
                        rectangle,
                    }
                } else {
                    menu_button_target(state)?
                }
            } else {
                menu_button_target(state)?
            }
        }
        // These providers have no retained incarnation contract here yet.
        _ => return None,
    };
    Some((target, rectangle, POINTER_PRIMARY_CLICK))
}

fn menu_button_target(state: &DesktopState) -> Option<ShellTarget> {
    shell_outputs(state)
        .iter()
        .enumerate()
        .find_map(|(index, output)| {
            let rectangle = menu_button_rect(*output);
            let name = bar_output_name(state, index)?;
            rectangle
                .contains(state.pointer)
                .then_some(ShellTarget::MenuButton {
                    output: name,
                    rectangle,
                })
        })
}

fn observation(state: &DesktopState) -> DwellObservation {
    // Drop DWELL borrow before invoking point providers, which may read it.
    let (source, controller) = DWELL.with(|runtime| {
        let runtime = runtime.borrow();
        (runtime.source.clone(), runtime.controller)
    });
    // Never pair an old motion receipt with a newer generation position.
    // A matching broker observation arrives at the existing dispatch boundary.
    let blocked = state.pointer != source.position
        || InteractionRoute::of(state).local_only()
        || seeddesk_ui::appearance::settling();
    let target = if let (Some(window), Some(target)) = (source.window, source.target.as_ref()) {
        let rect = target.rectangle;
        Some(DwellTarget {
            owner: window,
            identity: target.identity.clone(),
            revision: target.revision,
            rectangle: Rect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            },
            operations: target.operations,
            control: if state.windows.iter().any(|record| {
                record.id == window
                    && record.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
            }) {
                target.control
            } else {
                PointerControl::Ordinary
            },
        })
    } else if source.window.is_none() && !blocked {
        let candidate = shell_target(state, controller.as_ref());
        DWELL.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let identity = candidate.as_ref().map(|(target, _, _)| target);
            if runtime.shell.as_ref() != identity {
                runtime.shell_serial = runtime.shell_serial.checked_add(1).unwrap_or_else(|| {
                    runtime.shell_exhausted = true;
                    0
                });
                runtime.shell = identity.cloned();
            }
            candidate
                .filter(|_| !runtime.shell_exhausted && runtime.shell_serial != 0)
                .map(|(target, rectangle, operations)| DwellTarget {
                    owner: SHELL_OWNER,
                    identity: format!("shell-{}", runtime.shell_serial),
                    revision: runtime.shell_serial,
                    rectangle,
                    operations,
                    control: if let ShellTarget::Controller { control, .. } = target {
                        control
                    } else {
                        PointerControl::Ordinary
                    },
                })
        })
    } else {
        DWELL.with(|runtime| runtime.borrow_mut().shell = None);
        None
    };
    DwellObservation {
        position: source.position,
        motion_serial: source.motion_serial,
        context: source.context,
        target,
        blocked,
        physical_hold: source.physical_hold,
    }
}

fn assist_request(
    runtime: &DwellRuntime,
    request: u64,
    gesture: u64,
    target: Option<&DwellTarget>,
    operation: PointerOperation,
) -> DesktopAction {
    DesktopAction::AssistPointer {
        request: PointerAssistRequest {
            request,
            gesture,
            operation,
            context: runtime.source.context,
            motion_serial: runtime.source.motion_serial,
            window: target.and_then(|target| (target.owner != SHELL_OWNER).then_some(target.owner)),
            observation: runtime.source.observation,
            target: target.map(|target| PointerTarget {
                identity: target.identity.clone(),
                revision: target.revision,
                rectangle: PointerRectangle {
                    x: target.rectangle.x,
                    y: target.rectangle.y,
                    width: target.rectangle.width,
                    height: target.rectangle.height,
                },
                operations: target.operations,
                control: target.control,
            }),
        },
    }
}

fn effect_action(state: &mut DesktopState, effect: DwellEffect) -> DesktopAction {
    let native = match &effect {
        DwellEffect::Commit { target, .. } | DwellEffect::Drop { target, .. }
            if target.owner != SHELL_OWNER =>
        {
            Some(target.owner)
        }
        _ => None,
    };
    let action = DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let (request, gesture, operation, target) = match &effect {
            DwellEffect::Commit {
                gesture,
                action,
                target,
                ..
            } => (
                *gesture,
                *gesture,
                match action {
                    DwellAction::PrimaryClick => PointerOperation::PrimaryClick,
                    DwellAction::SecondaryClick => PointerOperation::SecondaryClick,
                    DwellAction::Drag => PointerOperation::BeginDrag,
                },
                Some(target),
            ),
            DwellEffect::Drop {
                request,
                gesture,
                target,
                ..
            } => (*request, *gesture, PointerOperation::Drop, Some(target)),
            DwellEffect::Cancel { gesture } => {
                runtime.drag = None;
                runtime.pending_shell = None;
                (*gesture, *gesture, PointerOperation::Cancel, None)
            }
        };
        if target.is_some_and(|target| target.owner == SHELL_OWNER) {
            if let Some(shell) = runtime.shell.clone() {
                runtime.pending_shell = Some(PendingShell {
                    request,
                    gesture,
                    operation,
                    target: shell,
                    context: runtime.source.context,
                    motion_serial: runtime.source.motion_serial,
                    position: runtime.source.position,
                });
            }
        }
        assist_request(&runtime, request, gesture, target, operation)
    });
    if let Some(window) = native {
        focus_and_raise(state, window);
        refresh_scene(state);
    }
    action
}

pub(super) fn choose_dwell(state: &mut DesktopState, settings: DwellSettings) -> DesktopAction {
    let settings = settings.normalized();
    update_persistent_state(state, |persistent| persistent.dwell = settings);
    let at = observation(state);
    let effect = DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.reducer.configure(settings, &at)
    });
    effect.map_or(DesktopAction::None, |effect| effect_action(state, effect))
}

pub(super) fn control_dwell(state: &mut DesktopState, control: DwellControl) -> DesktopAction {
    let at = observation(state);
    let effect = DWELL.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.reducer.control(control, &at)
    });
    if control == DwellControl::Resume {
        publish_dwell_controller(state, None);
    }
    effect.map_or(DesktopAction::None, |effect| effect_action(state, effect))
}

/// Shell execution happens only after broker admission and current owner
/// reconfirmation. Its internal events explicitly carry zero physical time
/// and press identity, so they cannot answer a fresh physical approval.
fn click_shell(state: &mut DesktopState, policy: &DesktopPolicy) -> DesktopAction {
    let position = state.pointer;
    let mut actions = Vec::new();
    for direction in [
        DesktopPointerButtonState::Pressed,
        DesktopPointerButtonState::Released,
    ] {
        let request = BrokerRequest::Event {
            state: state.clone(),
            event: DesktopEvent::PointerButton {
                origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Synthesized,
                position,
                button: PRIMARY_POINTER_BUTTON,
                state: direction,
                source_time: InputTime {
                    epoch: 0,
                    micros: 0,
                },
                press_sequence: 0,
                target_window: None,
            },
        };
        if let DesktopResponse::Updated {
            state: next,
            action,
            ..
        } = handle_request(request, policy)
        {
            *state = next;
            actions.push(action);
        }
    }
    desktop_actions(actions)
}

pub(super) fn finish_dwell(response: DesktopResponse, policy: &DesktopPolicy) -> DesktopResponse {
    amend_answer(response, |state, action| {
        let settings = persistent_state(state).dwell.normalized();
        if !settings.on {
            publish_dwell_controller(state, None);
            if !DWELL.with(|runtime| runtime.borrow().reducer.enabled()) {
                return action;
            }
            let effect = DWELL.with(|runtime| {
                let mut runtime = runtime.borrow_mut();
                // No hit testing, cloning, observer or timer while disabled.
                let at = DwellObservation {
                    position: runtime.source.position,
                    context: 0,
                    motion_serial: 0,
                    target: None,
                    blocked: true,
                    physical_hold: false,
                };
                runtime.reducer.configure(settings, &at)
            });
            return desktop_actions([
                action,
                effect.map_or(DesktopAction::None, |effect| effect_action(state, effect)),
            ]);
        }
        let mut actions = vec![action];
        let (result, pending_shell) = DWELL.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let result = runtime.result.take();
            let pending = result.and_then(|(request, _)| {
                runtime
                    .pending_shell
                    .as_ref()
                    .filter(|pending| pending.request == request)
                    .cloned()
            });
            (result, pending)
        });
        if let Some((request, mut accepted)) = result {
            if let Some(pending) = pending_shell {
                let valid = DWELL.with(|runtime| {
                    let runtime = runtime.borrow();
                    runtime.source.context == pending.context
                        && runtime.source.motion_serial == pending.motion_serial
                        && runtime.source.position == pending.position
                        && state.pointer == pending.position
                        && shell_target(state, runtime.controller.as_ref())
                            .as_ref()
                            .map(|(target, _, _)| target)
                            == Some(&pending.target)
                });
                accepted &= valid;
                if accepted {
                    match pending.operation {
                        PointerOperation::PrimaryClick => {
                            if let ShellTarget::Controller {
                                identity,
                                control,
                                rectangle,
                            } = pending.target
                            {
                                actions.push(dispatch_dwell_controller(
                                    state, identity, control, rectangle,
                                ));
                            } else {
                                actions.push(click_shell(state, policy));
                            }
                        }
                        PointerOperation::BeginDrag => {
                            if let ShellTarget::TitleBar { window, .. } = pending.target {
                                if let Some(record) =
                                    state.windows.iter().find(|record| record.id == window)
                                {
                                    let drag = WindowDrag {
                                        drag_id: None,
                                        window,
                                        button: 0,
                                        offset_x: state.pointer.x - f64::from(record.rectangle.x),
                                        offset_y: state.pointer.y - f64::from(record.rectangle.y),
                                    };
                                    DWELL.with(|runtime| {
                                        runtime.borrow_mut().drag = Some(AssistedWindowDrag {
                                            drag,
                                            context: pending.context,
                                        })
                                    });
                                    focus_and_raise(state, window);
                                } else {
                                    accepted = false;
                                }
                            } else {
                                accepted = false;
                            }
                        }
                        PointerOperation::Drop => {
                            DWELL.with(|runtime| runtime.borrow_mut().drag = None)
                        }
                        _ => accepted = false,
                    }
                }
                DWELL.with(|runtime| runtime.borrow_mut().pending_shell = None);
                if !accepted {
                    actions.push(effect_action(
                        state,
                        DwellEffect::Cancel {
                            gesture: pending.gesture,
                        },
                    ));
                }
            }
            if let Some(effect) =
                DWELL.with(|runtime| runtime.borrow_mut().reducer.complete(request, accepted))
            {
                actions.push(effect_action(state, effect));
            }
        }
        // Wait for broker hover position to match state.pointer to avoid rearming a past deadline.
        if DWELL.with(|runtime| runtime.borrow().source.position != state.pointer)
            && !InteractionRoute::of(state).local_only()
        {
            return desktop_actions(actions);
        }
        let drag = DWELL.with(|runtime| runtime.borrow().drag);
        if let Some(held) = drag.filter(|held| {
            DWELL.with(|runtime| {
                let runtime = runtime.borrow();
                runtime.source.context == held.context
                    && !runtime.source.physical_hold
                    && !InteractionRoute::of(state).local_only()
            })
        }) {
            let drag = held.drag;
            if let Some(index) = state.windows.iter().position(|record| {
                record.id == drag.window
                    && record.mapped
                    && record.presentation.shown
                    && !record.presentation.maximized
                    && !record.presentation.fullscreen
            }) {
                if let Some(rectangle) = dragged_rectangle(
                    state.windows[index].rectangle,
                    state.pointer,
                    drag,
                    &shell_outputs(state),
                ) {
                    state.windows[index].rectangle = rectangle;
                }
            } else {
                let at = observation(state);
                let effect = DWELL.with(|runtime| {
                    let mut runtime = runtime.borrow_mut();
                    runtime.reducer.retire(&at)
                });
                if let Some(effect) = effect {
                    actions.push(effect_action(state, effect));
                }
            }
            refresh_scene(state);
        }
        let at = observation(state);
        let effect = DWELL.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            if let Some(effect) = runtime.reducer.configure(settings, &at) {
                return Some(effect);
            }
            runtime.reducer.observe(dwell_now(), &at)
        });
        if let Some(effect) = effect {
            actions.push(effect_action(state, effect));
        }
        if let Some(deadline) = DWELL.with(|runtime| runtime.borrow().reducer.deadline()) {
            let micros = deadline.saturating_sub(dwell_now()).as_micros();
            request_wake(state, u64::try_from(micros).unwrap_or(u64::MAX));
        }
        desktop_actions(actions)
    })
}

#[cfg(test)]
#[path = "dwell_runtime_tests.rs"]
mod tests;
