//! Generation-owned authority for one attended color selection.

use super::eyedropper::{Eyedropper, EyedropperDirection, EyedropperRequester, EyedropperTarget};
use super::*;

const COLOR_WAIT_MICROS: u64 = 120_000_000;
const COLOR_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ColorPhase {
    Question,
    Selecting,
    Approved,
    Writing,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ColorPress {
    Cancel,
    Confirm,
    Pixel { pixel: EyedropperTarget },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalColorRequest {
    pub(super) identity: SurfaceIdentity,
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) parent: Option<u64>,
    pub(super) keyboard_active: bool,
    pub(super) picker: Eyedropper,
    pub(super) phase: ColorPhase,
    pub(super) frame: u64,
    pub(super) capture: u64,
    pub(super) remaining_micros: u64,
    pub(super) targeted: bool,
    pub(super) focus_confirm: bool,
    pub(super) pressed: Option<ColorPress>,
    pub(super) keys: BTreeSet<u32>,
}

impl PortalColorRequest {
    pub(super) fn visible(&self) -> bool {
        matches!(self.phase, ColorPhase::Question | ColorPhase::Selecting)
    }

    pub(super) fn held_frame(&self) -> Option<HeldDesktopFrame> {
        (self.frame != 0).then_some(HeldDesktopFrame {
            frame: self.frame,
            presented: self.phase == ColorPhase::Selecting,
        })
    }

    pub(super) fn owns(&self, instance: DesktopApplicationInstance, handle: &str) -> bool {
        self.application_instance == instance && self.request_handle == handle
    }
}

pub(super) struct ColorCaller {
    pub(super) request: u64,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
}

pub(super) fn begin_color_question(
    state: &DesktopState,
    generation: &mut GenerationState,
    caller: ColorCaller,
    request_handle: String,
    parent_window: String,
    descriptor: bool,
) -> DesktopAction {
    let refuse = |reason| portal_refusal(caller.request, reason);
    if descriptor
        || caller.request == 0
        || !caller.origin.is_bounded()
        || caller.application_id.is_empty()
        || caller.application_id.len() > 256
        || caller.application_id.chars().any(char::is_control)
        || !valid_portal_handle(&request_handle, "request")
        || portal_request_handle_in_use(generation, caller.application_instance, &request_handle)
    {
        return refuse(portal::Refusal::InvalidArgument);
    }
    if generation.locked() {
        return refuse(portal::Refusal::Locked);
    }
    if portal_dialog_busy(generation)
        // The one held frame is still a Print picture's until it is saved.
        || picture_save_pending(generation)
        || generation.snip.is_some()
        || generation.widget_picker.is_some()
        || generation.shutdown.is_some()
        || any_consent_pending(state)
        || keyboard_capture_needs_consent(state)
        || display_confirmation_visible(state)
    {
        return refuse(portal::Refusal::Limit);
    }
    let parent = match parent_for_request(
        state,
        &caller.application_id,
        caller.application_instance,
        &parent_window,
    ) {
        Ok(parent) => parent,
        Err(reason) => return refuse(reason),
    };
    let anchor = parent
        .and_then(|id| state.windows.iter().find(|window| window.id == id))
        .map(|window| Point {
            x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
            y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
        })
        .unwrap_or(state.pointer);
    let picker = if parent.is_some() {
        Eyedropper::freeze_at(state, anchor)
    } else {
        Eyedropper::freeze(state)
    };
    let Some(picker) = picker else {
        return refuse(portal::Refusal::SourceGone);
    };
    if !color_snapshot_admissible(&picker) {
        return refuse(portal::Refusal::Limit);
    }
    generation.shell_focus = None;
    generation.portal_color = Some(PortalColorRequest {
        identity: SurfaceIdentity::new(),
        broker_request: caller.request,
        request_handle,
        application_id: caller.application_id,
        application_instance: caller.application_instance,
        keyboard_active: service_request_is_in_use(state, caller.application_instance),
        origin: caller.origin,
        parent,
        picker,
        phase: ColorPhase::Question,
        frame: 0,
        capture: 0,
        remaining_micros: COLOR_WAIT_MICROS,
        targeted: false,
        focus_confirm: false,
        pressed: None,
        keys: BTreeSet::new(),
    });
    DesktopAction::None
}

fn color_snapshot_admissible(picker: &Eyedropper) -> bool {
    picker
        .outputs
        .iter()
        .try_fold(0_u64, |total, output| {
            u64::try_from(output.device_width)
                .ok()?
                .checked_mul(u64::try_from(output.device_height).ok()?)?
                .checked_mul(4)?
                .checked_add(total)
        })
        .is_some_and(|bytes| bytes <= COLOR_SNAPSHOT_BYTES)
}

/// Withdraw the one request without ever creating an approval on the way out.
pub(super) fn retire_color(
    generation: &mut GenerationState,
    reason: portal::Refusal,
) -> Vec<DesktopAction> {
    let Some(color) = generation.portal_color.take() else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    if matches!(
        color.phase,
        ColorPhase::Question | ColorPhase::Selecting | ColorPhase::Writing
    ) {
        actions.push(portal_refusal(color.broker_request, reason));
    }
    if color.capture != 0 {
        actions.push(DesktopAction::StopDesktopCapture {
            capture: color.capture,
        });
    }
    actions
}

pub(super) fn cancel_color(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let actions = retire_color(&mut generation, portal::Refusal::Cancelled);
    write_generation_state(state, generation);
    state.appearance.held_desktop_frame = None;
    desktop_actions(actions)
}

fn confirm_color(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(mut color) = generation.portal_color.take() else {
        return DesktopAction::None;
    };
    let mut action = DesktopAction::None;
    if !generation.locked() && color.picker.geometry_matches(state) && color.picker.validate() {
        match color.phase {
            ColorPhase::Question => {
                let frame = generation.next_held_desktop_frame.max(1);
                generation.next_held_desktop_frame = frame.checked_add(1).unwrap_or(1);
                color.frame = frame;
                color.phase = ColorPhase::Selecting;
                color.targeted = false;
                color.focus_confirm = true;
                color.pressed = None;
            }
            ColorPhase::Selecting if color.targeted && color.picker.target.is_some() => {
                if let Some(capture) = next_portal_capture(state, &mut generation) {
                    color.capture = capture;
                    color.phase = ColorPhase::Approved;
                    color.pressed = None;
                    action = portal_reply(
                        color.broker_request,
                        portal::PolicyReply::ColorApproved { capture },
                    );
                }
            }
            _ => {}
        }
        state.appearance.held_desktop_frame = color.held_frame();
        generation.portal_color = Some(color);
    } else {
        generation.portal_color = Some(color);
        action = desktop_actions(retire_color(&mut generation, portal::Refusal::SourceGone));
        state.appearance.held_desktop_frame = None;
    }
    write_generation_state(state, generation);
    action
}

pub(super) fn write_color(
    state: &DesktopState,
    generation: &mut GenerationState,
    request: u64,
    instance: DesktopApplicationInstance,
    handle: &str,
    capture: u64,
    descriptor: bool,
) -> DesktopAction {
    if generation.locked() {
        return portal_refusal(request, portal::Refusal::Locked);
    }
    let Some(color) = generation
        .portal_color
        .as_mut()
        .filter(|color| color.owns(instance, handle))
    else {
        return portal_refusal(request, portal::Refusal::InvalidState);
    };
    if !descriptor
        || color.phase != ColorPhase::Approved
        || capture == 0
        || color.capture != capture
        || !color.picker.geometry_matches(state)
        || !color.picker.validate()
    {
        return portal_refusal(request, portal::Refusal::InvalidState);
    }
    let Some(target) = color.picker.target else {
        return portal_refusal(request, portal::Refusal::InvalidState);
    };
    let output = &color.picker.outputs[target.output];
    color.broker_request = request;
    color.phase = ColorPhase::Writing;
    DesktopAction::CaptureHeldImage {
        capture,
        frame: color.frame,
        output: output.name.clone(),
        request,
        region: seeddesk_core::desktop_protocol::NativeCaptureRegion {
            x: target.x as u32,
            y: target.y as u32,
            width: 1,
            height: 1,
        },
        format: ClipboardImageFormat::Png,
    }
}

pub(super) fn color_image_captured(
    state: &mut DesktopState,
    capture: u64,
    width: u32,
    height: u32,
    outcome: DesktopCaptureOutcome,
) -> Option<DesktopAction> {
    let mut generation = owned_generation_state(state);
    let color = generation
        .portal_color
        .as_mut()
        .filter(|color| color.phase == ColorPhase::Writing && color.capture == capture)?;
    let request = color.broker_request;
    let success = outcome == DesktopCaptureOutcome::Completed && width == 1 && height == 1;
    let action = if success {
        color.phase = ColorPhase::Ready;
        portal_reply(request, portal::PolicyReply::ColorWritten)
    } else {
        desktop_actions(retire_color(&mut generation, portal::Refusal::Transport))
    };
    write_generation_state(state, generation);
    Some(action)
}

pub(super) fn complete_color(
    state: &DesktopState,
    generation: &mut GenerationState,
    request: u64,
    instance: DesktopApplicationInstance,
    handle: &str,
    capture: u64,
    descriptor: bool,
) -> DesktopAction {
    let accepted = !descriptor
        && !generation.locked()
        && generation.portal_color.as_ref().is_some_and(|color| {
            color.owns(instance, handle)
                && color.capture == capture
                && capture != 0
                && color.phase == ColorPhase::Ready
                && color.picker.geometry_matches(state)
                && color.picker.validate()
        });
    if accepted {
        generation.portal_color = None;
        portal_reply(request, portal::PolicyReply::Accepted)
    } else {
        portal_refusal(request, portal::Refusal::InvalidState)
    }
}

pub(super) fn color_pointer_motion(state: &mut DesktopState) {
    let pointer = state.pointer;
    update_generation_state(state, |generation| {
        if let Some(color) = generation
            .portal_color
            .as_mut()
            .filter(|color| color.phase == ColorPhase::Selecting)
        {
            if !color.picker.layout().panel.contains(pointer) {
                color.picker.update_pointer(pointer);
                color.targeted = color.picker.target.is_some();
            }
        }
    });
}

pub(super) fn color_claims_pointer(state: &DesktopState, position: Point) -> bool {
    generation_state(state)
        .portal_color
        .as_ref()
        .is_some_and(|color| {
            color.visible()
                && (color.phase == ColorPhase::Selecting
                    || color.pressed.is_some()
                    || color.picker.layout().panel.contains(position))
        })
}

pub(super) fn color_claims_keyboard(state: &DesktopState) -> bool {
    generation_state(state)
        .portal_color
        .as_ref()
        .is_some_and(|color| {
            color.visible() && (color.phase == ColorPhase::Selecting || color.keyboard_active)
        })
}

pub(super) fn color_pointer_button(
    state: &mut DesktopState,
    button: u32,
    pressed: bool,
    origin: PointerButtonOrigin,
) -> DesktopAction {
    if origin != PointerButtonOrigin::Native {
        if origin == PointerButtonOrigin::NativeRetirement
            && !pressed
            && button == PRIMARY_POINTER_BUTTON
        {
            // A lost device ends its press without approving, and a later
            // release cannot inherit the unfinished confirmation.
            update_generation_state(state, |generation| {
                if let Some(color) = generation.portal_color.as_mut() {
                    color.pressed = None;
                }
            });
        }
        return DesktopAction::None;
    }
    let mut generation = owned_generation_state(state);
    let Some(color) = generation
        .portal_color
        .as_mut()
        .filter(|color| color.visible())
    else {
        return DesktopAction::None;
    };
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    let layout = color.picker.layout();
    let hit = if layout.cancel.contains(state.pointer) {
        Some(ColorPress::Cancel)
    } else if layout.confirm.contains(state.pointer) {
        Some(ColorPress::Confirm)
    } else if color.phase == ColorPhase::Selecting {
        color
            .picker
            .pointer_target(state.pointer)
            .map(|pixel| ColorPress::Pixel { pixel })
    } else {
        None
    };
    if pressed {
        color.pressed = hit;
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    let committed = color.pressed.take().filter(|press| Some(*press) == hit);
    if let Some(ColorPress::Pixel { pixel }) = committed {
        color.picker.target = Some(pixel);
        color.targeted = true;
    }
    write_generation_state(state, generation);
    match committed {
        Some(ColorPress::Cancel) => cancel_color(state),
        Some(ColorPress::Confirm | ColorPress::Pixel { .. }) => confirm_color(state),
        None => DesktopAction::None,
    }
}

/// Caller must supply physical strictly from the shared input-origin contract, never inferred.
pub(super) fn color_key(state: &mut DesktopState, key: KeyPress, physical: bool) -> DesktopAction {
    if !physical {
        return DesktopAction::None;
    }
    let mut generation = owned_generation_state(state);
    let Some(color) = generation
        .portal_color
        .as_mut()
        .filter(|color| color.visible())
    else {
        return DesktopAction::None;
    };
    if key.state != ShortcutKeyState::Pressed {
        color.keys.remove(&key.evdev_code);
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    if color.keys.len() >= 16 || !color.keys.insert(key.evdev_code) {
        return DesktopAction::None;
    }
    let mut confirm = false;
    let mut cancel = false;
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => cancel = true,
        TAB_EVDEV_CODE if color.phase == ColorPhase::Question => {
            color.focus_confirm = !color.focus_confirm
        }
        TAB_EVDEV_CODE => {
            color.picker.cycle_output(key.modifiers.shift);
            color.targeted = color.picker.target.is_some();
        }
        RETURN_EVDEV_CODE | SPACE_EVDEV_CODE => {
            if color.phase == ColorPhase::Question && !color.focus_confirm {
                cancel = true;
            } else {
                confirm = true;
            }
        }
        code if color.phase == ColorPhase::Selecting => {
            let direction = match code {
                LEFT_EVDEV_CODE => Some(EyedropperDirection::Left),
                RIGHT_EVDEV_CODE => Some(EyedropperDirection::Right),
                UP_EVDEV_CODE => Some(EyedropperDirection::Up),
                DOWN_EVDEV_CODE => Some(EyedropperDirection::Down),
                _ => None,
            };
            if let Some(direction) = direction {
                color.picker.nudge(direction);
                color.targeted = color.picker.target.is_some();
            }
        }
        _ => {}
    }
    write_generation_state(state, generation);
    if cancel {
        cancel_color(state)
    } else if confirm {
        confirm_color(state)
    } else {
        DesktopAction::None
    }
}

pub(super) fn settle_color(state: &mut DesktopState, elapsed: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let locked = generation.locked();
    let preempted = generation.portal_wallpaper.is_some()
        || generation.authentication.is_some()
        || generation.shutdown.is_some()
        || generation.widget_picker.is_some()
        || any_consent_pending(state)
        || keyboard_capture_needs_consent(state)
        || display_confirmation_visible(state);
    let Some(color) = generation.portal_color.as_mut() else {
        return DesktopAction::None;
    };
    if color.phase == ColorPhase::Question {
        color.keyboard_active = service_request_is_in_use(state, color.application_instance);
    }
    color.remaining_micros = color.remaining_micros.saturating_sub(elapsed);
    let parent_gone = color.parent.is_some_and(|parent| {
        !state.windows.iter().any(|window| {
            window.id == parent && window.application_instance == Some(color.application_instance)
        })
    });
    let invalid = locked
        || preempted
        || parent_gone
        || color.remaining_micros == 0
        || !color.picker.geometry_matches(state)
        || !color.picker.validate();
    let actions = if invalid {
        retire_color(
            &mut generation,
            if locked {
                portal::Refusal::Locked
            } else {
                portal::Refusal::SourceGone
            },
        )
    } else {
        Vec::new()
    };
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn validate_color_state(
    state: &DesktopState,
    generation: &GenerationState,
    allow_live_source_change: bool,
) -> Result<()> {
    let Some(color) = generation.portal_color.as_ref() else {
        return Ok(());
    };
    if !valid_portal_handle(&color.request_handle, "request")
        || color.application_id.is_empty()
        || color.application_id.len() > 256
        || !color.origin.is_bounded()
        || !color.picker.validate()
        || (!allow_live_source_change && !color.picker.geometry_matches(state))
        || !color_snapshot_admissible(&color.picker)
        || color.remaining_micros == 0
        || color.remaining_micros > COLOR_WAIT_MICROS
        || color.keys.len() > 16
        || color.broker_request == 0
        || generation.snip.is_some()
        || generation.portal_wallpaper.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_print.is_some()
        || generation.portal_file_chooser.is_some()
    {
        bail!("invalid color selection authority or layout");
    }
    let held = color.held_frame();
    let expected = match color.phase {
        ColorPhase::Question => color.frame == 0 && color.capture == 0 && !color.targeted,
        ColorPhase::Selecting => color.frame != 0 && color.capture == 0,
        ColorPhase::Approved | ColorPhase::Writing | ColorPhase::Ready => {
            color.frame != 0
                && color.capture != 0
                && color.targeted
                && color.picker.target.is_some()
        }
    };
    if !expected || state.appearance.held_desktop_frame != held {
        bail!("color selection is detached from its retained source or phase");
    }
    // Live events skip custody check here so settle_color can retire the request on output/parent
    // loss; restores must fail closed.
    if !allow_live_source_change
        && color.parent.is_some_and(|parent| {
            !state.windows.iter().any(|window| {
                window.id == parent
                    && window.application_instance == Some(color.application_instance)
            })
        })
    {
        bail!("color selection parent no longer belongs to the caller");
    }
    Ok(())
}

pub(super) fn push_color_picker(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let generation = generation_state(state);
    let Some(color) = generation
        .portal_color
        .as_ref()
        .filter(|color| color.visible())
    else {
        return;
    };
    super::eyedropper::push_eyedropper(
        elements,
        &color.picker,
        match color.origin.delegated.as_ref() {
            Some(caller) => EyedropperRequester::Identified(&caller.program),
            None => EyedropperRequester::Unidentified(color.origin.bus_application_id.as_deref()),
        },
        color.phase == ColorPhase::Selecting,
        color.phase == ColorPhase::Question || color.targeted,
        color.focus_confirm,
        color.pressed.and_then(|press| match press {
            ColorPress::Cancel => Some(false),
            ColorPress::Confirm => Some(true),
            _ => None,
        }),
    );
}

pub(super) const COLOR_PICKER_DRAW: WidgetSite = widget_site!(Draw);
const COLOR_PICKER_HIT: WidgetSite = widget_site!(HitTest);

fn observed_color(state: &DesktopState) -> Option<Rc<GenerationState>> {
    let generation = generation_state(state);
    if curtain_modal_active(state, &generation)
        || generation.portal_wallpaper.is_some()
        || generation.shutdown.is_some()
        || any_consent_pending(state)
        || keyboard_capture_needs_consent(state)
    {
        return None;
    }
    generation
        .portal_color
        .as_ref()
        .is_some_and(PortalColorRequest::visible)
        .then_some(generation)
}

pub(super) fn color_inventory_regions(state: &DesktopState) -> Option<Vec<Rect>> {
    let generation = observed_color(state)?;
    let color = generation.portal_color.as_ref()?;
    if color.phase != ColorPhase::Selecting {
        return None;
    }
    let layout = color.picker.layout();
    let mut regions = state.outputs.clone();
    regions.extend([layout.panel, layout.cancel, layout.confirm]);
    Some(regions)
}

pub(super) fn color_panel_inventory_regions(state: &DesktopState) -> Option<(Rect, Vec<Rect>)> {
    let generation = observed_color(state)?;
    let color = generation.portal_color.as_ref()?;
    let layout = color.picker.layout();
    Some((
        layout.panel,
        vec![layout.panel, layout.cancel, layout.confirm],
    ))
}

pub(super) fn color_widget_nodes(state: &DesktopState, output: Rect) -> Option<Vec<WidgetNode>> {
    let generation = observed_color(state)?;
    let color = generation.portal_color.as_ref()?;
    let layout = color.picker.layout();
    let selecting = color.phase == ColorPhase::Selecting;
    if !selecting && !layout.panel.contains(state.pointer) {
        return None;
    }
    let source = || vec![COLOR_PICKER_DRAW.source(), COLOR_PICKER_HIT.source()];
    let mut nodes = vec![widget_node(
        super::eyedropper::eyedropper_title(),
        "overlay",
        false,
        output,
        source(),
    )];
    if layout.panel.contains(state.pointer) {
        nodes.push(widget_node(
            super::eyedropper::eyedropper_title(),
            "dialog",
            false,
            layout.panel,
            source(),
        ));
        if layout.cancel.contains(state.pointer) {
            nodes.push(widget_node(
                super::eyedropper::eyedropper_cancel_label(),
                "button",
                true,
                layout.cancel,
                source(),
            ));
        } else if layout.confirm.contains(state.pointer) {
            nodes.push(widget_node(
                super::eyedropper::eyedropper_confirm_label(selecting),
                "button",
                !selecting || color.targeted && color.picker.target.is_some(),
                layout.confirm,
                source(),
            ));
        }
    }
    Some(nodes)
}

pub(super) fn color_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    let generation = observed_color(state)?;
    let color = generation.portal_color.as_ref()?;
    if node.sources.first() != Some(&COLOR_PICKER_DRAW.source()) {
        return None;
    }
    let layout = color.picker.layout();
    if node.role == "dialog" && node.region == WidgetRegion::logical(layout.panel) {
        return Some(color_modal_identity(color));
    }
    if node.role != "button" {
        return None;
    }
    if node.region == WidgetRegion::logical(layout.cancel) {
        Some("color-cancel".into())
    } else if node.region == WidgetRegion::logical(layout.confirm) {
        Some(
            if color.phase == ColorPhase::Question {
                "color-begin"
            } else {
                "color-confirm"
            }
            .into(),
        )
    } else {
        None
    }
}

fn color_modal_identity(color: &PortalColorRequest) -> String {
    format!(
        "color:{}:{}",
        color.identity.as_str(),
        if color.phase == ColorPhase::Question {
            "question"
        } else {
            "selecting"
        }
    )
}

pub(super) fn color_output_scope(state: &DesktopState, index: usize) -> Option<WidgetValue> {
    let generation = observed_color(state)?;
    let color = generation.portal_color.as_ref()?;
    let output = state.outputs.get(index)?;
    let panel = color.picker.layout().panel;
    let on_output = output.contains(Point {
        x: f64::from(panel.x),
        y: f64::from(panel.y),
    });
    Some(WidgetValue::Scope {
        complete: true,
        modal: (on_output || color.phase == ColorPhase::Selecting).then(|| {
            seeddesk_core::widget_inspection::WidgetModalState {
                identity: color_modal_identity(color),
                title: super::eyedropper::eyedropper_title().into(),
            }
        }),
        work: None,
    })
}
