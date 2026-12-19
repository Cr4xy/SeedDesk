//! Local protected consent for the launcher's exact pending authority record.
//! Shared shell skins, text geometry/editor and composition own the controls.
use super::dynamic_launcher_service::{self as service, ConsentView};
use super::*;
use crate::dynamic_launcher::authority::MAX_NAME_BYTES;
use seeddesk_ui::appearance::skin;

pub(super) const LAUNCHER_CONSENT_DRAW: WidgetSite = widget_site!(Draw);
static WORDS: seeddesk_locale::messages::Catalog = seeddesk_locale::messages::Catalog::new(
    "dynamic-launcher",
    include_str!("../dynamic_launcher_locale/en.json"),
    include_str!("../dynamic_launcher_locale/de.json"),
)
.with_translations(&[
    ("fr", include_str!("../dynamic_launcher_locale/fr.json")),
    ("es", include_str!("../dynamic_launcher_locale/es.json")),
    (
        "pt_BR",
        include_str!("../dynamic_launcher_locale/pt_BR.json"),
    ),
    ("it", include_str!("../dynamic_launcher_locale/it.json")),
    ("nl", include_str!("../dynamic_launcher_locale/nl.json")),
    ("pl", include_str!("../dynamic_launcher_locale/pl.json")),
    ("ru", include_str!("../dynamic_launcher_locale/ru.json")),
    ("uk", include_str!("../dynamic_launcher_locale/uk.json")),
    ("tr", include_str!("../dynamic_launcher_locale/tr.json")),
    (
        "zh_CN",
        include_str!("../dynamic_launcher_locale/zh_CN.json"),
    ),
    ("ko", include_str!("../dynamic_launcher_locale/ko.json")),
    ("ja", include_str!("../dynamic_launcher_locale/ja.json")),
]);
fn words(key: &'static str) -> &'static str {
    WORDS.static_text(locale_preferences().language, key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LauncherConsentTarget {
    Cancel,
    Create,
    Name,
    Up,
    Down,
}
impl LauncherConsentTarget {
    fn id(self) -> &'static str {
        match self {
            Self::Cancel => "launcher.cancel",
            Self::Create => "launcher.create",
            Self::Name => "launcher.name",
            Self::Up => "launcher.up",
            Self::Down => "launcher.down",
        }
    }
    fn label(self) -> &'static str {
        words(match self {
            Self::Cancel => "cancel",
            Self::Create => "create",
            Self::Name => "name",
            Self::Up => "up",
            Self::Down => "down",
        })
    }
}
pub(super) type ConsentButton = WrappedConsentButton<LauncherConsentTarget>;
pub(super) struct ConsentLayout {
    pub output: usize,
    pub panel: Rect,
    pub viewport: Rect,
    pub field: Option<Rect>,
    icon: Option<Rect>,
    pub buttons: Vec<ConsentButton>,
    pub view: ConsentView,
    lines: Vec<CameraConsentLine>,
    title: &'static str,
    scroll: i32,
    max_scroll: i32,
    step: i32,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct LauncherConsentHold {
    view: ConsentView,
    name: String,
    target: LauncherConsentTarget,
    rectangle: Rect,
    title: &'static str,
}
impl std::fmt::Debug for LauncherConsentHold {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LauncherConsentHold(<redacted>)")
    }
}
struct Presentation {
    view: ConsentView,
    editor: Editor,
    identity: u64,
    output: usize,
    scroll: i32,
    cache: Option<(Rect, &'static str, i32, Rc<ConsentLayout>)>,
    picture: Option<(u32, Rc<ProgramPicture>)>,
    paste: Option<(u64, Editor)>,
    dragging: bool,
}
thread_local! {
    static PRESENTATION: RefCell<Option<Presentation>> = const { RefCell::new(None) };
    static HELD: RefCell<Option<LauncherConsentHold>> = const { RefCell::new(None) };
    static NEXT_FIELD: Cell<u64> = const { Cell::new(0) };
}
pub(super) fn reset_launcher_consent_press() {
    HELD.with(|held| *held.borrow_mut() = None);
    PRESENTATION.with(|ui| {
        if let Some(ui) = ui.borrow_mut().as_mut() {
            ui.dragging = false;
        }
    });
}
pub(super) fn launcher_consent_pending() -> bool {
    !service::consent_views().is_empty()
}
pub(super) fn launcher_consent_shown(state: &DesktopState) -> bool {
    ModalLayer::LauncherConsent.is_shown(state)
}
pub(super) fn launcher_consent_layout(state: &DesktopState) -> Option<Rc<ConsentLayout>> {
    if !launcher_consent_shown(state) {
        if !launcher_consent_pending() {
            PRESENTATION.with(|ui| *ui.borrow_mut() = None);
        }
        reset_launcher_consent_press();
        forget_consent_arrival(ConsentPanel::Launcher);
        return None;
    }
    let view = service::consent_views().into_iter().next()?;
    if state.outputs.is_empty() {
        return None;
    }
    PRESENTATION.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_none_or(|ui| ui.view != view) {
            let output = consent_output_for_pointer(state);
            let identity = NEXT_FIELD.with(|next| {
                let value = next.get().checked_add(1)?;
                next.set(value);
                Some(value)
            })?;
            *slot = Some(Presentation {
                editor: Editor::with_text(view.prompt.request.presentation.name.clone()),
                view: view.clone(),
                identity,
                output,
                scroll: 0,
                cache: None,
                picture: None,
                paste: None,
                dragging: false,
            });
            HELD.with(|held| *held.borrow_mut() = None);
        }
        let ui = slot.as_mut()?;
        ui.output = ui.output.min(state.outputs.len() - 1);
        let bounds = state.outputs[ui.output];
        let title = words("title");
        if let Some((old_bounds, old_title, old_scroll, layout)) = &ui.cache {
            if *old_bounds == bounds && *old_title == title && *old_scroll == ui.scroll {
                return Some(Rc::clone(layout));
            }
        }
        let layout = Rc::new(layout(ui.output, bounds, view, ui.scroll));
        ui.scroll = layout.scroll;
        ui.cache = Some((bounds, title, ui.scroll, Rc::clone(&layout)));
        Some(layout)
    })
}
fn layout(output: usize, bounds: Rect, view: ConsentView, scroll: i32) -> ConsentLayout {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let mut builder = ConsentLayoutBuilder::new(bounds, 560, 16, 16, 8, 1);
    for (font, text, bright) in [
        (heading_font(), words("title"), true),
        (body_font(), words("requester"), false),
        (body_font(), view.requester.as_str(), true),
        (body_font(), view.namespace.as_str(), true),
        (body_font(), words("explanation"), false),
    ] {
        builder.push_wrapped_lines(font, text, None, bright, 8);
    }
    let icon_side = 40.min(builder.content_width);
    let image = builder.reserve_box(icon_side, icon_side, 8);
    builder.push_wrapped_lines(body_font(), words("name"), Some(128), false, 0);
    let name = builder.reserve_box(builder.content_width, body_font().line_height + 14, 12);
    builder.push_wrapped_buttons(
        [LauncherConsentTarget::Cancel, LauncherConsentTarget::Create]
            .into_iter()
            .map(|target| (target, target.label())),
    );
    let top_inset = builder.padding;
    let placed = builder.finish_scrollable(
        top_inset,
        scroll,
        name.height,
        (LauncherConsentTarget::Up, LauncherConsentTarget::Up.label()),
        (
            LauncherConsentTarget::Down,
            LauncherConsentTarget::Down.label(),
        ),
    );
    ConsentLayout {
        output,
        panel: placed.panel,
        viewport: placed.viewport,
        field: placed.place_in_viewport(name),
        icon: placed.place_in_viewport(image),
        buttons: placed.buttons,
        view,
        lines: placed.lines,
        title: words("title"),
        scroll: placed.scroll,
        max_scroll: placed.max_scroll,
        step: placed.scroll_step,
    }
}
/// Which launcher question is shown: a new one, or one whose request
/// changed, is a new presentation.
pub(super) fn launcher_consent_identity(state: &DesktopState) -> Option<u64> {
    launcher_consent_layout(state)?;
    PRESENTATION.with(|ui| ui.borrow().as_ref().map(|ui| ui.identity))
}
pub(super) fn launcher_name_editor() -> Option<(u64, Editor)> {
    PRESENTATION.with(|ui| {
        ui.borrow()
            .as_ref()
            .map(|ui| (ui.identity, ui.editor.clone()))
    })
}
pub(super) fn update_launcher_name(update: impl FnOnce(&mut Editor)) {
    PRESENTATION.with(|ui| {
        if let Some(ui) = ui.borrow_mut().as_mut() {
            let mut next = ui.editor.clone();
            update(&mut next);
            if next.text().len() <= MAX_NAME_BYTES && !next.text().chars().any(char::is_control) {
                if next != ui.editor {
                    ui.paste = None;
                }
                ui.editor = next;
            }
        }
    });
}
fn text_rect(field: Rect) -> Rect {
    Rect {
        x: field.x + 7,
        y: field.y + 7,
        width: (field.width - 16).max(1),
        height: body_font().line_height,
    }
}
pub(super) fn launcher_name_geometry(editor: &Editor, field: Rect) -> ShellTextGeometry {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let preedit = launcher_name_preedit_for(editor);
    let target = launcher_name_preedit_target_for(editor);
    let text = text_rect(field);
    ShellTextGeometry::composing(
        body_font(),
        editor.text(),
        editor.caret_position(),
        editor.selection(),
        preedit.as_ref().zip(target),
        text,
        Rect { width: 2, ..text },
    )
}
pub(super) fn launcher_name_field(state: &DesktopState) -> Option<(u64, Editor, usize, Rect)> {
    if InteractionRoute::of(state).keyboard() != InteractionOwner::PortalConsent
        || generation_state(state).shell_focus.is_some()
    {
        return None;
    }
    let layout = launcher_consent_layout(state)?;
    if !layout.view.prompt.request.editable_name {
        return None;
    }
    let (identity, editor) = launcher_name_editor()?;
    Some((identity, editor, layout.output, layout.field?))
}
fn hold(
    layout: &ConsentLayout,
    target: LauncherConsentTarget,
    rectangle: Rect,
) -> Option<LauncherConsentHold> {
    let name = launcher_name_editor()?.1.text().to_owned();
    if target == LauncherConsentTarget::Create && name.trim().is_empty() {
        return None;
    }
    Some(LauncherConsentHold {
        view: layout.view.clone(),
        name,
        target,
        rectangle,
        title: layout.title,
    })
}
pub(super) fn launcher_consent_hold_identity(
    state: &DesktopState,
    node: &WidgetInventoryNode,
) -> Option<LauncherConsentHold> {
    if node.sources.first() != Some(&LAUNCHER_CONSENT_DRAW.source()) {
        return None;
    }
    let layout = launcher_consent_layout(state)?;
    let button = layout.buttons.iter().find(|button| {
        node.control_id.as_deref() == Some(button.target.id())
            && node.region == WidgetRegion::logical(button.rectangle)
    })?;
    hold(&layout, button.target, button.rectangle)
}
fn hold_current(layout: &ConsentLayout, held: &LauncherConsentHold) -> bool {
    layout
        .buttons
        .iter()
        .any(|button| hold(layout, button.target, button.rectangle).as_ref() == Some(held))
}
pub(super) fn launcher_consent_hold_current(
    state: &DesktopState,
    held: &LauncherConsentHold,
) -> bool {
    launcher_consent_layout(state).is_some_and(|layout| hold_current(&layout, held))
}
pub(super) fn launcher_consent_node_grants(node: &WidgetInventoryNode) -> bool {
    node.role == "button" && node.control_id.as_deref() == Some(LauncherConsentTarget::Create.id())
}
fn scroll(layout: &ConsentLayout, direction: i32) {
    reset_launcher_consent_press();
    cancel_shell_composition();
    PRESENTATION.with(|ui| {
        if let Some(ui) = ui.borrow_mut().as_mut() {
            ui.scroll = (layout.scroll + direction * layout.step).clamp(0, layout.max_scroll);
            ui.cache = None;
        }
    });
}
pub(super) fn launcher_consent_scroll(state: &DesktopState, vertical: f64) -> bool {
    let Some(layout) = launcher_consent_layout(state) else {
        return false;
    };
    if let Some(direction) = consent_scroll_direction(vertical) {
        scroll(&layout, direction);
    }
    true
}
pub(super) fn push_launcher_consent(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(layout) = launcher_consent_layout(state) else {
        return;
    };
    let mut painter = ConsentPainter::begin(elements, state, layout.output, layout.panel);
    painter.lines(
        layout.viewport.x,
        &layout.lines,
        Some(layout.viewport),
        true,
    );
    let grid = painter.grid;
    let theme = Arc::clone(&painter.theme);
    if let Some(rectangle) = layout.icon {
        let size = u32::try_from(grid.device_offset(rectangle.width))
            .unwrap_or(32)
            .clamp(1, 64);
        let picture = PRESENTATION.with(|ui| {
            let mut ui = ui.borrow_mut();
            let ui = ui.as_mut()?;
            if ui
                .picture
                .as_ref()
                .is_none_or(|(previous, _)| *previous != size)
            {
                ui.picture = Some((
                    size,
                    Rc::new(ProgramPicture {
                        size,
                        runs: picture_runs(&layout.view.bitmap.fitted(size)),
                        image: OnceCell::new(),
                    }),
                ));
            }
            Some(Rc::clone(&ui.picture.as_ref()?.1))
        });
        if let Some(picture) = picture {
            push_device_picture(painter.elements, grid, rectangle, &picture, 100);
        }
    }
    if let Some(field) = layout.field {
        let look = field_look();
        let start = painter.elements.len();
        skin::field(
            &mut ScenePainter::solids(painter.elements, grid),
            &theme,
            area(field),
            &look,
            skin::State::REST,
        );
        if let Some((_, editor)) = launcher_name_editor() {
            let geometry = launcher_name_geometry(&editor, field);
            for rectangle in &geometry.selection {
                skin::field::selection(
                    &mut ScenePainter::solids(painter.elements, grid),
                    &theme,
                    area(*rectangle),
                    &look,
                );
            }
            geometry.paint(painter.elements, grid, body_font(), text_rgba());
            for rectangle in &geometry.preedit {
                skin::field::caret(
                    &mut ScenePainter::solids(painter.elements, grid),
                    &theme,
                    area(Rect {
                        y: rectangle.bottom() - 1,
                        height: 1,
                        ..*rectangle
                    }),
                    &look,
                );
            }
            if layout.view.prompt.request.editable_name {
                if let Some(caret) = geometry.caret {
                    skin::field::caret(
                        &mut ScenePainter::solids(painter.elements, grid),
                        &theme,
                        area(caret),
                        &look,
                    );
                }
            }
        }
        clip_elements_from(painter.elements, start, &[field]);
    }
    let held = HELD.with(|held| held.borrow().clone());
    let settling = consent_settling(state);
    painter.wrapped_buttons(
        state.pointer,
        &layout.buttons,
        |button| {
            settling
                || (button.target == LauncherConsentTarget::Create
                    && hold(&layout, button.target, button.rectangle).is_none())
        },
        |button| {
            held.as_ref().is_some_and(|held| {
                hold(&layout, button.target, button.rectangle).as_ref() == Some(held)
            })
        },
    );
}
pub(super) fn launcher_consent_pointer(
    state: &mut DesktopState,
    button: u32,
    edge: DesktopPointerButtonState,
) -> DesktopAction {
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    if edge != DesktopPointerButtonState::Pressed {
        PRESENTATION.with(|ui| {
            if let Some(ui) = ui.borrow_mut().as_mut() {
                ui.dragging = false;
            }
        });
    }
    let Some((held, layout)) = consent_pointer_release(
        state,
        button,
        edge,
        &HELD,
        launcher_consent_layout,
        reset_launcher_consent_press,
        |layout, pointer| {
            let held = layout
                .buttons
                .iter()
                .find(|b| b.rectangle.contains(pointer))
                .and_then(|b| hold(layout, b.target, b.rectangle));
            if layout.view.prompt.request.editable_name {
                if let Some(field) = layout.field.filter(|field| field.contains(pointer)) {
                    cancel_shell_composition();
                    if let Some((_, editor)) = launcher_name_editor() {
                        let caret = launcher_name_geometry(&editor, field).hit_test(pointer.x);
                        update_launcher_name(|editor| editor.place_caret_position(caret, false));
                    }
                    PRESENTATION.with(|ui| {
                        if let Some(ui) = ui.borrow_mut().as_mut() {
                            ui.dragging = true;
                        }
                    });
                }
            }
            held
        },
        |held, layout, pointer| held.rectangle.contains(pointer) && hold_current(layout, held),
    ) else {
        return DesktopAction::None;
    };
    match held.target {
        LauncherConsentTarget::Up => {
            scroll(&layout, -1);
            DesktopAction::None
        }
        LauncherConsentTarget::Down => {
            scroll(&layout, 1);
            DesktopAction::None
        }
        LauncherConsentTarget::Create | LauncherConsentTarget::Cancel => service::decide_consent(
            state,
            &held.view,
            held.name,
            held.target == LauncherConsentTarget::Create,
            true,
        ),
        LauncherConsentTarget::Name => DesktopAction::None,
    }
}
pub(super) fn launcher_name_motion(state: &DesktopState) {
    if !PRESENTATION.with(|ui| ui.borrow().as_ref().is_some_and(|ui| ui.dragging)) {
        return;
    }
    if let Some((_, editor, _, field)) = launcher_name_field(state) {
        let caret = launcher_name_geometry(&editor, field).hit_test(state.pointer.x);
        cancel_shell_composition();
        update_launcher_name(|editor| editor.place_caret_position(caret, true));
    }
}
pub(super) fn launcher_consent_key(state: &mut DesktopState, key: KeyPress) -> DesktopAction {
    let Some(layout) = launcher_consent_layout(state) else {
        return DesktopAction::None;
    };
    if key.evdev_code == ESCAPE_EVDEV_CODE {
        return service::decide_consent(
            state,
            &layout.view,
            launcher_name_editor()
                .map(|(_, e)| e.text().into())
                .unwrap_or_default(),
            false,
            true,
        );
    }
    if key.evdev_code == TAB_EVDEV_CODE {
        begin_shell_focus(state);
        return DesktopAction::None;
    }
    if layout.view.prompt.request.editable_name && layout.field.is_some() {
        if let Some(command) = desktop_text_field_command(key) {
            match command {
                TextFieldCommand::Edit(edit) => {
                    cancel_shell_composition();
                    if let TextFieldEdit::Move {
                        direction,
                        word: false,
                        extend,
                    } = edit
                    {
                        if let Some((_, editor)) = launcher_name_editor() {
                            let caret = shell_text_visual_move(
                                &editor,
                                direction == seeddesk_ui::text_edit::TextDirection::Forward,
                                extend,
                            );
                            update_launcher_name(|editor| {
                                editor.place_caret_position(caret, extend)
                            });
                        }
                    } else {
                        update_launcher_name(|editor| editor.apply(edit));
                    }
                }
                TextFieldCommand::Copy | TextFieldCommand::Cut => {
                    let Some((_, editor)) = launcher_name_editor() else {
                        return DesktopAction::None;
                    };
                    let text = editor.selected_text().unwrap_or(editor.text()).to_owned();
                    if command == TextFieldCommand::Cut {
                        cancel_shell_composition();
                        update_launcher_name(|editor| {
                            if !editor.delete_selection() {
                                editor.clear();
                            }
                        });
                    }
                    return copy_text_action(text);
                }
                TextFieldCommand::Paste => {
                    cancel_shell_composition();
                    let request = NEXT_CLIPBOARD_REQUEST.with(|next| {
                        let request = next.get();
                        next.set(request.checked_add(1)?);
                        Some(request)
                    });
                    if let Some(request) = request {
                        PRESENTATION.with(|ui| {
                            if let Some(ui) = ui.borrow_mut().as_mut() {
                                ui.paste = Some((request, ui.editor.clone()));
                            }
                        });
                        return DesktopAction::ReadClipboard {
                            request,
                            mime_types: PLAIN_TEXT_MIME_TYPES
                                .iter()
                                .map(|mime| (*mime).to_owned())
                                .collect(),
                        };
                    }
                }
                TextFieldCommand::Undo | TextFieldCommand::Redo => {}
            }
            return DesktopAction::None;
        }
        if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.logo {
            if let Some(typed) = key.text.filter(|c| !c.is_control()) {
                cancel_shell_composition();
                update_launcher_name(|editor| editor.insert(typed));
                return DesktopAction::None;
            }
        }
    }
    if let Some(direction) = consent_scroll_key_direction(key.evdev_code) {
        scroll(&layout, direction);
    }
    DesktopAction::None
}
pub(super) fn accept_launcher_name_paste(
    state: &DesktopState,
    request: u64,
    content: Option<&ClipboardText>,
) -> bool {
    let owned = PRESENTATION.with(|ui| {
        ui.borrow()
            .as_ref()
            .is_some_and(|ui| ui.paste.as_ref().is_some_and(|(id, _)| *id == request))
    });
    if !owned {
        return false;
    }
    let pending = PRESENTATION.with(|ui| ui.borrow_mut().as_mut().and_then(|ui| ui.paste.take()));
    if launcher_name_field(state).is_some() {
        if let Some((_, expected)) = pending {
            if launcher_name_editor().is_some_and(|(_, editor)| editor == expected) {
                if let Some(content) = content.filter(|content| {
                    expected.text().len() - expected.selection().map_or(0, |range| range.len())
                        + content.text.len()
                        <= MAX_NAME_BYTES
                        && !content.text.chars().any(char::is_control)
                }) {
                    cancel_shell_composition();
                    update_launcher_name(|editor| {
                        let _ = editor.try_insert_str(&content.text);
                    });
                }
            }
        }
    }
    true
}
pub(super) fn launcher_consent_nodes(
    state: &DesktopState,
    output: Rect,
) -> Option<Vec<WidgetNode>> {
    let layout = launcher_consent_layout(state)?;
    let draw = LAUNCHER_CONSENT_DRAW.source();
    let button_hit = layout
        .buttons
        .iter()
        .find(|button| button.rectangle.contains(state.pointer))
        .map(|button| {
            (
                button.lines.join(" "),
                !consent_settling(state)
                    && (button.target != LauncherConsentTarget::Create
                        || hold(&layout, button.target, button.rectangle).is_some()),
                button.rectangle,
            )
        });
    let field_hit = layout
        .field
        .filter(|field| field.contains(state.pointer))
        .map(|field| {
            widget_node(
                words("name"),
                "text_field",
                layout.view.prompt.request.editable_name,
                field,
                vec![draw.clone()],
            )
        });
    Some(consent_widget_nodes(
        ConsentWidgetView {
            draw,
            hit: widget_source!(HitTest),
            overlay: words("overlay"),
            dialog: words("title").to_owned(),
            output,
            panel: layout.panel,
            text_area: layout.viewport,
            lines: &layout.lines,
            filter_text: true,
        },
        state.pointer,
        button_hit,
        field_hit,
    ))
}
pub(super) fn launcher_consent_control_id(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<String> {
    if node.sources.first() != Some(&LAUNCHER_CONSENT_DRAW.source()) {
        return None;
    }
    let layout = launcher_consent_layout(state)?;
    if node.role == "dialog" {
        return Some("launcher.consent".into());
    }
    if layout
        .field
        .is_some_and(|field| node.region == WidgetRegion::logical(field))
    {
        return Some(LauncherConsentTarget::Name.id().into());
    }
    layout
        .buttons
        .iter()
        .find(|b| node.region == WidgetRegion::logical(b.rectangle))
        .map(|b| b.target.id().into())
}
