//! The menus a right click or the Menu key opens, one over the text and one on a tab, and the list
//! of syntaxes the status line opens. The shared
//! [`menu`] draws and places them; this says what is on them and what choosing does.
//!
//! A menu belongs to what it was opened on. Its rows are made once, when it opens, so nothing on
//! it moves or changes under the pointer, and a tab's menu names the tab by its record. Whether a
//! choice can still be carried out is looked at again when it is made.

use super::*;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::menu::{self, Anchor, Item, MenuStyle, Placed, Row, Viewport};
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_window::shell::{PointerEvent, BTN_RIGHT};

/// Where choosing from either menu is carried out.
pub const MENU_ACTION: WidgetSource = widget_source!(Action);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// One of the window's commands, on the tab in front.
    Run(Command),
    /// One of them on the lines the menu was opened over.
    Here(Command),
    /// One of them on the tab the menu was opened on.
    Tab(Command),
    OpenLink,
    CopyLink,
    /// Copy the words written on the tab.
    CopyTitle,
    /// Read the text in front as this, or as what it seems to be.
    Syntax(Option<Syntax>),
}

#[derive(Debug)]
enum Subject {
    Text {
        link: Option<Link>,
        /// Where the click landed, for the choices about the lines there: a
        /// selection kept elsewhere is not what they are about.
        at: Option<usize>,
    },
    Tab(String),
    /// What the text in front is coloured as, opened from where the status line says so.
    Syntax,
}

pub struct ContextMenu {
    subject: Subject,
    /// What **Point at...** calls the menu.
    pub name: String,
    pub rows: Vec<Row<Choice>>,
    /// The row the pointer or the arrow keys are on, and the one the button went down on.
    pub lit: Option<usize>,
    pub pressed: Option<usize>,
    anchor: (i32, i32),
    /// The part of the window the menu was last placed in.
    room: Rect,
    scroll: Viewport,
    /// The tab that was in front when the menu opened: it goes away with that tab.
    front: Option<String>,
}

/// The shared menu, wide enough for what the longest of these choices says.
pub fn style() -> MenuStyle {
    use seeddesk_ui::appearance::metric;
    MenuStyle {
        width: menu::Width::Measured {
            least: metric(190),
            most: metric(480),
        },
        ..MenuStyle::standard()
    }
}

impl App {
    /// Whether a panel stands over the window and takes what is done to it.
    pub(super) fn panel_open(&self) -> bool {
        self.modal.is_some() || self.spelling_panel_open() || self.choosing() || self.print.active()
    }

    /// The window in logical pixels, which a menu is placed in.
    fn menu_window(&self) -> Rect {
        view::logical(Rect::new(0, 0, self.width, self.height), self.scale)
    }

    pub(crate) fn close_context_menu(&mut self) {
        if self.context_menu.take().is_some() {
            self.redraw = true;
        }
    }

    /// Put the menu away once a panel opened over it or another tab came to the front.
    pub(crate) fn settle_context_menu(&mut self) {
        if self.context_menu.as_ref().is_some_and(|menu| {
            self.panel_open()
                || menu.front.as_deref() != self.active_tab().map(|tab| tab.record.id.as_str())
        }) {
            self.close_context_menu();
        }
    }

    /// Place the open menu. `syntax` is where the status line names the syntax, in logical pixels:
    /// the list of them stands above it and leaves it in sight.
    pub(crate) fn place_context_menu(
        &mut self,
        text: &Text,
        syntax: Option<Rect>,
    ) -> Option<Placed> {
        let mut room = self.menu_window();
        let menu = self.context_menu.as_mut()?;
        if let Some(named) = syntax.filter(|_| matches!(menu.subject, Subject::Syntax)) {
            room.height = named.y.max(0);
            menu.anchor = (named.right(), named.y);
        }
        let style = style();
        if menu.room != room {
            menu.room = room;
            if let Some(lit) = menu.lit {
                menu.scroll.reveal(&menu.rows, lit, room, &style);
            }
        }
        let anchor = Anchor::Point(menu.anchor.0, menu.anchor.1);
        Some(menu.scroll.layout(&menu.rows, anchor, room, text, &style))
    }

    /// A right click at a point in buffer pixels. Answers whether it opened a menu; elsewhere the
    /// click is left to the window's own **Copy text**.
    pub fn open_context_menu(&mut self, layout: &Layout, x: f64, y: f64) -> bool {
        if self.panel_open() {
            return false;
        }
        let control = view::control_at(layout, x, y);
        if !control.as_ref().is_some_and(|control| {
            self.moved_controls
                .enabled(control, seeddesk_ui::clock::behaviour())
        }) {
            return false;
        }
        let (across, down) = self.logical_point(x, y);
        let anchor = (across.floor() as i32, down.floor() as i32);
        match control {
            Some(Control::Editor) if self.picture().is_none() && self.active_tab().is_some() => {
                let link = match self.link_at(layout, x, y) {
                    Some(Pointed::Web(link)) => Some(link),
                    _ => None,
                };
                self.focus_draft();
                let offset = view::offset_at(self, layout, x, y);
                let reading = self.viewer();
                if let Some(tab) = self.active_tab_mut().filter(|tab| !tab.rendering()) {
                    let selections = tab.document.selections();
                    let keeps = if reading || tab.snapshot.is_some() {
                        !selections.is_empty()
                    } else {
                        offset.is_some_and(|offset| {
                            selections
                                .iter()
                                .any(|range| (range.start..=range.end).contains(&offset))
                        })
                    };
                    if let Some(offset) = offset.filter(|_| !keeps) {
                        tab.document.place_caret(offset, false);
                        self.forget_caret_geometry();
                    }
                }
                self.open_text_menu(link, offset, anchor);
            }
            Some(Control::Reference) => {
                let link = self.reference_link_at(layout, x, y);
                let offset = view::reference_offset_at(self, layout, x, y);
                let kept = self
                    .active_tab()
                    .and_then(|tab| tab.comparison.as_ref()?.left.selection())
                    .or_else(|| offset.map(|offset| offset..offset));
                if let Some(range) = kept {
                    self.select_reference(range);
                }
                self.open_text_menu(link, offset, anchor);
            }
            Some(Control::Tab(id) | Control::CloseTab(id)) => self.open_tab_menu(id, anchor),
            _ => return false,
        }
        true
    }

    /// The Menu key: the text's menu at the caret, on its first choice. Answers whether the text
    /// has the keys.
    pub fn open_context_menu_at_caret(&mut self, layout: &Layout) -> bool {
        if !self.text_has_keys() || self.picture().is_some() {
            return false;
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let (link, (x, y)) = if tab.rendering() {
            let margin = view::PAGE_MARGIN * self.scale.max(1);
            (None, (layout.text.x + margin, layout.text.y))
        } else {
            let document = tab.searched();
            let caret = document.caret();
            let link =
                rich_text::address_at(document.text(), caret).map(|(written, address)| Link {
                    address,
                    written: Some(written),
                    label: None,
                });
            let at = if self.reference_has_focus() {
                self.reference_caret_row()
                    .and_then(|(row, _)| view::reference_row(self, layout, row))
                    .map_or((layout.text.x, layout.text.y), |row| {
                        let affinity = crate::editor::editor_affinity(self, caret);
                        (row.caret_x(caret, affinity), row.y)
                    })
            } else {
                self.composition_source_caret(layout, caret)
            };
            (link, at)
        };
        // A caret scrolled out of the window opens its menu at the edge it lies past.
        let (top, bottom) = (layout.text.y, layout.text.bottom());
        let (left, right) = (layout.editor.x, layout.editor.right());
        let scale = self.scale.max(1);
        let anchor = (
            x.clamp(left, right.max(left)) / scale,
            (y + layout.line_height).clamp(top, bottom.max(top)) / scale,
        );
        self.open_text_menu(link, None, anchor);
        if let Some(menu) = &mut self.context_menu {
            menu.lit = menu::step(&menu.rows, None, true);
        }
        true
    }

    fn reference_link_at(&self, layout: &Layout, x: f64, y: f64) -> Option<Link> {
        let (index, _) = view::row_and_column_at(self, layout, x, y)?;
        let at = view::reference_row(self, layout, index)?.character_at(x)?;
        let left = &self.active_tab()?.comparison.as_ref()?.left;
        let (written, address) = rich_text::address_at(left.text(), at)?;
        Some(Link {
            address,
            written: Some(written),
            label: None,
        })
    }

    /// Whether something is selected that Copy would take.
    fn has_selected_text(&self) -> bool {
        self.active_tab().is_some_and(|tab| {
            if tab.rendering() {
                tab.page_selected().is_some()
            } else {
                !tab.searched().selections().is_empty()
            }
        })
    }

    fn text_command_offered(&self, command: Command) -> bool {
        self.command_available(command)
            && match command {
                Command::Copy => self.has_selected_text(),
                Command::Cut => self.caret_command_enabled() && self.has_selected_text(),
                Command::Paste => self.caret_command_enabled(),
                _ => true,
            }
    }

    /// Put the caret of the side that has the keyboard where a choice about lines was asked for.
    fn stand_at(&mut self, at: Option<usize>) {
        let (Some(at), Some(tab)) = (at, self.tabs.get_mut(self.active)) else {
            return;
        };
        match tab.comparison.as_mut().filter(|view| view.reference_focus) {
            Some(view) => view.left.place_caret(at, false),
            None => tab.document.place_caret(at, false),
        }
        self.forget_caret_geometry();
    }

    /// The choices about the lines a captured comparison left out, judged where the click landed.
    fn expansion_choices(&mut self, at: Option<usize>) -> Vec<(Item<Choice>, bool)> {
        if !self
            .active_tab()
            .and_then(|tab| tab.diff_pages.as_ref())
            .is_some_and(snapshot::Pages::offers_more)
        {
            return Vec::new();
        }
        let before = self.active_tab().map(|tab| tab.searched().cursors());
        self.stand_at(at);
        let choices = [
            (Command::ShowMoreLines, true),
            (Command::ShowWholeFile, false),
            (Command::OpenVersion, false),
        ]
        .map(|(command, first)| {
            let item = Item::new(Choice::Here(command), command.label())
                .enabled(self.command_available(command));
            (item, first)
        });
        if let Some((before, tab)) = before.zip(self.tabs.get_mut(self.active)) {
            match tab.comparison.as_mut().filter(|view| view.reference_focus) {
                Some(view) => view.left.set_cursors(before),
                None => tab.document.set_cursors(before),
            }
        }
        choices.into()
    }

    fn open_text_menu(&mut self, link: Option<Link>, at: Option<usize>, anchor: (i32, i32)) {
        // Choosing acts on the text, also when the search box had the keys.
        self.find.give_keys(false);
        let expansion = self.expansion_choices(at);
        let selected = !self.reference_has_focus()
            && self
                .active_tab()
                .is_some_and(|tab| !tab.rendering() && tab.document.selection().is_some());
        let (replace, check) = if selected {
            (Command::ReplaceInSelection, Command::CheckSpellingSelection)
        } else {
            (Command::ReplaceInFile, Command::CheckSpellingFile)
        };
        let run = |command: Command| {
            Item::new(Choice::Run(command), command.label())
                .enabled(self.text_command_offered(command))
        };
        let mut items = vec![
            (run(Command::Cut), true),
            (run(Command::Copy), false),
            (run(Command::Paste), false),
            (run(Command::SelectAll), false),
            (run(Command::Find), true),
            (run(replace), false),
            (run(check), false),
        ];
        if link.is_some() {
            for (choice, label, first) in [
                (Choice::OpenLink, "Open link", true),
                (Choice::CopyLink, "Copy link", false),
            ] {
                items.push((Item::new(choice, crate::messages::text(label)), first));
            }
        }
        items.extend(expansion);
        let rows = menu::grouped(items);
        let name = crate::messages::text("Menu for the text").to_owned();
        self.show_menu(Subject::Text { link, at }, name, rows, anchor);
    }

    fn open_tab_menu(&mut self, id: String, anchor: (i32, i32)) {
        let Some(tab) = self.tab_index(&id).map(|index| &self.tabs[index]) else {
            return;
        };
        let on_tab = |command: Command| {
            Item::new(Choice::Tab(command), command.label())
                .enabled(self.tab_command_enabled(command, &id))
        };
        let mut items = vec![
            (on_tab(Command::CloseTab), true),
            (on_tab(Command::CloseOtherTabs), false),
            (on_tab(Command::CloseTabsToRight), false),
        ];
        let mut group = true;
        if !self.viewer() && tab.snapshot.is_none() && tab.pictures.is_none() {
            if tab.record.backing.is_local() {
                items.push((on_tab(Command::Rename), group));
                group = false;
            }
            items.push((on_tab(Command::SaveAs), group));
            group = false;
        }
        items.push((
            if matches!(tab.record.backing, Backing::File { .. }) {
                on_tab(Command::CopyPath)
            } else {
                Item::new(Choice::CopyTitle, crate::messages::text("Copy text"))
            },
            group,
        ));
        let name =
            crate::messages::format("Menu for the tab {name}", &[("name", &tab.record.title())]);
        self.show_menu(Subject::Tab(id), name, menu::grouped(items), anchor);
    }

    /// The list of what the text in front can be read as, on what it is read as now.
    pub(super) fn open_syntax_menu(&mut self) {
        let Some(tab) = self.active_tab().filter(|tab| tab.pictures.is_none()) else {
            return;
        };
        let chosen = tab.syntax_override;
        let automatic = crate::messages::format(
            "Automatic ({syntax})",
            &[("syntax", tab.detected_syntax().name())],
        );
        let item = |syntax: Option<Syntax>, label: &str| {
            Item::new(Choice::Syntax(syntax), label).current(syntax == chosen)
        };
        let rows = menu::grouped(
            std::iter::once((item(None, &automatic), true)).chain(
                Syntax::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, syntax)| (item(Some(syntax), syntax.name()), index == 0)),
            ),
        );
        let lit = rows
            .iter()
            .position(|row| row.item().is_some_and(|item| item.current));
        let name = crate::messages::text("Syntax of the text").to_owned();
        self.show_menu(Subject::Syntax, name, rows, (0, 0));
        if let Some(menu) = &mut self.context_menu {
            menu.lit = lit;
        }
    }

    fn show_menu(
        &mut self,
        subject: Subject,
        name: String,
        rows: Vec<Row<Choice>>,
        anchor: (i32, i32),
    ) {
        self.note_input();
        self.cancel_composition();
        self.dismiss_tab_tip();
        self.drag = None;
        self.buttons.cancel();
        self.tab_reorder.cancel();
        self.hovered = None;
        self.link = None;
        self.task = None;
        self.pressed_link = None;
        self.page_press = None;
        self.last_editor_click = None;
        self.context_menu = Some(ContextMenu {
            subject,
            name,
            rows,
            lit: None,
            pressed: None,
            anchor,
            room: Rect::EMPTY,
            scroll: Viewport::new(),
            front: self.active_tab().map(|tab| tab.record.id.clone()),
        });
        self.redraw = true;
    }

    pub(super) fn choose_from_menu(&mut self, index: usize) {
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        self.redraw = true;
        let Some(choice) = menu.rows.get(index).and_then(Row::action) else {
            return;
        };
        match (choice, menu.subject) {
            (Choice::Run(command), _) => {
                if self.command_available(command) {
                    self.run_command(command);
                }
            }
            (Choice::Here(command), Subject::Text { at, .. }) => {
                self.stand_at(at);
                if self.command_available(command) {
                    self.run_command(command);
                }
            }
            (Choice::Syntax(syntax), _) => self.choose_syntax(syntax),
            (Choice::Tab(command), Subject::Tab(id)) => self.run_tab_command(command, &id),
            (Choice::CopyTitle, Subject::Tab(id)) => {
                if let Some(index) = self.tab_index(&id) {
                    let title = self.tabs[index].record.title();
                    self.effects.push(Effect::OfferClipboard(title));
                }
            }
            (
                Choice::OpenLink,
                Subject::Text {
                    link: Some(link), ..
                },
            ) => self.follow_link(link),
            (
                Choice::CopyLink,
                Subject::Text {
                    link: Some(link), ..
                },
            ) => {
                self.effects.push(Effect::OfferClipboard(link.address));
            }
            _ => {}
        }
    }

    /// A key while a menu is open, which is the menu's whatever it is.
    pub fn context_menu_key(&mut self, named: Option<Key>, repeat: bool) {
        let Some(menu) = &mut self.context_menu else {
            return;
        };
        self.redraw = true;
        menu.lit = match named {
            Some(Key::Up) => menu::step(&menu.rows, menu.lit, false),
            Some(Key::Down) => menu::step(&menu.rows, menu.lit, true),
            Some(Key::Home) => menu::step(&menu.rows, None, true),
            Some(Key::End) => menu::step(&menu.rows, None, false),
            Some(Key::Enter | Key::Space) if !repeat => {
                if let Some(index) = menu.lit {
                    self.choose_from_menu(index);
                }
                return;
            }
            Some(Key::Escape | Key::Menu) if !repeat => {
                self.close_context_menu();
                return;
            }
            _ => return,
        };
        if let Some(lit) = menu.lit {
            menu.scroll.reveal(&menu.rows, lit, menu.room, &style());
        }
    }

    /// The pointer while a menu is open, in logical pixels. Answers whether the menu took it: a
    /// press beside it puts it away and does nothing else, except that a right click goes on to
    /// open what stands there.
    pub fn context_menu_pointer(&mut self, layout: &Layout, event: &PointerEvent) -> bool {
        let (Some(menu), Some(placed)) = (&mut self.context_menu, &layout.menu) else {
            return false;
        };
        let window = menu.room;
        let (x, y) = event.position;
        let style = style();
        let item = placed.item_at(&menu.rows, x, y);
        self.redraw = true;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                if menu.scroll.held() {
                    menu.scroll.drag(placed, &menu.rows, window, &style, x, y);
                } else {
                    menu.lit = item;
                }
                true
            }
            PointerEventKind::Leave { .. } => {
                menu.lit = None;
                false
            }
            PointerEventKind::Press { button, .. } => {
                if !placed.holds(x, y) {
                    let again = *button == BTN_RIGHT;
                    self.close_context_menu();
                    return !again;
                }
                if *button == BTN_LEFT
                    && !menu.scroll.press(placed, &menu.rows, window, &style, x, y)
                {
                    menu.pressed = item;
                }
                true
            }
            PointerEventKind::Release { button, .. } => {
                if *button == BTN_LEFT {
                    menu.scroll.release();
                    if let Some(pressed) = menu.pressed.take().filter(|row| Some(*row) == item) {
                        // A greyed choice leaves the menu standing.
                        if menu.rows[pressed].choosable() {
                            self.choose_from_menu(pressed);
                        }
                    }
                }
                true
            }
            PointerEventKind::Axis { vertical, .. } => {
                if placed.holds(x, y) {
                    menu.scroll
                        .wheel(&menu.rows, window, &style, Wheel::of(vertical));
                    menu.lit = None;
                }
                true
            }
        }
    }
}
