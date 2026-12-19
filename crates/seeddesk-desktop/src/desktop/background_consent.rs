//! Presentation of the exact Background question retained by the authority.
//! Only the runtime decides permissions. Every answer carries the whole view
//! it began on, including the original deadline and Settings operation.
use super::background_policy::{BackgroundPrompt, BackgroundSettingsCall};
use super::*;
use seeddesk_core::background_portal::{BackgroundSettingsOperation, RegisteredPrincipalId};

static BACKGROUND_CATALOG: seeddesk_locale::messages::Catalog =
    seeddesk_locale::messages::Catalog::new(
        "background",
        include_str!("../background_locale/en.json"),
        include_str!("../background_locale/de.json"),
    )
    .with_translations(&[
        ("fr", include_str!("../background_locale/fr.json")),
        ("es", include_str!("../background_locale/es.json")),
        ("pt_BR", include_str!("../background_locale/pt_BR.json")),
        ("it", include_str!("../background_locale/it.json")),
        ("nl", include_str!("../background_locale/nl.json")),
        ("pl", include_str!("../background_locale/pl.json")),
        ("ru", include_str!("../background_locale/ru.json")),
        ("uk", include_str!("../background_locale/uk.json")),
        ("tr", include_str!("../background_locale/tr.json")),
        ("zh_CN", include_str!("../background_locale/zh_CN.json")),
        ("ko", include_str!("../background_locale/ko.json")),
        ("ja", include_str!("../background_locale/ja.json")),
    ]);
fn background_text(key: &'static str) -> &'static str {
    BACKGROUND_CATALOG.static_text(locale_preferences().language, key)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BackgroundConsentPurpose {
    Application(BackgroundPrompt),
    Settings {
        call: BackgroundSettingsCall,
        operation: BackgroundSettingsOperation,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BackgroundConsentView {
    pub purpose: BackgroundConsentPurpose,
    pub principal: RegisteredPrincipalId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackgroundConsentChoice {
    DenyOnce,
    RememberBlock,
    AllowOnce,
    RememberAllow,
    ConfirmChange,
    CancelChange,
}

impl BackgroundConsentChoice {
    pub(super) fn action_id(self) -> &'static str {
        match self {
            Self::DenyOnce => "background.deny-once",
            Self::RememberBlock => "background.remember-block",
            Self::AllowOnce => "background.allow-once",
            Self::RememberAllow => "background.remember-allow",
            Self::ConfirmChange => "background.confirm-change",
            Self::CancelChange => "background.cancel-change",
        }
    }
}

pub(super) const BACKGROUND_CONSENT_DRAW: WidgetSite = widget_site!(Draw);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackgroundConsentTarget {
    Answer(BackgroundConsentChoice),
    ScrollUp,
    ScrollDown,
}
impl BackgroundConsentTarget {
    fn action_id(self) -> &'static str {
        match self {
            Self::Answer(choice) => choice.action_id(),
            Self::ScrollUp => "background.scroll-up",
            Self::ScrollDown => "background.scroll-down",
        }
    }
}

pub(super) type BackgroundConsentButton = WrappedConsentButton<BackgroundConsentTarget>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct BackgroundConsentLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) explanation: Rect,
    title: String,
    lines: Vec<CameraConsentLine>,
    pub(super) buttons: Vec<BackgroundConsentButton>,
    pub(super) view: BackgroundConsentView,
    scroll: i32,
    max_scroll: i32,
    scroll_step: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldBackgroundAnswer {
    target: BackgroundConsentTarget,
    rectangle: Rect,
    view: BackgroundConsentView,
}

thread_local! {
    static BACKGROUND_HELD: RefCell<Option<HeldBackgroundAnswer>> = const { RefCell::new(None) };
    // Unfinished gestures and viewport placement never migrate as authority.
    static BACKGROUND_PRESENTATION: RefCell<Option<(BackgroundConsentView, Rect, i32)>> = const { RefCell::new(None) };
}

pub(super) fn reset_background_consent_press() {
    BACKGROUND_HELD.with(|held| *held.borrow_mut() = None);
}

pub(super) fn background_consent_is_pending(state: &DesktopState) -> bool {
    !background_consent_views(state).is_empty()
}

pub(super) fn background_consent_shown(state: &DesktopState) -> bool {
    ModalLayer::BackgroundConsent.is_shown(state)
}

fn background_choices(view: &BackgroundConsentView) -> &'static [BackgroundConsentChoice] {
    use BackgroundConsentChoice::*;
    match view.purpose {
        BackgroundConsentPurpose::Application(_) => {
            &[DenyOnce, AllowOnce, RememberBlock, RememberAllow]
        }
        BackgroundConsentPurpose::Settings { .. } => &[CancelChange, ConfirmChange],
    }
}

pub(super) fn background_choice_label(
    view: &BackgroundConsentView,
    choice: BackgroundConsentChoice,
) -> &'static str {
    use BackgroundConsentChoice::*;
    let with_startup = matches!(&view.purpose, BackgroundConsentPurpose::Application(prompt)
        if prompt.startup_requested && prompt.startup_available);
    match choice {
        DenyOnce => background_text("Don't allow this time"),
        RememberBlock => background_text("Always block"),
        AllowOnce if with_startup => background_text("Allow this time and enable login startup"),
        RememberAllow if with_startup => background_text("Always allow and enable login startup"),
        AllowOnce => background_text("Allow this time"),
        RememberAllow => background_text("Always allow"),
        CancelChange => background_text("Keep as it is"),
        ConfirmChange
            if matches!(
                &view.purpose,
                BackgroundConsentPurpose::Settings {
                    operation: BackgroundSettingsOperation::SetStartup { enabled: true, .. },
                    ..
                }
            ) =>
        {
            background_text("Start a separate instance at next login")
        }
        ConfirmChange => background_text("Confirm change"),
    }
}

pub(super) fn background_consent_node_grants(node: &WidgetInventoryNode) -> bool {
    node.role == "button"
        && !node.control_id.as_deref().is_some_and(|id| {
            [
                BackgroundConsentTarget::Answer(BackgroundConsentChoice::DenyOnce),
                BackgroundConsentTarget::Answer(BackgroundConsentChoice::RememberBlock),
                BackgroundConsentTarget::Answer(BackgroundConsentChoice::CancelChange),
                BackgroundConsentTarget::ScrollUp,
                BackgroundConsentTarget::ScrollDown,
            ]
            .into_iter()
            .any(|target| target.action_id() == id)
        })
}

fn background_words(view: &BackgroundConsentView, waiting: usize) -> Vec<(String, bool)> {
    let mut words = vec![
        (view.principal.as_str().to_owned(), true),
        (background_text("Background permission is cooperative. Revoking it does not stop or freeze an unrestricted app.").to_owned(), false),
    ];
    match &view.purpose {
        BackgroundConsentPurpose::Application(prompt) => {
            words.push((
                background_text("This app wants to keep working in the background.").to_owned(),
                false,
            ));
            if let Some(reason) = &prompt.reason {
                words.push((
                    background_text("Reason given by the app:").to_owned(),
                    false,
                ));
                words.push((reason.clone(), true));
            }
            if prompt.startup_requested {
                words.push((background_text(if prompt.startup_available {
                    "Allowing also enables this app to start at login."
                } else {
                    "Login startup is unavailable for this request and will not be enabled. Background access can be allowed independently."
                }).to_owned(), false));
            }
            if prompt.startup_will_disable {
                words.push((
                    background_text("This change will disable this app's existing login startup.")
                        .to_owned(),
                    false,
                ));
            }
        }
        BackgroundConsentPurpose::Settings { operation, .. } => {
            let text = match operation {
                BackgroundSettingsOperation::Snapshot => "No change requested.",
                BackgroundSettingsOperation::Revoke { .. } => "Block background access and disable this app's login startup?",
                BackgroundSettingsOperation::Forget { .. } => "Forget the remembered background choice and remove this app's login startup?",
                BackgroundSettingsOperation::RemoveStartup { .. } => "Remove this app's login startup?",
                BackgroundSettingsOperation::SetStartup { enabled: false, .. } => "Disable this app's login startup?",
                BackgroundSettingsOperation::SetStartup { enabled: true, .. } => "Start a separate instance at next login. This may start another copy even when a running instance cannot be detected.",
            };
            words.push((background_text(text).to_owned(), false));
        }
    }
    if waiting != 0 {
        words.push((
            BACKGROUND_CATALOG
                .plural(
                    locale_preferences().language,
                    "waiting",
                    u64::try_from(waiting).unwrap_or(u64::MAX),
                    &[(
                        "count",
                        &locale_preferences().number_text(&waiting.to_string(), true),
                    )],
                )
                .expect("validated Background plural"),
            false,
        ));
    }
    words
}

pub(super) fn background_consent_layout(state: &DesktopState) -> Option<BackgroundConsentLayout> {
    if !background_consent_shown(state) {
        reset_background_consent_press();
        forget_consent_arrival(ConsentPanel::Background);
        return None;
    }
    let views = background_consent_views(state);
    let view = views.first()?.clone();
    let saved = BACKGROUND_PRESENTATION.with(|slot| slot.borrow().clone());
    let output = sticky_consent_output(
        state,
        saved
            .as_ref()
            .filter(|(old, _, _)| old == &view)
            .map(|(_, bounds, _)| *bounds),
    );
    let bounds = *state.outputs.get(output)?;
    let scroll = saved
        .filter(|(old, old_bounds, _)| old == &view && *old_bounds == bounds)
        .map_or(0, |(_, _, scroll)| scroll);
    let layout = background_layout_for_view(output, bounds, view.clone(), views.len() - 1, scroll);
    BACKGROUND_PRESENTATION.with(|slot| *slot.borrow_mut() = Some((view, bounds, layout.scroll)));
    Some(layout)
}

/// Content scrolls inside the panel. Every answer is wrapped at its actual
/// width; partially clipped answers cannot be pressed or offered to the ring.
/// Fixed scroll buttons let the ring reach every answer on a small output.
fn background_layout_for_view(
    output: usize,
    bounds: Rect,
    view: BackgroundConsentView,
    waiting: usize,
    scroll: i32,
) -> BackgroundConsentLayout {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let mut builder = ConsentLayoutBuilder::new(
        bounds,
        560,
        PORTAL_PANEL_INSET,
        PORTAL_PANEL_PADDING,
        PORTAL_PICKER_GAP,
        2,
    );
    let header = heading_font().line_height + builder.padding + 8;
    for (text, bright) in background_words(&view, waiting) {
        // The authority bounds reason and identity. One line per scalar is
        // enough even at a one-glyph viewport, without truncating the text.
        builder.push_wrapped_lines(body_font(), &text, None, bright, 6);
    }
    builder.push_wrapped_buttons(background_choices(&view).iter().map(|&choice| {
        (
            BackgroundConsentTarget::Answer(choice),
            background_choice_label(&view, choice),
        )
    }));
    let placed = builder.finish_scrollable(
        header,
        scroll,
        1,
        (
            BackgroundConsentTarget::ScrollUp,
            background_text("Scroll up"),
        ),
        (
            BackgroundConsentTarget::ScrollDown,
            background_text("Scroll down"),
        ),
    );
    BackgroundConsentLayout {
        output,
        panel: placed.panel,
        explanation: placed.viewport,
        title: background_text(match view.purpose {
            BackgroundConsentPurpose::Application(_) => "Allow background activity?",
            BackgroundConsentPurpose::Settings { .. } => "Change background access?",
        })
        .to_owned(),
        lines: placed.lines,
        buttons: placed.buttons,
        view,
        scroll: placed.scroll,
        max_scroll: placed.max_scroll,
        scroll_step: placed.scroll_step,
    }
}

pub(super) fn push_background_consent(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(layout) = background_consent_layout(state) else {
        return;
    };
    let mut painter = ConsentPainter::begin(elements, state, layout.output, layout.panel);
    painter.title(layout.explanation, &layout.title, true);
    painter.lines(
        layout.explanation.x,
        &layout.lines,
        Some(layout.explanation),
        false,
    );
    let held = BACKGROUND_HELD.with(|held| held.borrow().clone());
    let settling = consent_settling(state);
    painter.wrapped_buttons(
        state.pointer,
        &layout.buttons,
        |_| settling,
        |button| {
            held.as_ref().is_some_and(|held| {
                held.view == layout.view
                    && held.rectangle == button.rectangle
                    && held.target == button.target
            })
        },
    );
}

fn background_held_is_current(
    held: &HeldBackgroundAnswer,
    layout: &BackgroundConsentLayout,
    pointer: Point,
) -> bool {
    held.view == layout.view
        && layout.buttons.iter().any(|button| {
            button.target == held.target
                && button.rectangle == held.rectangle
                && button.rectangle.contains(pointer)
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BackgroundConsentHold(HeldBackgroundAnswer);

pub(super) fn background_consent_hold_identity(
    state: &DesktopState,
    node: &WidgetInventoryNode,
) -> Option<BackgroundConsentHold> {
    let layout = background_consent_layout(state)?;
    let button = layout.buttons.iter().find(|button| {
        node.sources.first() == Some(&BACKGROUND_CONSENT_DRAW.source())
            && node.control_id.as_deref() == Some(button.target.action_id())
            && node.region == WidgetRegion::logical(button.rectangle)
    })?;
    Some(BackgroundConsentHold(HeldBackgroundAnswer {
        target: button.target,
        rectangle: button.rectangle,
        view: layout.view,
    }))
}

pub(super) fn background_consent_hold_current(
    state: &DesktopState,
    hold: &BackgroundConsentHold,
) -> bool {
    background_consent_layout(state).is_some_and(|layout| {
        let rectangle = hold.0.rectangle;
        background_held_is_current(
            &hold.0,
            &layout,
            Point {
                x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
                y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
            },
        )
    })
}

pub(super) fn background_consent_pointer_button(
    state: &mut DesktopState,
    button: u32,
    edge: DesktopPointerButtonState,
) -> DesktopAction {
    let Some((held, layout)) = consent_pointer_release(
        state,
        button,
        edge,
        &BACKGROUND_HELD,
        background_consent_layout,
        reset_background_consent_press,
        |layout, pointer| {
            let target = layout
                .buttons
                .iter()
                .find(|b| b.rectangle.contains(pointer))?;
            Some(HeldBackgroundAnswer {
                target: target.target,
                rectangle: target.rectangle,
                view: layout.view.clone(),
            })
        },
        background_held_is_current,
    ) else {
        return DesktopAction::None;
    };
    match held.target {
        BackgroundConsentTarget::Answer(choice) => {
            decide_background_consent(state, &held.view, choice, true)
        }
        BackgroundConsentTarget::ScrollUp => {
            background_scroll_layout(&layout, -1);
            DesktopAction::None
        }
        BackgroundConsentTarget::ScrollDown => {
            background_scroll_layout(&layout, 1);
            DesktopAction::None
        }
    }
}

fn background_scroll_layout(layout: &BackgroundConsentLayout, direction: i32) {
    reset_background_consent_press();
    // Overlap a line and the largest answer so a button cannot straddle every
    // page without ever becoming fully visible.
    let step = layout.scroll_step;
    BACKGROUND_PRESENTATION.with(|slot| {
        let mut saved = slot.borrow_mut();
        let Some((view, _, scroll)) = &mut *saved else {
            return;
        };
        if view == &layout.view {
            *scroll = (*scroll + direction * step).clamp(0, layout.max_scroll);
        }
    });
}

pub(super) fn background_consent_scroll(state: &mut DesktopState, vertical: f64) -> bool {
    let Some(layout) = background_consent_layout(state) else {
        return false;
    };
    if let Some(direction) = consent_scroll_direction(vertical) {
        background_scroll_layout(&layout, direction);
    }
    true
}

pub(super) fn background_consent_key(state: &mut DesktopState, key: &KeyPress) -> DesktopAction {
    if key.state != ShortcutKeyState::Pressed {
        return DesktopAction::None;
    }
    let Some(layout) = background_consent_layout(state) else {
        return DesktopAction::None;
    };
    if key.evdev_code == ESCAPE_EVDEV_CODE {
        reset_background_consent_press();
        let choice = match layout.view.purpose {
            BackgroundConsentPurpose::Application(_) => BackgroundConsentChoice::DenyOnce,
            BackgroundConsentPurpose::Settings { .. } => BackgroundConsentChoice::CancelChange,
        };
        return decide_background_consent(state, &layout.view, choice, true);
    }
    if let Some(direction) = consent_scroll_key_direction(key.evdev_code) {
        background_scroll_layout(&layout, direction);
    }
    DesktopAction::None
}

pub(super) fn background_consent_widget_nodes(
    state: &DesktopState,
    output: Rect,
) -> Option<Vec<WidgetNode>> {
    let layout = background_consent_layout(state)?;
    let button_hit = layout
        .buttons
        .iter()
        .find(|button| button.rectangle.contains(state.pointer))
        .map(|button| {
            (
                button.lines.join(" "),
                !consent_settling(state),
                button.rectangle,
            )
        });
    Some(consent_widget_nodes(
        ConsentWidgetView {
            draw: BACKGROUND_CONSENT_DRAW.source(),
            hit: widget_source!(HitTest),
            overlay: background_text("Background request"),
            dialog: layout.title,
            output,
            panel: layout.panel,
            text_area: layout.explanation,
            lines: &layout.lines,
            filter_text: true,
        },
        state.pointer,
        button_hit,
        None,
    ))
}

pub(super) fn background_consent_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    if node.sources.first() != Some(&BACKGROUND_CONSENT_DRAW.source()) {
        return None;
    }
    let layout = background_consent_layout(state)?;
    consent_dialog_control_id(
        node,
        layout.panel,
        "background.consent",
        layout
            .buttons
            .iter()
            .map(|b| (b.rectangle, b.target.action_id())),
    )
}

#[cfg(test)]
#[path = "background_consent_tests.rs"]
mod tests;
