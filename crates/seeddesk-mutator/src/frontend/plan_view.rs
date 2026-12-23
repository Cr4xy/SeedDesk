//! The whole plan (`crate::ui::view::plan_view`) as this window raises it
//! over the open chat's conversation: opened from the chat's plan card,
//! read live from the chat's plan and records, and put away by Escape, its
//! close control, a press beside it, or the reader leaving the chat.

use super::plan_card::{plan_child_view, plan_clock};
use super::*;
use crate::plan::finish::FinishStep;
use crate::plan::Plan;
use crate::ui::view::panels_localization::text as panel_text;
use crate::{
    plan_bound_chats, plan_bound_identities, plan_view_control_at, plan_view_layout,
    plan_view_lines, plan_view_matches, plan_view_selected_text, plan_view_subtitle,
    plan_view_title, scrollbar_width, themed_text, CardChild, PlanViewControl, PlanViewFind,
    PlanViewLayout, PlanViewLine, PlanViewPage, PlanViewPaint, PlanViewPanel,
    MAX_PLAN_VIEW_FIND_BYTES,
};
use seeddesk_ui::RetainedViewport;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

pub(crate) struct PlanViewModel {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) lines: Arc<Vec<PlanViewLine>>,
    pub(crate) layout: Arc<PlanViewLayout>,
    pub(crate) matches: Arc<PlanViewMatches>,
}

/// Every match of the find field's query, as the line it is on and its bytes
/// there, in reading order.
type PlanViewMatches = Vec<(usize, Range<usize>)>;

/// Caches plan view text, layout, and find matches across frames, hit-tests, hovers, and scrolls;
/// without it, rebuilding and glyph-wrapping large plans on every query slowed the whole window
/// down.
#[derive(Default)]
pub(crate) struct PlanViewCache {
    text: Option<PlanViewText>,
    /// How many times the card's text has been written. The layout and the
    /// matches are keyed on it, since each is made from one writing.
    pub(crate) builds: u64,
    layout: RetainedViewport<PlanViewLayoutKey, PlanViewLayout>,
    matches: RetainedViewport<(u64, String), PlanViewMatches>,
}

impl PlanViewCache {
    fn release(&mut self) {
        self.text = None;
        self.layout.release();
        self.matches.release();
    }

    #[cfg(test)]
    pub(crate) fn holds_text(&self) -> bool {
        self.text.is_some()
    }
}

struct PlanViewText {
    plan: Plan,
    facts: PlanViewFacts,
    title: String,
    subtitle: String,
    lines: Arc<Vec<PlanViewLine>>,
}

#[derive(PartialEq, Eq)]
struct PlanViewFacts {
    chat: String,
    page: PlanViewPage,
    finish: Vec<FinishStep>,
    children: BTreeMap<String, Option<CardChild>>,
    marks_since: Option<u64>,
    /// The reader's day: a moment of it is written without its date.
    today: Option<(i32, u8, u8)>,
    preferences: seeddesk_locale::Preferences,
}

#[derive(PartialEq, Eq)]
struct PlanViewLayoutKey {
    text: u64,
    sidebar: i32,
    width: u32,
    height: u32,
    top: i32,
    find_open: bool,
    font_identity: usize,
    interface_font: seeddesk_ui::appearance::theme::FaceKey,
    chinese_characters: seeddesk_locale::ChineseCharacters,
    text_size: seeddesk_ui::appearance::TextSize,
    plan_text_bits: u32,
    plan_detail_bits: u32,
    row_height: i32,
    scrollbar_width: i32,
}

impl Mutator {
    pub(super) fn open_plan_view(&mut self, reveal: Option<String>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        if entry
            .chat
            .plan
            .as_ref()
            .is_none_or(|plan| plan.sections.is_empty())
        {
            return;
        }
        let chat = entry.identity().to_owned();
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_find();
        self.close_flake_gate();
        self.cancel_chat_rename();
        self.plan_view = Some(PlanViewPanel {
            chat,
            reveal,
            ..PlanViewPanel::default()
        });
        self.reveal_plan_view_item();
        self.held_key = None;
        self.frames.invalidate();
        let _ = diagnostic_line("mutator_plan_view_opened\n".to_owned());
    }

    pub(super) fn close_plan_view(&mut self) {
        self.plan_view_cache.borrow_mut().release();
        if self.plan_view.take().is_some() {
            self.restart_caret();
            self.frames.invalidate();
        }
    }

    pub(super) fn plan_view_open(&self) -> bool {
        self.active_plan_view().is_some()
    }

    pub(super) fn active_plan_view(&self) -> Option<&PlanViewPanel> {
        let panel = self.plan_view.as_ref()?;
        if self.content_panel_open() || self.multi_selection_shown() {
            return None;
        }
        let entry = self.active_entry()?;
        (entry.identity() == panel.chat && entry.chat.plan.is_some()).then_some(panel)
    }

    pub(crate) fn plan_view_model(&self) -> Option<PlanViewModel> {
        let panel = self.active_plan_view()?;
        let entry = self.active_entry()?;
        let plan = entry.chat.plan.as_ref()?;
        let chats = plan_bound_chats(&|identity| self.chats.by_identity(identity), plan, 2);
        let children = plan_bound_identities(plan)
            .map(|identity| {
                let child = plan_child_view(&chats, identity, true).and_then(|view| {
                    Some(CardChild {
                        view,
                        label: chats.get(identity)?.chat.title(),
                    })
                });
                (identity.to_owned(), child)
            })
            .collect();
        let facts = PlanViewFacts {
            chat: panel.chat.clone(),
            page: panel.page,
            finish: crate::plan_finish_display_steps(&self.plan_finish_facts(entry)),
            children,
            marks_since: entry.chat.plan_marks_since,
            today: crate::local_civil_time(crate::now_unix_ms())
                .map(|now| (now.year, now.month, now.day)),
            preferences: seeddesk_locale::presentation::preferences(),
        };
        let mut cache = self.plan_view_cache.borrow_mut();
        if cache
            .text
            .as_ref()
            .is_none_or(|text| text.facts != facts || text.plan != *plan)
        {
            let child = |identity: &str| facts.children.get(identity).cloned().flatten();
            let context = crate::PlanViewContext {
                child: &child,
                clock: &plan_clock,
                marks_since: facts.marks_since,
            };
            let lines = plan_view_lines(plan, &facts.finish, facts.page, &context);
            let title = plan_view_title(plan);
            let subtitle = plan_view_subtitle(plan, &context);
            cache.builds = cache.builds.wrapping_add(1);
            cache.text = Some(PlanViewText {
                plan: plan.clone(),
                facts,
                title,
                subtitle,
                lines: Arc::new(lines),
            });
        }
        let revision = cache.builds;
        let PlanViewCache {
            text,
            layout,
            matches,
            ..
        } = &mut *cache;
        let text = text.as_ref()?;
        let layout = layout.snapshot(
            PlanViewLayoutKey {
                text: revision,
                sidebar: self.sidebar_width,
                width: self.width,
                height: self.height,
                top: self.content_top(),
                find_open: panel.find.is_some(),
                font_identity: std::ptr::from_ref(&self.font).addr(),
                interface_font: seeddesk_ui::appearance::face_key(
                    seeddesk_ui::appearance::theme::FaceRole::Interface,
                ),
                chinese_characters: seeddesk_locale::presentation::chinese_characters(),
                text_size: seeddesk_ui::appearance::text_size(),
                plan_text_bits: themed_text(|typography| typography.plan.text).to_bits(),
                plan_detail_bits: themed_text(|typography| typography.plan.detail).to_bits(),
                row_height: crate::plan_card_row_height(),
                scrollbar_width: scrollbar_width(),
            },
            || {
                plan_view_layout(
                    &self.font,
                    self.sidebar_width,
                    self.width,
                    self.height,
                    self.content_top(),
                    &text.lines,
                    panel.find.is_some(),
                )
            },
        );
        let query = panel
            .find
            .as_ref()
            .map_or("", |find| find.query.text())
            .to_owned();
        let matches = matches.snapshot((revision, query.clone()), || {
            plan_view_matches(&text.lines, &query)
        });
        Some(PlanViewModel {
            title: text.title.clone(),
            subtitle: text.subtitle.clone(),
            lines: Arc::clone(&text.lines),
            layout,
            matches,
        })
    }

    pub(super) fn plan_view_paint<'a>(
        &'a self,
        model: &'a PlanViewModel,
    ) -> Option<PlanViewPaint<'a>> {
        let panel = self.active_plan_view()?;
        let hovered = self.hovered.plan_view;
        Some(PlanViewPaint {
            panel,
            title: &model.title,
            subtitle: &model.subtitle,
            lines: &model.lines,
            layout: &model.layout,
            matches: &model.matches,
            hovered,
            caret_visible: self.caret_visible(),
        })
    }

    fn reveal_plan_view_item(&mut self) {
        let Some(reveal) = self
            .plan_view
            .as_mut()
            .and_then(|panel| panel.reveal.take())
        else {
            return;
        };
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let Some(line) = model
            .lines
            .iter()
            .position(|line| line.item.as_deref() == Some(reveal.as_str()))
        else {
            return;
        };
        let row = model.layout.first_row_of(line).unwrap_or(0);
        // The section heading above it stays in view where there is room.
        let scroll = row.saturating_sub(2).min(model.layout.max_scroll());
        if let Some(panel) = self.plan_view.as_mut() {
            panel.scroll = scroll;
        }
    }

    pub(super) fn scroll_plan_view(&mut self, rows: i32) {
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let maximum = model.layout.max_scroll();
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        let next = panel
            .scroll
            .min(maximum)
            .saturating_add_signed(rows as isize)
            .min(maximum);
        if next != panel.scroll {
            panel.scroll = next;
            self.frames.invalidate();
        }
    }

    pub(super) fn plan_view_control(&self, position: (f64, f64)) -> Option<PlanViewControl> {
        let panel = self.active_plan_view()?;
        let model = self.plan_view_model()?;
        Some(plan_view_control_at(
            &model.layout,
            &model.lines,
            panel.scroll,
            position,
        ))
    }

    pub(super) fn press_plan_view(&mut self, control: PlanViewControl, position: (f64, f64)) {
        match control {
            PlanViewControl::Close | PlanViewControl::Outside => self.close_plan_view(),
            PlanViewControl::Page(page) => {
                if let Some(panel) = self.plan_view.as_mut() {
                    if panel.page != page {
                        panel.page = page;
                        panel.scroll = 0;
                        panel.selection = None;
                        if let Some(find) = panel.find.as_mut() {
                            find.current = 0;
                        }
                    }
                }
                self.frames.invalidate();
            }
            PlanViewControl::Find => {
                if self
                    .active_plan_view()
                    .is_some_and(|panel| panel.find.is_some())
                {
                    self.close_plan_view_find();
                } else {
                    self.open_plan_view_find();
                }
            }
            PlanViewControl::Copy => self.copy_plan_view_page(),
            PlanViewControl::FindField => self.restart_caret(),
            PlanViewControl::Chat(row) => {
                let identity = self.plan_view_model().and_then(|model| {
                    let line = model.layout.rows.get(row)?.line;
                    model.lines.get(line)?.chat.clone()
                });
                if let Some(identity) = identity {
                    if let Err(error) = self.select_linked_chat(&identity) {
                        self.notice = Some(Notice::raw(error.to_string()));
                        self.frames.invalidate();
                    }
                }
            }
            PlanViewControl::Text => self.begin_plan_view_selection(position),
            PlanViewControl::Card => {}
        }
    }

    pub(super) fn begin_plan_view_selection(&mut self, position: (f64, f64)) {
        let at = self.plan_view_text_position(position);
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        panel.selection = at.map(LineSelection::begin);
        self.pointer_drag = Some(DragTarget::PlanViewText);
        self.frames.invalidate();
    }

    pub(super) fn drag_plan_view_selection(&mut self, position: (f64, f64)) {
        let Some(at) = self.plan_view_text_position(position) else {
            return;
        };
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        if let Some(selection) = panel.selection.as_mut() {
            if selection.drag_to(at) {
                self.frames.invalidate();
            }
        }
    }

    fn plan_view_text_position(&self, position: (f64, f64)) -> Option<TextPosition> {
        let panel = self.active_plan_view()?;
        let model = self.plan_view_model()?;
        model
            .layout
            .position_at(&self.font, &model.lines, panel.scroll, position)
    }

    pub(super) fn select_all_plan_view(&mut self) {
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let Some(line) = model.lines.len().checked_sub(1) else {
            return;
        };
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(TextPosition {
            line,
            byte: model.lines[line].text.len(),
        });
        if let Some(panel) = self.plan_view.as_mut() {
            panel.selection = Some(selection);
        }
        self.frames.invalidate();
    }

    pub(super) fn copy_plan_view_selection(&mut self) {
        let Some(selection) = self
            .active_plan_view()
            .and_then(|panel| panel.selection)
            .filter(|selection| !selection.is_empty())
        else {
            return;
        };
        let Some(model) = self.plan_view_model() else {
            return;
        };
        match plan_view_selected_text(&model.lines, selection) {
            Ok(text) => {
                let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                self.set_clipboard(text);
            }
            Err(error) => {
                self.notice = Some(Notice::raw(format!("Could not copy the plan: {error:#}")));
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn copy_plan_view_page(&mut self) {
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let mut text = format!("{}\n{}\n", model.title, model.subtitle);
        for line in model.lines.iter() {
            text.push('\n');
            text.push_str(&"  ".repeat(usize::from(line.indent)));
            if let Some(status) = line.glyph {
                text.push_str(crate::plan::render::glyph(status));
                text.push(' ');
            }
            text.push_str(&line.text);
        }
        let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
        self.set_clipboard(text);
    }

    pub(super) fn open_plan_view_find(&mut self) {
        let seed = self.plan_view_model().and_then(|model| {
            let selection = self
                .active_plan_view()?
                .selection
                .filter(|selection| !selection.is_empty())?;
            let text = plan_view_selected_text(&model.lines, selection).ok()?;
            (!text.contains('\n') && text.len() <= MAX_PLAN_VIEW_FIND_BYTES).then_some(text)
        });
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        let find = panel.find.get_or_insert_with(PlanViewFind::default);
        if let Some(seed) = seed {
            find.query = Editor::default();
            let _ = find.query.try_insert_str(&seed);
        }
        find.query.select_all();
        self.plan_view_query_changed();
    }

    pub(super) fn close_plan_view_find(&mut self) {
        if let Some(panel) = self.plan_view.as_mut() {
            panel.find = None;
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn plan_view_query_changed(&mut self) {
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        let top = panel.scroll;
        let current = model
            .matches
            .iter()
            .position(|(line, range)| {
                model
                    .layout
                    .row_of(*line, range.start)
                    .is_some_and(|row| row >= top)
            })
            .unwrap_or(0);
        if let Some(find) = panel.find.as_mut() {
            find.current = current;
        }
        self.reveal_plan_view_match(&model);
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn step_plan_view_find(&mut self, forward: bool) {
        let Some(model) = self.plan_view_model() else {
            return;
        };
        let total = model.matches.len();
        let Some(find) = self
            .plan_view
            .as_mut()
            .and_then(|panel| panel.find.as_mut())
        else {
            return;
        };
        if total == 0 {
            return;
        }
        let current = find.current.min(total - 1);
        find.current = if forward {
            (current + 1) % total
        } else {
            (current + total - 1) % total
        };
        self.reveal_plan_view_match(&model);
        self.frames.invalidate();
    }

    fn reveal_plan_view_match(&mut self, model: &PlanViewModel) {
        let Some(panel) = self.plan_view.as_mut() else {
            return;
        };
        let Some(find) = panel.find.as_ref() else {
            return;
        };
        let Some((line, range)) = model
            .matches
            .get(find.current.min(model.matches.len().saturating_sub(1)))
        else {
            return;
        };
        let Some(row) = model.layout.row_of(*line, range.start) else {
            return;
        };
        let visible = model.layout.visible_rows();
        if row < panel.scroll || row >= panel.scroll + visible {
            panel.scroll = row
                .saturating_sub(visible / 3)
                .min(model.layout.max_scroll());
        }
    }

    pub(super) fn handle_plan_view_key(&mut self, event: KeyEvent) {
        let ctrl_shortcut = self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo;
        let find_open = self
            .active_plan_view()
            .is_some_and(|panel| panel.find.is_some());
        let page = self.plan_view_model().map_or(1, |model| {
            model.layout.visible_rows().saturating_sub(1).max(1)
        });
        let page = i32::try_from(page).unwrap_or(1);
        match event.keysym {
            Keysym::Escape if find_open => self.close_plan_view_find(),
            Keysym::Escape => self.close_plan_view(),
            Keysym::Return | Keysym::KP_Enter | Keysym::F3 if find_open => {
                self.step_plan_view_find(!self.modifiers.shift);
            }
            Keysym::Up => self.scroll_plan_view(-1),
            Keysym::Down => self.scroll_plan_view(1),
            Keysym::Page_Up => self.scroll_plan_view(-page),
            Keysym::Page_Down => self.scroll_plan_view(page),
            Keysym::f | Keysym::F if ctrl_shortcut => self.open_plan_view_find(),
            Keysym::a | Keysym::A if ctrl_shortcut && !find_open => self.select_all_plan_view(),
            Keysym::c | Keysym::C
                if ctrl_shortcut
                    && (!find_open
                        || self
                            .active_plan_view()
                            .and_then(|panel| panel.find.as_ref())
                            .is_none_or(|find| find.query.selected_text().is_none())) =>
            {
                self.copy_plan_view_selection();
            }
            Keysym::Home if !find_open => self.scroll_plan_view(i32::MIN),
            Keysym::End if !find_open => self.scroll_plan_view(i32::MAX),
            _ if find_open => self.edit_plan_view_query(event),
            _ => {}
        }
    }

    fn edit_plan_view_query(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match command {
            Some(TextFieldCommand::Edit(edit)) => {
                let Some(find) = self
                    .plan_view
                    .as_mut()
                    .and_then(|panel| panel.find.as_mut())
                else {
                    return;
                };
                find.query.apply(edit);
                if edit.changes_text() {
                    self.plan_view_query_changed();
                } else {
                    self.restart_caret();
                    self.frames.invalidate();
                }
            }
            Some(TextFieldCommand::Copy) => {
                if let Some(text) = self
                    .active_plan_view()
                    .and_then(|panel| panel.find.as_ref())
                    .and_then(|find| find.query.selected_text())
                    .map(str::to_owned)
                {
                    self.set_clipboard(text);
                }
            }
            Some(TextFieldCommand::Paste) => self.paste_clipboard(),
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                let typed = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>();
                self.insert_plan_view_query_text(&typed);
            }
            _ => {}
        }
    }

    pub(super) fn insert_plan_view_query_text(&mut self, typed: &str) {
        if typed.is_empty() {
            return;
        }
        let Some(find) = self
            .plan_view
            .as_mut()
            .and_then(|panel| panel.find.as_mut())
        else {
            return;
        };
        if editor_bytes_after_replacement(&find.query, typed.len()) > MAX_PLAN_VIEW_FIND_BYTES {
            return;
        }
        if find.query.try_insert_str(typed).is_err() {
            return;
        }
        self.plan_view_query_changed();
    }

    pub(super) fn clamp_plan_view_scroll(&mut self) {
        let Some(maximum) = self
            .plan_view_model()
            .map(|model| model.layout.max_scroll())
        else {
            return;
        };
        if let Some(panel) = self.plan_view.as_mut() {
            panel.scroll = panel.scroll.min(maximum);
        }
    }

    pub(super) fn plan_view_widget_label(&self) -> String {
        match self.active_plan_view().map(|panel| panel.page) {
            Some(PlanViewPage::Activity) => panel_text("plan.view.inspect_activity").to_owned(),
            _ => panel_text("plan.view.inspect_plan").to_owned(),
        }
    }
}

impl Mutator {
    pub(super) fn plan_target_widget(
        &self,
        target: ClickTarget,
    ) -> Option<Option<(String, &'static str, Area)>> {
        let row_area = |row: usize| self.plan_card_lines_now().get(row).map(|line| line.area);
        Some(match target {
            ClickTarget::PlanCardRow(row) => {
                let label = match self.plan_card_press_of(target) {
                    Some(crate::PlanCardPress::Section(_)) => "Open or close this plan section",
                    Some(crate::PlanCardPress::More) => "Show the whole plan",
                    _ => "Show this plan item in full",
                };
                row_area(row).map(|area| (label.to_owned(), "button", area))
            }
            ClickTarget::PlanCardChat(row) => self
                .plan_card_lines_now()
                .get(row)
                .and_then(|line| line.link)
                .map(|area| ("Open the chat doing this item".to_owned(), "link", area)),
            ClickTarget::PlanCardText => {
                let width = i32::try_from(self.width).unwrap_or(i32::MAX);
                self.read_plan_card_area(width)
                    .map(|area| ("Plan".to_owned(), "text", area))
            }
            ClickTarget::PlanView(control) => {
                let model = self.plan_view_model();
                let layout = model.as_ref().map(|model| &model.layout);
                match control {
                    PlanViewControl::Close => {
                        layout.map(|layout| ("Close the plan".to_owned(), "button", layout.close))
                    }
                    PlanViewControl::Page(page) => layout.and_then(|layout| {
                        let area = layout.pages.iter().find(|(shown, _)| *shown == page)?.1;
                        Some((page.label().to_owned(), "tab", area))
                    }),
                    PlanViewControl::Find => layout.map(|layout| {
                        (
                            panel_text("plan.view.find").to_owned(),
                            "button",
                            layout.find_button,
                        )
                    }),
                    PlanViewControl::Copy => layout.map(|layout| {
                        (
                            panel_text("plan.view.copy").to_owned(),
                            "button",
                            layout.copy,
                        )
                    }),
                    PlanViewControl::FindField => layout.and_then(|layout| {
                        layout
                            .find
                            .map(|area| ("Find in the plan".to_owned(), "text_field", area))
                    }),
                    PlanViewControl::Chat(row) => {
                        let panel = self.active_plan_view();
                        layout.zip(panel).and_then(|(layout, panel)| {
                            layout.row_area(panel.scroll, row).map(|area| {
                                ("Open the chat doing this item".to_owned(), "link", area)
                            })
                        })
                    }
                    PlanViewControl::Text | PlanViewControl::Card => {
                        layout.map(|layout| (self.plan_view_widget_label(), "dialog", layout.card))
                    }
                    PlanViewControl::Outside => {
                        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
                        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
                        Some((
                            "Close the plan".to_owned(),
                            "button",
                            Area {
                                x: self.sidebar_width.min(width - 1),
                                y: 0,
                                width: width.saturating_sub(self.sidebar_width).max(1),
                                height,
                            },
                        ))
                    }
                }
            }
            _ => return None,
        })
    }
}
