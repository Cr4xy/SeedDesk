use super::*;
use seeddesk_ui::appearance::skin;

pub(super) static PRINT_MESSAGES: seeddesk_locale::messages::Catalog =
    seeddesk_locale::messages::Catalog::new(
        "print-options",
        include_str!("printing.en.json"),
        include_str!("printing.de.json"),
    )
    .with_translations(&[
        ("fr", include_str!("printing.fr.json")),
        ("es", include_str!("printing.es.json")),
        ("pt_BR", include_str!("printing.pt_BR.json")),
        ("it", include_str!("printing.it.json")),
        ("nl", include_str!("printing.nl.json")),
        ("pl", include_str!("printing.pl.json")),
        ("ru", include_str!("printing.ru.json")),
        ("uk", include_str!("printing.uk.json")),
        ("tr", include_str!("printing.tr.json")),
        ("zh_CN", include_str!("printing.zh_CN.json")),
        ("ko", include_str!("printing.ko.json")),
        ("ja", include_str!("printing.ja.json")),
    ]);
fn print_text(key: &str) -> &'static str {
    PRINT_MESSAGES.static_text(locale_preferences().language, key)
}
fn print_format(key: &str, arguments: &[(&str, &str)]) -> String {
    PRINT_MESSAGES
        .format(locale_preferences().language, key, arguments, None)
        .unwrap_or_else(|error| error)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrintDialog {
    /// Retained across migration because private buses may reuse request_handle paths.
    pub identity: SurfaceIdentity,
    pub broker_request: u64,
    pub request_handle: String,
    pub application_id: String,
    pub application_instance: DesktopApplicationInstance,
    pub origin: DesktopServiceOrigin,
    pub parent_window: Option<u64>,
    pub request: portal::PrintDialogRequest,
    pub wait_micros: u64,
    pub keyboard_active: bool,
    pub focus: usize,
    #[serde(default)]
    pub scroll: i32,
    #[serde(default)]
    pub page_ranges: String,
    #[serde(default)]
    pub range_cursor: usize,
    #[serde(default)]
    pub range_anchor: usize,
    #[serde(default)]
    pub range_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrintCompletion {
    pub request_handle: String,
    pub application_id: String,
    pub application_instance: DesktopApplicationInstance,
    pub remaining_micros: u64,
}

pub(super) fn valid_print_request(request: &portal::PrintDialogRequest) -> bool {
    request.parent_window.len() <= 255
        && request.title.len() <= 256
        && !request.title.chars().any(char::is_control)
        && request.render.valid()
        && (request.can_render || request.render == portal::PrintRenderOptions::default())
        && (1..=16).contains(&request.printers.len())
        && request
            .printers
            .iter()
            .all(seeddesk_printing::Printer::valid)
        && request
            .printers
            .iter()
            .map(|p| &p.name)
            .collect::<BTreeSet<_>>()
            .len()
            == request.printers.len()
        && request
            .printers
            .get(request.selected)
            .is_some_and(|p| p.supports(&request.options))
}
pub(super) fn print_parent_live(state: &DesktopState, p: &PrintDialog) -> bool {
    p.parent_window.is_none_or(|id| {
        state.windows.iter().any(|w| {
            w.id == id
                && w.application_id.as_deref() == Some(&p.application_id)
                && w.application_instance == Some(p.application_instance)
        })
    })
}
pub(super) fn print_visible(state: &DesktopState, p: &PrintDialog) -> bool {
    print_parent_live(state, p)
        && p.parent_window.is_none_or(|id| {
            state
                .windows
                .iter()
                .any(|w| w.id == id && w.presentation.shown)
        })
}
pub(super) fn print_claims_keyboard(state: &DesktopState) -> bool {
    InteractionRoute::of(state).keyboard() == InteractionOwner::Print
}
pub(super) fn print_claims_pointer(state: &DesktopState) -> bool {
    InteractionRoute::of(state).pointer() == InteractionOwner::Print
}

pub(super) fn print_panel(state: &DesktopState, p: &PrintDialog) -> Option<(usize, Rect)> {
    let index = p
        .parent_window
        .and_then(|id| state.windows.iter().find(|w| w.id == id))
        .and_then(|w| {
            state.outputs.iter().position(|o| {
                o.contains(Point {
                    x: (w.rectangle.x + w.rectangle.width / 2) as f64,
                    y: (w.rectangle.y + w.rectangle.height / 2) as f64,
                })
            })
        })
        .unwrap_or(0);
    let output = *state.outputs.get(index)?;
    let width = 640.min(output.width - 24).max(1);
    let height = 440.min(output.height - 24).max(1);
    Some((
        index,
        Rect {
            x: output.x + (output.width - width) / 2,
            y: output.y + (output.height - height) / 2,
            width,
            height,
        },
    ))
}

pub(super) fn print_pointer_region(state: &DesktopState) -> Option<Rect> {
    let generation = generation_state(state);
    print_panel(state, generation.portal_print.as_ref()?).map(|(_, rectangle)| rectangle)
}
pub(super) const PRINT_HIT: WidgetSite = widget_site!(HitTest);
pub(super) struct PrintLayout {
    pub(super) panel: Rect,
    pub(super) settings: Rect,
    pub(super) controls: [Rect; 9],
    pub(super) scroll: i32,
    pub(super) max_scroll: i32,
}
impl PrintLayout {
    pub(super) fn new(panel: Rect, scroll: i32) -> Self {
        let settings = Rect {
            x: panel.x + 20,
            y: panel.y + 116,
            width: (panel.width - 40).max(0),
            height: (panel.height - 216).max(0),
        };
        let max_scroll = (286 - settings.height).max(0);
        let scroll = scroll.clamp(0, max_scroll);
        let controls = std::array::from_fn(|i| {
            if i != 5 && i != 6 {
                let row = if i < 5 { i } else { i - 2 };
                Rect {
                    x: settings.x,
                    y: settings.y + row as i32 * 42 - scroll,
                    width: settings.width,
                    height: 34,
                }
            } else {
                Rect {
                    x: panel.x + 20 + (i as i32 - 5) * (panel.width / 2),
                    y: panel.bottom() - 54,
                    width: (panel.width / 2 - 40).max(0),
                    height: 34,
                }
            }
        });
        Self {
            panel,
            settings,
            controls,
            scroll,
            max_scroll,
        }
    }
    pub(super) fn visible_controls(&self) -> Vec<(usize, Rect)> {
        self.controls
            .iter()
            .enumerate()
            .filter_map(|(i, rectangle)| {
                rectangle_intersection(
                    *rectangle,
                    if i != 5 && i != 6 {
                        self.settings
                    } else {
                        self.panel
                    },
                )
                .map(|r| (i, r))
            })
            .collect()
    }
    pub(super) fn at(&self, point: Point) -> Option<usize> {
        self.visible_controls()
            .iter()
            .find_map(|(i, r)| r.contains(point).then_some(*i))
    }
    fn reveal(&self, focus: usize) -> i32 {
        if focus == 5 || focus == 6 {
            return self.scroll;
        }
        let row = if focus < 5 { focus } else { focus - 2 };
        let top = row as i32 * 42;
        let bottom = top + 34;
        if top < self.scroll {
            top
        } else if bottom > self.scroll + self.settings.height {
            (bottom - self.settings.height).min(top)
        } else {
            self.scroll
        }
        .clamp(0, self.max_scroll)
    }
}

fn chosen_render(p: &PrintDialog) -> Option<portal::PrintRenderOptions> {
    if !p.request.can_render {
        return Some(portal::PrintRenderOptions::default());
    }
    let mut render = p.request.render.clone();
    render.pages = seeddesk_printing::PageSelection::parse(&p.page_ranges).ok()?;
    render.valid().then_some(render)
}
fn range_editor(p: &PrintDialog) -> Editor {
    let mut editor = Editor::with_text(p.page_ranges.clone());
    editor.set_selection(p.range_cursor, p.range_anchor);
    editor
}
fn store_range_editor(p: &mut PrintDialog, editor: &Editor) {
    if range_editor(p) != *editor {
        p.range_revision = p.range_revision.saturating_add(1);
    }
    p.page_ranges = editor.text().to_owned();
    p.range_cursor = editor.caret();
    p.range_anchor = editor.anchor();
}
fn range_geometry(p: &PrintDialog, rectangle: Rect) -> ShellTextGeometry {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let editor = range_editor(p);
    let text = Rect {
        x: rectangle.x + 100,
        y: rectangle.y + 8,
        width: (rectangle.width - 108).max(0),
        height: 20,
    };
    ShellTextGeometry::composing(
        detail_font(),
        editor.text(),
        editor.caret_position(),
        editor.selection(),
        None,
        text,
        Rect { width: 1, ..text },
    )
}
thread_local! {
    static PRINT_RANGE_PASTE: RefCell<Option<(SurfaceIdentity, u64, u64, Editor)>> = const { RefCell::new(None) };
}
fn print_range_key(state: &mut DesktopState, key: &KeyPress) -> Option<DesktopAction> {
    let p = generation_state(state).portal_print.clone()?;
    if p.focus != 8 || !p.request.can_render || p.wait_micros != 0 {
        return None;
    }
    let mut editor = range_editor(&p);
    if matches!(key.evdev_code, RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE) {
        if let Some(render) = chosen_render(&p) {
            update_generation_state(state, |g| {
                if let Some(p) = g.portal_print.as_mut() {
                    p.page_ranges = render.human_ranges();
                    p.request.render = render;
                    p.range_cursor = p.page_ranges.len();
                    p.range_anchor = p.range_cursor;
                    p.focus = 6;
                }
            });
        }
        return Some(DesktopAction::None);
    }
    if let Some(command) = desktop_text_field_command(*key) {
        match command {
            TextFieldCommand::Edit(edit) => editor.apply(edit),
            TextFieldCommand::Copy | TextFieldCommand::Cut => {
                let copied = editor.selected_text().unwrap_or(editor.text()).to_owned();
                if command == TextFieldCommand::Cut {
                    if !editor.delete_selection() {
                        editor.clear();
                    }
                    update_generation_state(state, |g| {
                        if let Some(p) = g.portal_print.as_mut() {
                            store_range_editor(p, &editor);
                        }
                    });
                }
                return Some(copy_text_action(copied));
            }
            TextFieldCommand::Paste => {
                let request = NEXT_CLIPBOARD_REQUEST.with(|next| {
                    let request = next.get();
                    next.set(request.wrapping_add(1));
                    request
                });
                PRINT_RANGE_PASTE.with(|pending| {
                    *pending.borrow_mut() = Some((p.identity, request, p.range_revision, editor))
                });
                return Some(DesktopAction::ReadClipboard {
                    request,
                    mime_types: PLAIN_TEXT_MIME_TYPES
                        .iter()
                        .map(|mime| (*mime).to_owned())
                        .collect(),
                });
            }
            TextFieldCommand::Undo | TextFieldCommand::Redo => return Some(DesktopAction::None),
        }
    } else if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.logo {
        if let Some(character) = key
            .text
            .filter(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | ' '))
        {
            editor.insert(character);
        } else {
            return Some(DesktopAction::None);
        }
    } else {
        return Some(DesktopAction::None);
    }
    update_generation_state(state, |g| {
        if let Some(p) = g.portal_print.as_mut() {
            store_range_editor(p, &editor);
        }
    });
    Some(DesktopAction::None)
}

pub(super) fn accept_print_range_paste(
    state: &mut DesktopState,
    request: u64,
    content: Option<&ClipboardText>,
) -> bool {
    let pending = PRINT_RANGE_PASTE.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending
            .as_ref()
            .is_some_and(|(_, expected, _, _)| *expected == request)
        {
            pending.take()
        } else {
            None
        }
    });
    let Some((identity, _, revision, mut editor)) = pending else {
        return false;
    };
    let Some(p) = generation_state(state).portal_print.clone().filter(|p| {
        p.identity == identity
            && p.range_revision == revision
            && p.focus == 8
            && p.request.can_render
            && range_editor(p) == editor
    }) else {
        return true;
    };
    if print_is_isolated(state, &p) {
        return true;
    }
    if let Some(content) = content {
        let text: String = content.text.chars().filter(|c| !c.is_control()).collect();
        if text
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | ' '))
        {
            editor.insert_str(&text);
            update_generation_state(state, |g| {
                if let Some(p) = g.portal_print.as_mut() {
                    store_range_editor(p, &editor);
                }
            });
        }
    }
    true
}

pub(super) fn scroll_print_dialog(state: &mut DesktopState, vertical: f64) -> bool {
    let Some(p) = generation_state(state).portal_print.clone() else {
        return false;
    };
    if print_is_isolated(state, &p) {
        return false;
    }
    let Some((_, panel)) = print_panel(state, &p) else {
        return false;
    };
    let layout = PrintLayout::new(panel, p.scroll);
    if !layout.settings.contains(state.pointer) {
        return false;
    }
    let scroll = (layout.scroll + if vertical.is_sign_negative() { -42 } else { 42 })
        .clamp(0, layout.max_scroll);
    update_generation_state(state, |g| {
        if let Some(p) = g.portal_print.as_mut() {
            p.scroll = scroll;
        }
    });
    true
}

pub(super) const PRINT_DRAW: WidgetSite = widget_site!(Draw);

fn document_text(p: &PrintDialog, panel: Rect) -> (String, Rect) {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    (
        fitted_text(
            detail_font(),
            &format!("Document: {}", p.request.title),
            panel.width - 40,
        ),
        Rect {
            x: panel.x + 20,
            y: panel.y + 88,
            width: panel.width - 40,
            height: 20,
        },
    )
}

pub(super) fn print_document_node(state: &DesktopState) -> Option<WidgetNode> {
    let generation = generation_state(state);
    let p = generation.portal_print.as_ref()?;
    if print_is_isolated(state, p) {
        return None;
    }
    let (_, panel) = print_panel(state, p)?;
    let (label, rectangle) = document_text(p, panel);
    Some(widget_node(
        label,
        "text",
        false,
        rectangle,
        vec![PRINT_DRAW.source(), PRINT_HIT.source()],
    ))
}

pub(super) fn print_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    let generation = generation_state(state);
    let p = generation.portal_print.as_ref()?;
    if print_is_isolated(state, p) {
        return None;
    }
    let (_, panel) = print_panel(state, p)?;
    let dialog = widget_node(
        "Print document",
        "dialog",
        false,
        panel,
        vec![PRINT_DRAW.source(), PRINT_HIT.source()],
    );
    if node == &dialog {
        return Some(p.identity.as_str().to_owned());
    }
    if print_document_node(state).as_ref() == Some(node) {
        return Some(format!("print:{}:document", p.identity.as_str()));
    }
    PrintLayout::new(panel, p.scroll)
        .visible_controls()
        .into_iter()
        .find_map(|(i, area)| {
            let label = print_labels(p)[i].clone();
            let control = widget_node(
                label,
                if i == 8 && p.request.can_render {
                    "text_field"
                } else {
                    "button"
                },
                !print_waits(state, p) && control_enabled(p, i),
                area,
                vec![
                    PRINT_DRAW.source(),
                    PRINT_HIT.source(),
                    PRINT_ACTION.source(),
                ],
            );
            (node == &control).then(|| format!("print:{}:control:{i}", p.identity.as_str()))
        })
}

pub(super) fn print_dialog_interaction(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<WidgetInteractionState> {
    if node.role != "dialog" || print_control_id(state, node).is_none() {
        return None;
    }
    let accepts = InteractionRoute::of(state).keyboard() == InteractionOwner::Print;
    Some(WidgetInteractionState {
        interactive: accepts,
        enabled: accepts,
        supports_press: false,
        focused: Some(accepts),
        checked: None,
        selected: None,
        expanded: None,
    })
}

pub(super) fn push_print_dialog(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    p: &PrintDialog,
) {
    let Some((index, panel)) = print_panel(state, p) else {
        return;
    };
    let grid = OutputGrid::of(state, index);
    if p.request.modal {
        push_output_veils(elements, state, portal_veil_rgba(), true);
    }
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &shell_theme(),
        area(panel),
        &panel_look(),
    );
    push_text(
        elements,
        grid,
        heading_font(),
        "Print document",
        panel.x + 20,
        panel.y + 16,
        text_rgba(),
    );
    for (i, line) in portal_origin_lines(&p.origin, panel.width - 40)
        .into_iter()
        .take(2)
        .enumerate()
    {
        push_text(
            elements,
            grid,
            detail_font(),
            &line,
            panel.x + 20,
            panel.y + 42 + i as i32 * 20,
            start_detail_rgba(),
        );
    }
    let (document, document_area) = document_text(p, panel);
    push_text(
        elements,
        grid,
        detail_font(),
        &document,
        document_area.x,
        document_area.y,
        start_detail_rgba(),
    );
    let printer = &p.request.printers[p.request.selected];
    let labels = print_labels(p);
    let layout = PrintLayout::new(panel, p.scroll);
    for (i, visible) in layout.visible_controls() {
        let r = layout.controls[i];
        let label = &labels[i];
        let _clipped = ClippedSkinScope::enter();
        let start = elements.len();
        let enabled = !print_waits(state, p) && control_enabled(p, i);
        let hovered = visible.contains(state.pointer);
        if i == 8 && p.request.can_render {
            let look = field_look();
            skin::field(
                &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
                &shell_theme(),
                area(r),
                &look,
                skin::State::REST.disabled(!enabled),
            );
            push_text(
                elements,
                grid,
                detail_font(),
                print_text("pages"),
                r.x + 8,
                r.y + 8,
                text_rgba(),
            );
            if p.page_ranges.is_empty() && p.focus != 8 {
                push_text(
                    elements,
                    grid,
                    detail_font(),
                    &fitted_text(detail_font(), print_text("all_pages"), r.width - 108),
                    r.x + 100,
                    r.y + 8,
                    start_detail_rgba(),
                );
            } else {
                let geometry = range_geometry(p, r);
                if p.focus == 8 {
                    for rectangle in &geometry.selection {
                        skin::field::selection(
                            &mut ScenePainter::solids(elements, grid),
                            &shell_theme(),
                            area(*rectangle),
                            &look,
                        );
                    }
                }
                geometry.paint(elements, grid, detail_font(), text_rgba());
                if p.focus == 8 {
                    if let Some(caret) = geometry.caret {
                        skin::field::caret(
                            &mut ScenePainter::solids(elements, grid),
                            &shell_theme(),
                            area(caret),
                            &look,
                        );
                    }
                }
            }
            clip_elements_from(elements, start, &[visible]);
            continue;
        }
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &shell_theme(),
            area(r),
            &print_control_look(p.focus == i),
            skin::State::REST.hovered(hovered).disabled(!enabled),
        );
        push_text(
            elements,
            grid,
            detail_font(),
            &fitted_text(detail_font(), label, r.width - 16),
            r.x + 8,
            r.y + 8,
            if enabled {
                text_rgba()
            } else {
                start_detail_rgba()
            },
        );
        clip_elements_from(elements, start, &[visible]);
    }
    push_text(
        elements,
        grid,
        detail_font(),
        &fitted_text(
            detail_font(),
            if p.request.can_render && chosen_render(p).is_none() {
                print_text("range_error")
            } else if printer.accepting {
                &printer.state
            } else {
                "Queue is not accepting jobs. Ask its administrator to enable it."
            },
            panel.width - 40,
        ),
        panel.x + 20,
        panel.bottom() - 90,
        start_detail_rgba(),
    );
    push_text(
        elements,
        grid,
        detail_font(),
        if p.request.can_render {
            print_text("prepare_detail")
        } else {
            "Print submits to CUPS; it does not confirm paper completion."
        },
        panel.x + 20,
        panel.bottom() - 72,
        start_detail_rgba(),
    );
}
/// Whether the dialog's controls still stand inactive: its own wait, which
/// counts wake-up time, or the question settle, which counts the keyboard
/// clock, has not yet ended.
fn print_waits(state: &DesktopState, p: &PrintDialog) -> bool {
    p.wait_micros != 0 || portal_question_settle_wait(state).is_some()
}

fn control_enabled(p: &PrintDialog, i: usize) -> bool {
    let printer = &p.request.printers[p.request.selected];
    match i {
        0 => p.request.printers.len() > 1,
        1 => printer.media.len() > 1,
        2 => printer.sides.len() > 1,
        3 => printer.color.len() > 1,
        4 => printer.max_copies > 1,
        5 => true,
        6 => {
            printer.accepting
                && printer.supports(&p.request.options)
                && (!p.request.can_render || chosen_render(p).is_some())
        }
        7 | 8 => p.request.can_render,
        _ => false,
    }
}
pub(super) fn close_print_dialog(
    state: &mut DesktopState,
    reason: portal::Refusal,
) -> DesktopAction {
    let mut g = owned_generation_state(state);
    let Some(p) = g.portal_print.take() else {
        return DesktopAction::None;
    };
    write_generation_state(state, g);
    portal_refusal(p.broker_request, reason)
}
pub(super) const PRINT_ACTION: WidgetSite = widget_site!(Action);
fn activate(state: &mut DesktopState, index: usize) -> DesktopAction {
    let mut g = owned_generation_state(state);
    let Some(p) = g.portal_print.as_mut() else {
        return DesktopAction::None;
    };
    if p.wait_micros != 0 || !control_enabled(p, index) {
        return DesktopAction::None;
    }
    if index == 5 {
        return close_print_dialog(state, portal::Refusal::Cancelled);
    }
    if index == 6 {
        let p = g.portal_print.take().unwrap();
        let printer = p.request.printers[p.request.selected].clone();
        let render = chosen_render(&p).unwrap_or_default();
        g.portal_print_completions.push(PrintCompletion {
            remaining_micros: 120_000_000,
            request_handle: p.request_handle,
            application_id: p.application_id,
            application_instance: p.application_instance,
        });
        write_generation_state(state, g);
        return portal_reply(
            p.broker_request,
            portal::PolicyReply::PrintChosen {
                printer: Box::new(printer),
                render,
                options: p.request.options,
            },
        );
    }
    p.focus = index;
    if index == 7 {
        p.request.render.landscape = !p.request.render.landscape;
    } else if index == 8 {
        p.range_cursor = p.page_ranges.len();
        p.range_anchor = p.range_cursor;
    } else if index == 0 {
        p.request.selected = (p.request.selected + 1) % p.request.printers.len();
        p.request.options = p.request.printers[p.request.selected].defaults.clone();
    } else {
        let printer = &p.request.printers[p.request.selected];
        let o = &mut p.request.options;
        if index == 4 {
            o.copies = o.copies % printer.max_copies + 1;
        } else {
            let (value, list) = match index {
                1 => (&mut o.media, &printer.media),
                2 => (&mut o.sides, &printer.sides),
                _ => (&mut o.color, &printer.color),
            };
            let i = list.iter().position(|v| v == value).unwrap_or(0);
            *value = list[(i + 1) % list.len()].clone();
        }
    }
    write_generation_state(state, g);
    DesktopAction::None
}
pub(super) fn print_button(
    state: &mut DesktopState,
    button: u32,
    pressed: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    let generation = generation_state(state);
    let p = generation.portal_print.clone()?;
    // Point inspection owns both halves of its confirming click. Inspecting
    // the Print control must never also grant consent to submit a document.
    if generation.widget_picker.is_some() || print_is_isolated(state, &p) {
        return None;
    }
    print_button_inner(state, button, pressed)
}
fn print_button_inner(
    state: &mut DesktopState,
    button: u32,
    pressed: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    let p = generation_state(state).portal_print.clone()?;
    let (_, panel) = print_panel(state, &p)?;
    if !panel.contains(state.pointer) && !p.request.modal {
        update_generation_state(state, |g| {
            if let Some(p) = g.portal_print.as_mut() {
                p.keyboard_active = false;
            }
        });
        return None;
    }
    if button != PRIMARY_POINTER_BUTTON || pressed != DesktopPointerButtonState::Pressed {
        return Some(DesktopAction::None);
    }
    update_generation_state(state, |g| {
        g.portal_pointer_buttons.insert(button);
        if let Some(p) = g.portal_print.as_mut() {
            p.keyboard_active = true;
        }
    });
    let index = PrintLayout::new(panel, p.scroll).at(state.pointer);
    let action = index.map_or(DesktopAction::None, |i| activate(state, i));
    if index == Some(8) && p.request.can_render && p.wait_micros == 0 {
        let rectangle = PrintLayout::new(panel, p.scroll).controls[8];
        let mut editor = range_editor(&p);
        editor.place_caret_position(
            range_geometry(&p, rectangle).hit_test(state.pointer.x),
            false,
        );
        update_generation_state(state, |g| {
            if let Some(p) = g.portal_print.as_mut() {
                store_range_editor(p, &editor);
            }
        });
    }
    Some(action)
}
pub(super) fn print_key(state: &mut DesktopState, key: &KeyPress) -> DesktopAction {
    if key.evdev_code == ESCAPE_EVDEV_CODE {
        return close_print_dialog(state, portal::Refusal::Cancelled);
    }
    if key.evdev_code == TAB_EVDEV_CODE {
        let p = generation_state(state).portal_print.clone();
        let layout = p.as_ref().and_then(|p| {
            print_panel(state, p).map(|(_, panel)| PrintLayout::new(panel, p.scroll))
        });
        update_generation_state(state, |g| {
            if let Some(p) = g.portal_print.as_mut() {
                let order = [0, 1, 2, 3, 4, 7, 8, 5, 6];
                let old = order
                    .iter()
                    .position(|&focus| focus == p.focus)
                    .unwrap_or(0);
                p.focus = order[(old + if key.modifiers.shift { 8 } else { 1 }) % 9];
                if let Some(layout) = &layout {
                    p.scroll = layout.reveal(p.focus);
                }
            }
        });
        return DesktopAction::None;
    }
    if let Some(action) = print_range_key(state, key) {
        return action;
    }
    if matches!(
        key.evdev_code,
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE
    ) {
        let focus = generation_state(state)
            .portal_print
            .as_ref()
            .map_or(0, |p| p.focus);
        return activate(state, focus);
    }
    DesktopAction::None
}
pub(super) fn advance_print_dialog(state: &mut DesktopState, elapsed: u64) {
    update_generation_state(state, |g| {
        if let Some(p) = g.portal_print.as_mut() {
            p.wait_micros = p.wait_micros.saturating_sub(elapsed);
        }
        g.portal_print_completions.retain_mut(|p| {
            p.remaining_micros = p.remaining_micros.saturating_sub(elapsed);
            p.remaining_micros != 0
        });
    });
}

pub(super) fn print_is_isolated(state: &DesktopState, p: &PrintDialog) -> bool {
    !print_visible(state, p)
        || p.parent_window.is_some_and(|parent| {
            state
                .remote_input
                .iter()
                .any(|i| i.window == parent && !i.paused)
        })
}
/// Returning an unknown parent window causes the broker to reject the entire generation.
pub(super) fn portal_window_overlay(state: &DesktopState) -> Option<WindowOverlay> {
    if generation_state(state).locked() || generation_state(state).authentication.is_some() {
        return None;
    }
    let p = generation_state(state).portal_print.clone()?;
    print_window_overlay(state, &p)
}

pub(super) fn handle_window_overlay_input(
    state: &mut DesktopState,
    overlay: u64,
    input: WindowOverlayInput,
) -> DesktopAction {
    if generation_state(state).locked() || generation_state(state).authentication.is_some() {
        return DesktopAction::None;
    }
    print_overlay_input(state, overlay, input)
}

pub(super) fn print_window_overlay(state: &DesktopState, p: &PrintDialog) -> Option<WindowOverlay> {
    let parent = p.parent_window?;
    if !print_parent_live(state, p) {
        return None;
    }
    let (_, rectangle) = print_panel(state, p)?;
    let mut scene = Vec::new();
    push_print_dialog(&mut scene, state, p);
    clip_elements_from(&mut scene, 0, &[rectangle]);
    scene.reverse();
    Some(WindowOverlay {
        id: p.broker_request,
        parent,
        rectangle,
        keyboard: true,
        scene,
    })
}
pub(super) fn print_overlay_input(
    state: &mut DesktopState,
    overlay: u64,
    input: WindowOverlayInput,
) -> DesktopAction {
    let Some(p) = generation_state(state).portal_print.clone() else {
        return DesktopAction::None;
    };
    if p.broker_request != overlay || p.parent_window.is_none() || !print_parent_live(state, &p) {
        return DesktopAction::None;
    }
    match input {
        WindowOverlayInput::Pointer { position, button } => {
            if !print_panel(state, &p).is_some_and(|(_, panel)| panel.contains(position)) {
                return DesktopAction::None;
            }
            let human = state.pointer;
            state.set_pointer(position);
            let action = button
                .and_then(|(button, pressed)| print_button_inner(state, button, pressed))
                .unwrap_or(DesktopAction::None);
            state.set_pointer(human);
            action
        }
        WindowOverlayInput::Key { key }
            if key.state == ShortcutKeyState::Pressed && !key.modifiers.logo =>
        {
            print_key(state, &key)
        }
        _ => DesktopAction::None,
    }
}

pub(super) fn print_parent_for_request(
    state: &DesktopState,
    app: &str,
    instance: DesktopApplicationInstance,
    handle: &str,
) -> Result<Option<u64>, portal::Refusal> {
    let parent = parent_for_request(state, app, instance, handle)?;
    if !handle.is_empty() && parent.is_none() {
        return Err(portal::Refusal::InvalidArgument);
    }
    Ok(parent)
}

pub(super) fn print_pointer_cursor(state: &DesktopState) -> PointerCursor {
    let Some(p) = generation_state(state).portal_print.clone() else {
        return PointerCursor::Default;
    };
    let Some((_, panel)) = print_panel(state, &p) else {
        return PointerCursor::Default;
    };
    match PrintLayout::new(panel, p.scroll).at(state.pointer) {
        Some(8) if !print_waits(state, &p) && control_enabled(&p, 8) => PointerCursor::Text,
        Some(i) if !print_waits(state, &p) && control_enabled(&p, i) => PointerCursor::Pointer,
        Some(_) => PointerCursor::NotAllowed,
        None => PointerCursor::Default,
    }
}

fn print_labels(p: &PrintDialog) -> [String; 9] {
    let printer = &p.request.printers[p.request.selected];
    let options = &p.request.options;
    [
        format!("Printer: {}", printer.name),
        format!("Paper: {}", seeddesk_printing::paper_label(&options.media)),
        format!("Sides: {}", seeddesk_printing::sides_label(&options.sides)),
        format!("Color: {}", seeddesk_printing::color_label(&options.color)),
        format!("Copies: {}", options.copies),
        "Cancel".into(),
        "Print".into(),
        if p.request.can_render {
            print_format(
                "orientation",
                &[(
                    "orientation",
                    print_text(if p.request.render.landscape {
                        "landscape"
                    } else {
                        "portrait"
                    }),
                )],
            )
        } else {
            print_text("rendered_orientation").into()
        },
        if p.request.can_render {
            print_format(
                "page_value",
                &[(
                    "pages",
                    if p.page_ranges.is_empty() {
                        print_text("all_pages")
                    } else {
                        &p.page_ranges
                    },
                )],
            )
        } else {
            print_text("rendered_pages").into()
        },
    ]
}
pub(super) fn print_widget_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    let p = generation_state(state).portal_print.clone()?;
    if print_is_isolated(state, &p) {
        return None;
    }
    let (owner, panel) = print_panel(state, &p)?;
    let output = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))?;
    if output != owner {
        // Report only a veil on non-owner outputs to avoid duplicate widget node IDs.
        if !p.request.modal {
            return None;
        }
        return Some(vec![widget_node(
            "Print document",
            "overlay",
            false,
            state.outputs[output],
            vec![PRINT_DRAW.source(), PRINT_HIT.source()],
        )]);
    }
    if !panel.contains(state.pointer) && !p.request.modal {
        return None;
    }
    let mut nodes = vec![widget_node(
        "Print document",
        "dialog",
        false,
        panel,
        vec![PRINT_DRAW.source(), PRINT_HIT.source()],
    )];
    for (i, area) in PrintLayout::new(panel, p.scroll).visible_controls() {
        let label = print_labels(&p)[i].clone();
        if area.contains(state.pointer) {
            nodes.push(widget_node(
                label,
                if i == 8 && p.request.can_render {
                    "text_field"
                } else {
                    "button"
                },
                !print_waits(state, &p) && control_enabled(&p, i),
                area,
                vec![
                    PRINT_DRAW.source(),
                    PRINT_HIT.source(),
                    PRINT_ACTION.source(),
                ],
            ));
            break;
        }
    }
    if nodes.len() == 1 {
        if let Some(document) =
            print_document_node(state).filter(|n| n.region.contains(state.pointer))
        {
            nodes.push(document);
        }
    }
    Some(nodes)
}
