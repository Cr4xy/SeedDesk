//! Notepad's Point-at... inspector: walks the same measured layout used for painting and pointer
//! routing from the window inwards.
//! Reading that single layout ensures it can never report a control the window is not showing.

use seeddesk_app_drawing::widget::Hierarchy;
pub use seeddesk_app_drawing::widget::{WidgetInspectionPayload, WidgetRegion, WidgetSource};
use seeddesk_app_services::regional;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_widgets::tabs::Described;

use crate::app::App;
use crate::dialog::Modal;
use crate::view::{self, Layout, PanelLayout};
use seeddesk_app_drawing::geom::Rect;

/// The exact repository revision that produced this executable. The app's
/// Makefile supplies it to rustc and appends `-dirty` outside a clean commit.
pub use seeddesk_app_drawing::widget::build_id;

/// What a node is called: its text, or the window's name for a node with
/// nothing to read on it. The shared hierarchy makes it one line and
/// shortens it to what the schema takes.
fn label(text: &str) -> &str {
    if text
        .chars()
        .all(|character| character.is_control() || character.is_whitespace())
    {
        crate::messages::text("Notepad")
    } else {
        text
    }
}

/// Walks the layout outside-in from device-pixel boxes into a logical-pixel Hierarchy (shared
/// controls report logical pixels).
/// Notepad's own boxes remain in buffer pixels, scaled by `scale` relative to logical pixels.
struct Answer {
    hierarchy: Hierarchy,
    scale: i32,
}

impl Answer {
    fn push(
        &mut self,
        text: &str,
        role: &'static str,
        interactive: bool,
        rect: Rect,
        sources: &[WidgetSource],
    ) {
        if rect.is_empty() {
            return;
        }
        self.hierarchy.push(
            label(text),
            role,
            interactive,
            WidgetRegion::device(rect, self.scale),
            sources,
        );
    }

    /// Inspect the status line in buffer pixels via `Hierarchy::device(self.scale)`, unlike
    /// logical-pixel shared controls.
    /// Its regions are then merged into this logical hierarchy.
    fn status(&mut self, layout: &Layout, x: f64, y: f64) {
        let mut bar = Hierarchy::device(self.scale);
        layout
            .status
            .inspect(&mut bar, x, y, &[view::STATUS_DEFINITION]);
        let scale = f64::from(self.scale);
        for node in bar
            .finish(x / scale, y / scale)
            .map(|answer| answer.nodes)
            .unwrap_or_default()
        {
            self.hierarchy.push(
                node.label,
                node.role,
                node.interactive,
                node.region,
                &node.sources,
            );
        }
    }
}

// Every band of the window is measured in one place, so all five of these name
// it rather than naming this description of them.
const WINDOW_DEFINITION: WidgetSource = view::LAYOUT_DEFINITION;
const TAB_STRIP_DEFINITION: WidgetSource = view::LAYOUT_DEFINITION;
const EDITOR_DEFINITION: WidgetSource = view::LAYOUT_DEFINITION;
const FIND_DEFINITION: WidgetSource = view::LAYOUT_DEFINITION;
const PANEL_DEFINITION: WidgetSource = view::LAYOUT_DEFINITION;

/// Describe what Notepad drew at one surface-local point, in device pixels.
pub fn payload(app: &App, layout: &Layout, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() || !layout.window.holds(x, y) {
        return None;
    }
    let mut answer = Answer {
        hierarchy: Hierarchy::new(),
        scale: app.scale.max(1),
    };
    let title = app.active_tab().map_or_else(
        || crate::messages::text("Notepad").to_owned(),
        |tab| {
            format!(
                "{} — {}",
                crate::messages::text("Notepad"),
                tab.record.title()
            )
        },
    );
    answer.push(
        &title,
        "window",
        false,
        layout.window,
        &[WINDOW_DEFINITION, view::WINDOW_DRAW],
    );

    // The tooltip naming a tab's file stands in front of what it covers, and
    // like every shared tooltip it is measured in logical pixels.
    let (logical_x, logical_y) = app.logical_point(x, y);
    if let Some((menu, placed)) = app
        .context_menu
        .as_ref()
        .zip(layout.menu.as_ref())
        .filter(|(_, placed)| placed.holds(logical_x, logical_y))
    {
        menu::inspect(
            &mut answer.hierarchy,
            placed,
            &menu.rows,
            menu.name.clone(),
            logical_x,
            logical_y,
            &[menu::MENU_DEFINITION, menu::MENU_DRAW],
            |_| {
                vec![
                    menu::MENU_DRAW,
                    view::HIT_TEST,
                    crate::app::context_menu::MENU_ACTION,
                ]
            },
        );
    } else if layout.tab_tip.as_ref().is_some_and(|tip| {
        tip.inspect(
            &mut answer.hierarchy,
            logical_x,
            logical_y,
            view::TAB_TIP_DEFINITION,
        )
    }) {
        // That is the whole of what is under the point.
    } else if let Some(placed) = &layout.spelling {
        let answers = placed
            .answers
            .iter()
            .map(|answer| seeddesk_app_widgets::dialog::Button::plain(answer.label()))
            .collect::<Vec<_>>();
        let (title, message) = app.spelling_panel.words(app);
        let spec = seeddesk_app_widgets::dialog::Spec::new(&title, &message, &answers);
        seeddesk_app_widgets::dialog::inspect(
            &mut answer.hierarchy,
            &placed.frame,
            &spec,
            logical_x,
            logical_y,
            &[PANEL_DEFINITION, view::MODAL_DRAW],
            &[view::MODAL_DRAW, view::HIT_TEST, crate::app::PANEL_ACTION],
        );
        if let Some(field) = placed.field.filter(|field| field.holds(x, y)) {
            answer.push(
                &app.spelling_panel.field_label(),
                "text-field",
                true,
                field,
                &[view::MODAL_DRAW, view::HIT_TEST, crate::app::FIELD_ACTION],
            );
        }
        if let Some((label, area, pressable)) = app.spelling_panel.described(placed, x, y) {
            let sources = [
                crate::spelling_panel::FORM_DRAW,
                view::HIT_TEST,
                crate::app::PANEL_ACTION,
            ];
            answer.push(
                &label,
                if pressable { "button" } else { "text" },
                pressable,
                area,
                if pressable { &sources } else { &sources[..1] },
            );
        }
    } else if let Some(modal) = &layout.modal {
        if modal.panel.holds(x, y) {
            describe_panel(app, layout, &mut answer, x, y);
        } else {
            answer.push(
                crate::messages::text("Dim behind the panel — click to put it away"),
                "scrim",
                true,
                layout.window,
                &[PANEL_DEFINITION, view::MODAL_DRAW, view::HIT_TEST],
            );
        }
    } else if layout.tabs.holds(x, y) {
        describe_tab_bar(app, layout, &mut answer, x, y);
    } else if layout.toolbar.holds(x, y) {
        describe_toolbar(app, layout, &mut answer, x, y);
    } else if layout
        .notice
        .as_ref()
        .is_some_and(|band| band.rect.holds(x, y))
    {
        describe_notice(layout, &mut answer, x, y);
    } else if layout.find.is_some_and(|bar| bar.area.holds(x, y)) {
        describe_find(app, layout, &mut answer, logical_x, logical_y);
    } else if let Some(cancel) = layout.cancel_tool.filter(|cancel| cancel.holds(x, y)) {
        // Cancel stands in the room the status line keeps at its far end.
        answer.status(layout, x, y);
        answer.push(
            crate::messages::text("Cancel text command"),
            "button",
            app.command_enabled(crate::app::Command::CancelTextOperation),
            cancel,
            &[
                view::CANCEL_TOOL_DRAW,
                view::HIT_TEST,
                crate::app::COMMAND_ACTION,
            ],
        );
    } else if let Some(syntax) = layout.syntax.filter(|syntax| syntax.rect.holds(x, y)) {
        answer.status(layout, x, y);
        let command = crate::app::Command::ChooseSyntax;
        answer.push(
            &format!("{} — {}", syntax.name, command.label()),
            "button",
            app.command_available(command),
            syntax.rect,
            &[
                view::SYNTAX_DRAW,
                view::HIT_TEST,
                crate::app::COMMAND_ACTION,
            ],
        );
    } else if layout.status.area.holds(x, y) {
        answer.status(layout, x, y);
    } else if layout.editor.holds(x, y) {
        describe_editor(app, layout, &mut answer, x, y);
    }

    // Every level must hold the point, and the shared region states itself in
    // logical pixels, so the device-pixel point is turned into one first.
    let scale = f64::from(answer.scale);
    answer.hierarchy.finish(x / scale, y / scale)
}

fn describe_tab_bar(app: &App, layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    let list = crate::messages::format(
        "{count} open tabs",
        &[("count", &(regional::integer(app.tabs.len())).to_string())],
    );
    let words = Described {
        list: &list,
        new_tab: crate::messages::text("New Notepad file"),
        empty: Some(crate::messages::text(
            "Empty tab strip — double-click for a new Notepad file",
        )),
        placed: TAB_STRIP_DEFINITION,
        select: crate::app::TAB_ACTION,
        close: Some(crate::app::CLOSE_TAB_ACTION),
        open: Some(crate::app::NEW_TAB_ACTION),
    };
    // A tab is named by where its file is, which says more than the name
    // written on it.
    let tabs: Vec<_> = view::strip_tabs(app)
        .into_iter()
        .zip(&app.shown_tabs)
        .map(|(tab, shown)| tab.named(&shown.subtitle))
        .collect();
    layout
        .tabs
        .inspect(&mut answer.hierarchy, &tabs, &words, x, y);
}

fn describe_toolbar(app: &App, layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    answer.push(
        crate::messages::text("Toolbar"),
        "toolbar",
        false,
        layout.toolbar,
        &[view::TOOLBAR_DRAW],
    );
    if let Some(button) = layout.tools.iter().find(|button| button.rect.holds(x, y)) {
        answer.push(
            &button.label,
            if button.command.is_toggle() {
                "checkbox"
            } else {
                "button"
            },
            button.enabled,
            button.rect,
            &[
                view::TOOLBAR_DRAW,
                view::HIT_TEST,
                crate::app::COMMAND_ACTION,
            ],
        );
    } else if layout.caret_readout.holds(x, y) {
        if layout.readout_goes {
            let goes = crate::app::Command::GoToLine.label();
            // A screen reader follows the caret through the text itself, so the button is named
            // for what it does rather than renamed by every key.
            let name = if seeddesk_app_ui::inventory::is_semantic() {
                goes.to_owned()
            } else {
                format!("{} — {goes}", app.caret_readout())
            };
            answer.push(
                &name,
                "button",
                true,
                layout.caret_readout,
                &[
                    view::TOOLBAR_DRAW,
                    view::HIT_TEST,
                    crate::app::COMMAND_ACTION,
                ],
            );
        } else {
            answer.push(
                &app.caret_readout(),
                "text",
                false,
                layout.caret_readout,
                &[view::TOOLBAR_DRAW],
            );
        }
    }
}

fn describe_notice(layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    let Some(band) = &layout.notice else {
        return;
    };
    answer.push(
        &band.message,
        "banner",
        false,
        band.rect,
        &[view::NOTICE_DRAW],
    );
    if let Some(bar) = band.scrollbar.filter(|bar| bar.track.holds(x, y)) {
        answer.push(
            crate::messages::text("Scroll the notice"),
            "scrollbar",
            !layout
                .inactive
                .iter()
                .any(|rect| rect.overlap(bar.track).is_some()),
            bar.track,
            &[view::NOTICE_DRAW, view::HIT_TEST, crate::app::SCROLL_ACTION],
        );
        return;
    }
    let Some(button) = band
        .buttons
        .iter()
        .find(|button| button.rect.intersect(band.answers).holds(x, y))
    else {
        return;
    };
    let action = match button.control {
        view::Control::RetryNote => crate::app::RETRY_NOTE_ACTION,
        view::Control::RetryFailedSave => crate::app::RETRY_FAILED_SAVE_ACTION,
        view::Control::SaveNewNote => crate::app::SAVE_NEW_NOTE_ACTION,
        view::Control::DiscardRecoveredCopy => crate::app::DISCARD_RECOVERED_ACTION,
        view::Control::Command(_) => crate::app::COMMAND_ACTION,
        view::Control::ReloadFromDisk => crate::app::RELOAD_ACTION,
        view::Control::KeepMine => crate::app::KEEP_MINE_ACTION,
        _ => crate::app::COMPARISON_ACTION,
    };
    answer.push(
        button.label,
        "button",
        !layout
            .inactive
            .iter()
            .any(|rect| rect.overlap(button.rect).is_some()),
        button.rect.intersect(band.answers),
        &[view::NOTICE_DRAW, view::HIT_TEST, action],
    );
}

/// The search band, as the shared bar describes itself: in logical pixels,
/// at the logical point.
fn describe_find(app: &App, layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    let Some(band) = layout.find else {
        return;
    };
    let words = find_bar::Described {
        label: crate::messages::text("Find in this file"),
        placed: FIND_DEFINITION,
        action: crate::app::FIND_ACTION,
    };
    find_bar::inspect(&mut answer.hierarchy, &band.bar, &app.find, &words, x, y);
}

fn describe_editor(app: &App, layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    if let Some(picture) = app.picture() {
        use crate::pictures::{DEFINITION, DRAW, HIT};
        let sources = &[DEFINITION, DRAW, HIT];
        answer.push(
            crate::messages::text("Image comparison"),
            "image",
            false,
            layout.editor,
            sources,
        );
        if picture.slider_area().holds(x, y) {
            answer.push(
                &picture.slider_label(),
                "slider",
                true,
                picture.slider_area(),
                sources,
            );
        }
        return;
    }
    let name = app.active_tab().map_or_else(
        || crate::messages::text("no file").to_owned(),
        |tab| tab.record.title(),
    );
    answer.push(
        &format!("{}\n{name}", crate::messages::text("Document text:")),
        "editor",
        false,
        layout.editor,
        &[EDITOR_DEFINITION, view::EDITOR_DRAW],
    );
    // The divider between the two sides of a comparison answers for its
    // whole grip, over the edges of both sides.
    let comparison = layout
        .comparison
        .zip(app.active_tab().map(view::comparison_names));
    if let Some((panes, names)) = &comparison {
        let words = split_pane::Described {
            first: names.divides.0,
            second: names.divides.1,
            placed: view::COMPARISON_SPLIT,
        };
        if panes.split.inspect(&mut answer.hierarchy, words, x, y) {
            return;
        }
    }
    for (bar, label) in [
        (layout.vertical, "Scroll the text"),
        (layout.horizontal, "Scroll the text sideways"),
    ] {
        if let Some(bar) = bar.filter(|bar| bar.track.holds(x, y)) {
            answer.push(
                crate::messages::text(label),
                "scrollbar",
                true,
                bar.track,
                &[view::EDITOR_DRAW, view::HIT_TEST, crate::app::SCROLL_ACTION],
            );
            return;
        }
    }
    if let Some(page) = layout.page.filter(|page| page.holds(x, y)) {
        answer.push(
            crate::messages::text("Rendered Markdown — read only"),
            "document",
            true,
            page,
            &[
                EDITOR_DEFINITION,
                view::EDITOR_DRAW,
                crate::app::PAGE_ACTION,
            ],
        );
        return;
    }
    if let Some((panes, names)) = &comparison {
        if panes.header.holds(x, y) {
            let (label, rect) = if panes.left_label.holds(x, y) {
                (names.left, panes.left_label)
            } else if panes.right_label.holds(x, y) {
                (names.right, panes.right_label)
            } else {
                (names.header, panes.header)
            };
            answer.push(label, "text", false, rect, &[view::EDITOR_DRAW]);
            return;
        }
        if panes.left_gutter.holds(x, y) {
            answer.push(
                names.left_gutter,
                "text",
                false,
                panes.left_gutter,
                &[view::EDITOR_DRAW],
            );
            return;
        }
        if panes.left_text.holds(x, y) {
            answer.push(
                names.left,
                "text-area",
                true,
                panes.left_text,
                &[
                    view::EDITOR_DRAW,
                    view::HIT_TEST,
                    crate::app::COMPARISON_ACTION,
                ],
            );
            return;
        }
    }
    if let Some((_, area)) = layout.expanders.iter().find(|(_, area)| area.holds(x, y)) {
        answer.push(
            crate::messages::text("Show more lines"),
            "button",
            !layout
                .inactive
                .iter()
                .any(|rect| rect.overlap(*area).is_some()),
            *area,
            &[
                view::EDITOR_DRAW,
                view::HIT_TEST,
                crate::app::EXPANDER_ACTION,
            ],
        );
        return;
    }
    if layout.gutter.holds(x, y) {
        answer.push(
            crate::messages::text("Line numbers"),
            "text",
            false,
            layout.gutter,
            &[view::EDITOR_DRAW],
        );
        return;
    }
    if !layout.text.holds(x, y) {
        return;
    }
    answer.push(
        comparison.as_ref().map_or_else(
            || crate::messages::text("Text editing area"),
            |(_, names)| names.right_text,
        ),
        "text-area",
        true,
        layout.text,
        &[
            EDITOR_DEFINITION,
            view::EDITOR_DRAW,
            view::HIT_TEST,
            crate::app::CARET_ACTION,
        ],
    );
    let Some(tab) = app.active_tab() else {
        return;
    };
    let Some(offset) = view::offset_at(app, layout, x, y) else {
        return;
    };
    let position = tab.document.position_of(offset);
    let row = tab.row_of(offset).saturating_sub(app.scroll_row.offset());
    let line_rect = Rect::new(
        layout.text.x,
        layout.text.y + i32::try_from(row).unwrap_or(0) * layout.line_height,
        layout.text.width,
        layout.line_height,
    );
    let text = tab.document.line(position.line);
    // Below the last drawn line the hit test places the caret at the end of
    // the document. That does not put the line itself under this point.
    if !line_rect.intersect(layout.text).holds(x, y) {
        return;
    }
    answer.push(
        &if text.trim().is_empty() {
            crate::messages::format(
                "Line {line} — empty",
                &[("line", &(position.line + 1).to_string())],
            )
        } else {
            format!(
                "{} {text}",
                crate::messages::format(
                    "Line {line}:",
                    &[("line", &(position.line + 1).to_string())]
                )
            )
        },
        "line",
        true,
        line_rect.intersect(layout.text),
        &[
            view::EDITOR_DRAW,
            view::HIT_TEST,
            crate::app::CARET_ACTION,
            crate::app::EDIT_ACTION,
        ],
    );
}

fn describe_panel(app: &App, layout: &Layout, answer: &mut Answer, x: f64, y: f64) {
    let (Some(modal), Some(asked)) = (&layout.modal, app.modal.as_ref()) else {
        return;
    };
    // The question itself is the shared one, which describes itself in the
    // logical pixels it is drawn in.
    let (logical_x, logical_y) = app.logical_point(x, y);
    let answers = view::modal_answers(asked);
    if seeddesk_app_widgets::dialog::inspect(
        &mut answer.hierarchy,
        &modal.frame,
        &view::modal_spec(asked, &answers),
        logical_x,
        logical_y,
        &[PANEL_DEFINITION, view::MODAL_DRAW],
        &[view::MODAL_DRAW, view::HIT_TEST, crate::app::PANEL_ACTION],
    ) {
        return;
    }
    if let (PanelLayout::Name(name), Modal::Name(prompt)) = (&modal.inner, asked) {
        if name.field.holds(x, y) {
            answer.push(
                &format!("{} {}", prompt.field_label(), prompt.field.text()),
                "textbox",
                true,
                name.field,
                &[view::MODAL_DRAW, view::HIT_TEST, crate::app::FIELD_ACTION],
            );
        }
    }
}

/// A revision of everything [`inventory`] describes to a screen reader, cheap enough to take on
/// every key: equal revisions mean equal controls. The whole layout goes in as it is, so a part
/// added to it is never forgotten here, and beside it what the inventory asks the app itself.
/// Where a scrollbar's thumb stands and how long it is are left out, as the text is: neither is a control.
///
/// Nothing while a panel or a menu stands over the window, whose few controls are then simply
/// described again.
pub fn revision(app: &App, layout: &Layout) -> Option<u64> {
    use std::fmt::Write;
    use std::hash::Hasher;

    struct Digest(std::collections::hash_map::DefaultHasher);
    impl Write for Digest {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0.write(text.as_bytes());
            Ok(())
        }
    }

    if layout.modal.is_some() || layout.spelling.is_some() || layout.menu.is_some() {
        return None;
    }
    let tracks = [layout.vertical, layout.horizontal].map(|bar| bar.map(|bar| bar.track));
    let layout = Layout {
        vertical: None,
        horizontal: None,
        ..layout.clone()
    };
    let mut digest = Digest(Default::default());
    write!(
        digest,
        "{layout:?}{tracks:?}{:?}{:?}",
        app.shown_tabs,
        (
            app.scale,
            app.tabs.len(),
            app.focused,
            app.wrap,
            app.find.typing(),
            app.compare_split.has_keys(),
            app.reference_has_focus(),
            app.choosing(),
            (!layout.readout_goes).then(|| app.caret_readout()),
        )
    )
    .ok()?;
    if let Some(tab) = app.active_tab() {
        let comparison = tab.comparison.as_ref();
        write!(
            digest,
            "{:?}",
            (
                tab.record.title(),
                tab.document.text_control_id(),
                tab.content_state == crate::app::ContentState::Ready,
                tab.rendering(),
                comparison.map(|view| view.left.text_control_id()),
                comparison.map(|_| view::comparison_names(tab).divides),
            )
        )
        .ok()?;
    }
    if let Some(picture) = app.picture() {
        write!(
            digest,
            "{:?}",
            (picture.slider_area(), picture.slider_label())
        )
        .ok()?;
    }
    if let Some(band) = &layout.find {
        for (part, area) in band.bar.parts() {
            let mut answer = Answer {
                hierarchy: Hierarchy::new(),
                scale: app.scale.max(1),
            };
            let (x, y) = area.middle();
            describe_find(app, &layout, &mut answer, x, y);
            let described = answer.hierarchy.finish(x, y);
            write!(
                digest,
                "{:?}{}",
                app.find.checked(part),
                serde_json::to_string(&described).ok()?
            )
            .ok()?;
        }
    }
    Some(digest.0.finish())
}

/// Enumerate the visible semantic controls from the layout used by painting and input.
pub fn inventory(
    app: &App,
    layout: &Layout,
    max_nodes: u32,
) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::inventory_probe as probe;

    let mut points = Vec::new();
    let window = layout.window;
    let scale = app.scale.max(1);
    let scale_f = f64::from(scale);
    if let Some(placed) = &layout.spelling {
        for area in placed.device.areas() {
            probe!(&mut points, window, area);
        }
        if let Some(field) = placed.field {
            probe!(&mut points, window, field);
        }
        if let Some(form) = &placed.form {
            probe!(&mut points, window, form.context, form.suggestions);
        }
        for area in &placed.suggestions {
            probe!(&mut points, window, *area);
        }
    } else if let Some(modal) = &layout.modal {
        for area in modal.frame.scaled(scale).areas() {
            probe!(&mut points, window, area);
        }
        if let PanelLayout::Name(panel) = &modal.inner {
            probe!(&mut points, window, panel.field);
        }
    } else if let Some(placed) = &layout.menu {
        // While a menu stands, a press anywhere else only puts it away, so its choices are the
        // window's only controls.
        probe!(&mut points, window, window);
        for area in placed.areas() {
            probe!(
                &mut points,
                window,
                Rect::new(
                    area.x * scale,
                    area.y * scale,
                    area.width * scale,
                    area.height * scale,
                )
            );
        }
    } else {
        probe!(
            &mut points,
            window,
            window,
            layout.toolbar,
            layout.caret_readout,
            layout.editor,
            layout.gutter,
            layout.text
        );
        if let Some(view) = app.picture() {
            probe!(&mut points, window, view.slider_area());
        }
        for area in layout.status.areas() {
            probe!(&mut points, window, area);
        }
        if let Some(cancel) = layout.cancel_tool {
            probe!(&mut points, window, cancel);
        }
        if let Some(syntax) = layout.syntax {
            probe!(&mut points, window, syntax.rect);
        }
        if let Some(tip) = &layout.tab_tip {
            let area = tip.area;
            probe!(
                &mut points,
                window,
                Rect::new(
                    area.x * scale,
                    area.y * scale,
                    area.width * scale,
                    area.height * scale,
                )
            );
        }
        for area in layout.tabs.probes() {
            probe!(&mut points, window, area);
        }
        for tool in &layout.tools {
            probe!(&mut points, window, tool.rect);
        }
        for (_, area) in &layout.expanders {
            probe!(&mut points, window, *area);
        }
        if let Some(notice) = &layout.notice {
            probe!(&mut points, window, notice.rect);
            for button in &notice.buttons {
                probe!(&mut points, window, button.rect.intersect(notice.answers));
            }
            if let Some(bar) = notice.scrollbar {
                probe!(&mut points, window, bar.track, bar.thumb);
            }
        }
        if let Some(panes) = &layout.comparison {
            probe!(
                &mut points,
                window,
                panes.header,
                panes.left_label,
                panes.right_label,
                panes.left_gutter,
                panes.left_text,
                panes.split.grip
            );
        }
        if let Some(band) = &layout.find {
            probe!(&mut points, window, band.area);
            for (_, rect) in band.bar.parts() {
                probe!(&mut points, window, band.device(rect));
            }
        }
        for bar in [layout.vertical, layout.horizontal].into_iter().flatten() {
            probe!(&mut points, window, bar.track, bar.thumb);
        }
    }
    seeddesk_app_ui::inventory::collect(
        build_id(),
        max_nodes,
        points.into_iter().map(|(x, y)| (x / scale_f, y / scale_f)),
        |x, y| payload(app, layout, x * scale_f, y * scale_f),
        &["text-area"],
        |node| {
            if node.role == split_pane::ROLE {
                return split_pane::interaction(app.compare_split.has_keys());
            }
            let mut state = node.interaction();
            let same =
                |area: Rect| node.is_device_rect(area.x, area.y, area.width, area.height, scale);
            if let Some((menu, placed)) = app.context_menu.as_ref().zip(layout.menu.as_ref()) {
                for (index, (row, area)) in menu.rows.iter().zip(&placed.rows).enumerate() {
                    if node.role == "menu-item"
                        && node.is_device_rect(area.x, area.y, area.width, area.height, 1)
                    {
                        state.enabled(row.choosable());
                        state.focused = Some(app.focused && menu.lit == Some(index));
                        if row.item().is_some_and(|item| item.current) {
                            state.selected = Some(true);
                        }
                    }
                }
            }
            if let Some(placed) = &layout.spelling {
                for (answer, rect) in placed.answers.iter().zip(&placed.device.buttons) {
                    if same(*rect) {
                        state.enabled(app.spelling_panel.answer_enabled(*answer));
                    }
                }
            }
            if layout.modal.is_none() && layout.inactive.iter().any(|area| same(*area)) {
                state.enabled(false);
            }
            if let Some(selected) = layout.tabs.selected(node) {
                state.selected = Some(selected);
            }
            for tool in &layout.tools {
                if same(tool.rect) && state.interactive {
                    state.enabled(tool.enabled);
                    if tool.command == crate::app::Command::ToggleWrap {
                        state.checked = Some(app.wrap);
                    }
                }
            }
            if let Some(band) = &layout.find {
                for (part, rect) in band.bar.parts() {
                    if node.is_device_rect(rect.x, rect.y, rect.width, rect.height, 1) {
                        if !app
                            .moved_controls
                            .enabled(&view::Control::Find(part), seeddesk_ui::clock::behaviour())
                        {
                            state.enabled(false);
                        }
                        if let Some(checked) = app.find.checked(part) {
                            state.checked = Some(checked);
                        }
                        if matches!(part, find_bar::Part::Query | find_bar::Part::Replacement) {
                            let typed = app.find.typing().map(find_bar::Entry::part);
                            state.focused = Some(app.focused && typed == Some(part));
                        }
                    }
                }
            }
            if matches!(node.role.as_str(), "editor" | "text-area") {
                let reference = layout.comparison.is_some_and(|panes| same(panes.left_text));
                state.focused = Some(
                    app.focused
                        && app.modal.is_none()
                        && !app.find.has_keys()
                        && (reference == app.reference_has_focus()),
                );
            }
            if (layout.modal.is_some() || layout.spelling.is_some())
                && matches!(node.role.as_str(), "textbox" | "text-field")
            {
                state.focused = Some(app.focused);
            }
            state
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{payload, Answer, Hierarchy, Rect, WidgetInspectionPayload as Payload};
    use crate::app::{App, Command};
    use crate::font::Fonts;
    use crate::test_support::{comparing_app, measure, measured, open_file, opened_app};
    use crate::view::{layout, Layout};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::widget::{SceneRect, MAX_LABEL_CHARS, SCENE_UNITS_PER_PIXEL};

    fn window(name: &str) -> (App, crate::app::ScratchStore, Fonts, Layout) {
        let (mut app, scratch) = App::scratch(name);
        let (m, fonts) = measure(&mut app, 960, 680, 1);
        (app, scratch, fonts, m)
    }

    fn run(app: &App, m: &Layout, sc: i32, p: &[Probe<'_>]) -> Vec<Payload> {
        check_probes(sc, p, |x, y| payload(app, m, x, y))
    }

    fn inv(app: &App, m: &Layout, sc: i32) -> seeddesk_app_ui::inventory::Inventory {
        let (i, s) = (super::inventory(app, m, 128), f64::from(sc));
        assert_inventory(&i, |x, y| payload(app, m, x * s, y * s));
        i
    }

    #[test]
    fn tab_strip_editor_find_bar_out_of_bounds_and_wire_schema() {
        let (app, _scratch, _fonts, m) = window("point-probes");
        let (nt, em) = (m.tabs.new_tab.unwrap(), m.tabs.empty.unwrap());
        let txt = (f64::from(m.text.x + 20), f64::from(m.text.y + 4));
        const TB: &str = "window/tab-list/button";
        const TB_ACT: &str = "window/tab-list/button!";
        const EMPTY_TAB: &str = "Empty tab strip — double-click for a new Notepad file";
        let a = run(
            &app,
            &m,
            1,
            &[
                (nt.middle(), TB_ACT, "New Notepad file", true),
                (em.middle(), TB, EMPTY_TAB, true),
                (txt, "", "", true),
            ],
        );
        assert!(!a[0].nodes[0].interactive && !a[0].nodes[1].interactive);
        assert_nested(&a[0]);
        assert!(!a[1].nodes[1].interactive && a[2].nodes.len() >= 2);
        assert_app_sources(&a[2], seeddesk_app_drawing::package_file!("src/"), false);
        let enc = assert_wire_schema(&a[0], 2, SceneRect::from_logical(nt), 256 * 1024);
        assert_eq!(enc["nodes"][2]["sources"][2]["purpose"], "action");
        let (w, h) = (m.window.width, m.window.height);
        assert_oob(w, h, |x, y| payload(&app, &m, x, y));

        let (mut app, _scratch) = App::scratch("point-find");
        app.run_command(Command::Find);
        let m = measured(&mut app);
        let b = m.find.expect("find band");
        let q = b.device(b.bar.query.area).middle();
        let nxt = b.device(b.bar.later).middle();
        const FIND_TF: &str = "window/search/text-field";
        const EMPTY_FIND: &str = "Find: nothing typed yet";
        let fa = run(
            &app,
            &m,
            1,
            &[
                (q, FIND_TF, EMPTY_FIND, true),
                (nxt, "window/search/button", "Next match", false),
            ],
        );
        assert_eq!(fa[0].nodes[1].label, "Find in this file");
    }

    #[test]
    fn scaled_status_line_window_units_and_tab_tooltip() {
        for scale in [1, 2] {
            let (mut app, _scratch, mut fonts, _) = window(&format!("point-status-{scale}"));
            app.resized(960 * scale, 680 * scale, scale);
            app.report_trouble("cannot save notes.txt");
            let m = layout(&mut app, &mut fonts);
            let nt = m.tabs.new_tab.unwrap();
            let y = f64::from(m.status.message.y + m.status.message.height / 2);
            let sub = app.active_tab().unwrap().record.subtitle();
            let p_nt = (f64::from(nt.x + 2), f64::from(nt.y + 2));
            let p0 = (f64::from(m.status.message.x + 2), y);
            let p1 = (f64::from(m.status.detail.right() - 2), y);
            const TB: &str = "window/tab-list/button";
            const SB: &str = "window/status-bar/text";
            let a = run(
                &app,
                &m,
                scale,
                &[
                    (p_nt, TB, "New Notepad file", true),
                    (p0, SB, "cannot save notes.txt", false),
                    (p1, SB, &sub, false),
                ],
            );
            let win_w = a[0].nodes[0].region.spans[0].rectangle.width;
            assert_eq!(win_w, 960 * SCENE_UNITS_PER_PIXEL);
            let ssrc = &a[1].nodes[2].sources;
            assert!(ssrc.contains(&crate::view::STATUS_DEFINITION));
            let bar = a[1].nodes[1].region.spans[0].rectangle;
            let u = SCENE_UNITS_PER_PIXEL / scale;
            assert!(bar.y == m.status.area.y * u && bar.height == m.status.area.height * u);

            let (mut app, _scratch, _) = opened_app("point-tab-tip", "notes.txt", "text");
            let (m, mut fonts) = measure(&mut app, 960 * scale, 680 * scale, scale);
            let slot = m.tabs.slot(app.active).unwrap().area;
            app.pointer_moved(
                &m,
                f64::from(slot.x + slot.width / 4),
                f64::from(slot.centre_y()),
            );
            let later = std::time::Instant::now() + seeddesk_app_widgets::tooltip::DELAY * 2;
            assert!(app.update_tab_tip(later));
            let m = layout(&mut app, &mut fonts);
            let tip = m.tab_tip.as_ref().unwrap().area;
            let (tx, ty) = ((tip.x + 2) * scale, (tip.y + 2) * scale);
            run(
                &app,
                &m,
                scale,
                &[(
                    (f64::from(tx), f64::from(ty)),
                    "window/tooltip",
                    "/*",
                    false,
                )],
            );
            let _ = find(&super::inventory(&app, &m, 128), "tooltip", "");
        }
    }

    #[test]
    fn a_label_is_one_line_and_never_longer_than_the_schema_allows() {
        let described = |text: &str| {
            let mut a = Answer {
                hierarchy: Hierarchy::new(),
                scale: 1,
            };
            a.push(text, "window", false, Rect::new(0, 0, 10, 10), &[]);
            a.hierarchy.finish(1.0, 1.0).unwrap().nodes[0].label.clone()
        };
        assert_eq!(described("  spaced  "), "spaced");
        assert_eq!(described("two\nlines"), "two lines");
        assert_eq!(described("   "), "Notepad");
        let s = described(&"x".repeat(400));
        assert!(s.chars().count() == MAX_LABEL_CHARS && s.ends_with('…'));
    }

    #[test]
    fn inventory_scales_comparison_divider_and_rendered_markdown() {
        let (mut app, _scratch, mut fonts, m) = window("inventory");
        let i1 = inv(&app, &m, 1);
        for r in ["button", "tab", "editor"] {
            let _ = find(&i1, r, "");
        }

        app.resized(1600, 1000, 2);
        let m2 = layout(&mut app, &mut fonts);
        let i2 = inv(&app, &m2, 2);
        assert!(i2.nodes_complete && find(&i2, "button", "").interaction.supports_press);

        let (a_txt, b_txt) = ("one\ntwo\n", "one\nthree\nfour\n");
        let (mut app, scratch, _) = comparing_app("inventory-comparison", "seen.txt", a_txt, b_txt);
        let (m, mut fonts) = measure(&mut app, 960, 680, 1);
        const DIV: &str = "Divider between your version and the file on disk";
        let grip = m.comparison.unwrap().split.grip.middle();
        run(&app, &m, 1, &[(grip, "window/editor/separator", DIV, true)]);
        let ic = inv(&app, &m, 1);
        for lbl in ["Accept", "Decline", "Your version — read only"] {
            let _ = find(&ic, "", lbl);
        }
        let sep = find(&ic, "separator", "").interaction;
        assert!(sep.focused == Some(false) && !sep.supports_press);

        app.resized(1200, 680, 1);
        open_file(&mut app, &scratch, "notes.md", "# Title\n\ntext\n");
        app.run_command(Command::RenderMarkdown);
        let m = layout(&mut app, &mut fonts);
        let im = inv(&app, &m, 1);
        let _ = find(&im, "checkbox", "Render Markdown");
        let _ = find(&im, "document", "");
    }

    #[test]
    fn the_toolbar_is_one_set_of_controls_beside_the_shared_toolbar() {
        use seeddesk_app_documents::commands as cmd;
        let (mut app, _scratch, mut fonts, _) = window("inventory-one-toolbar");
        let m = layout(&mut app, &mut fonts);
        let table = cmd::divider(cmd::printing(app.window_commands(), &app.print), false);
        let area = cmd::ToolbarArea {
            area: crate::view::command_toolbar_area(m.toolbar, m.caret_readout, 1),
            icons_only: false,
        };
        let overlay = cmd::Overlay::new().expect("shared toolbar");
        let shared = overlay.toolbar(&table, area);
        let has_btn = |r: Rect| shared.buttons.iter().any(|(_, b)| *b == r);
        assert!(m.tools.iter().all(|t| has_btn(t.rect)));
        let base = super::inventory(&app, &m, 128);
        let comp = overlay.toolbar_inventory(base, &table, area, 128).unwrap();
        let nodes = comp["nodes"].as_array().unwrap();
        for lbl in ["Save", "Save as…", "Open…"] {
            let is_btn = |n: &&serde_json::Value| n["role"] == "button" && n["label"] == lbl;
            assert_eq!(nodes.iter().filter(is_btn).count(), 1);
        }
    }
}
