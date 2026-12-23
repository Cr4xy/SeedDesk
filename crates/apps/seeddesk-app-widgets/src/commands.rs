//! Shared command table driving menus, toolbars, tooltips, the command palette, and shortcut help.
//! Actions remain app-defined; no app identities or launch recipes belong here.

use crate::{
    canvas::Canvas,
    controls::{self, ButtonStyle, Look},
    field::Field,
    field_input::{Host, View},
    geom::Rect,
    icon::{self, AnyPicture, Common},
    keys::{Key, KeyPress},
    menu,
    text::{Align, Text},
    theme,
};
use seeddesk_ui::{ButtonState, TextFieldModifiers};
use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use std::time::{Duration, Instant};

/// Standard palette and shortcut-help entries shared by the command UI and its host.
pub fn window_entries() -> Table<u32> {
    let mut palette = Command::new(
        WINDOW_COMMAND_START,
        crate::localization::text("Show commands"),
        Common::Command(crate::icon::CommandIcon::Select),
    )
    .shortcut(Shortcut::letter('p').ctrl().shift());
    palette.opens = Some(Mode::Palette);
    let help = Command::new(
        WINDOW_COMMAND_START + 1,
        crate::localization::text("Keyboard shortcuts"),
        Common::Command(crate::icon::CommandIcon::Help),
    )
    .shortcut(Shortcut::letter('?').ctrl().shift())
    .shortcut(Shortcut::letter('/').ctrl().shift())
    .shortcut_help();
    Table::new([palette, help])
}

/// Include target generation in K if backend IDs can be reused; retired numbers are never reused.
#[derive(Debug)]
pub struct Identities<K> {
    next: u32,
    current: std::collections::BTreeMap<K, u32>,
}

impl<K: Ord> Default for Identities<K> {
    fn default() -> Self {
        Self::with_start(0)
    }
}

impl<K: Ord> Identities<K> {
    pub fn with_start(first: u32) -> Self {
        Self {
            next: first,
            current: Default::default(),
        }
    }

    /// Reconcile a complete current target set. Duplicate keys are ambiguous
    /// and receive no action. Exhaustion never reuses a retired action number.
    pub fn reconcile(&mut self, keys: impl IntoIterator<Item = K>) {
        let mut counts = std::collections::BTreeMap::new();
        for key in keys {
            *counts.entry(key).or_insert(0_usize) += 1;
        }
        self.current.retain(|key, _| counts.get(key) == Some(&1));
        for (key, count) in counts {
            if count != 1 || self.current.contains_key(&key) || self.next >= DIVIDER_COMMAND {
                continue;
            }
            let action = self.next;
            self.next += 1;
            self.current.insert(key, action);
        }
    }

    pub fn action(&self, key: &K) -> Option<u32> {
        self.current.get(key).copied()
    }

    pub fn key(&self, action: u32) -> Option<&K> {
        self.current
            .iter()
            .find_map(|(key, id)| (*id == action).then_some(key))
    }
}

/// A key and its exact modifiers. Aliases are separate shortcuts on one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub key: KeyName,
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
    /// Allow extra modifiers while still requiring the declared modifiers.
    pub any_modifiers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyName {
    Letter(char),
    Named(Key),
    Function(u8),
}

impl Shortcut {
    pub const fn letter(letter: char) -> Self {
        Self {
            key: KeyName::Letter(letter),
            control: false,
            shift: false,
            alt: false,
            logo: false,
            any_modifiers: false,
        }
    }
    pub const fn named(key: Key) -> Self {
        Self {
            key: KeyName::Named(key),
            ..Self::letter(' ')
        }
    }
    pub const fn function(number: u8) -> Self {
        Self {
            key: KeyName::Function(number),
            ..Self::letter(' ')
        }
    }
    #[must_use]
    pub const fn ctrl(mut self) -> Self {
        self.control = true;
        self
    }
    #[must_use]
    pub const fn shift(mut self) -> Self {
        self.shift = true;
        self
    }
    #[must_use]
    pub const fn alt(mut self) -> Self {
        self.alt = true;
        self
    }
    #[must_use]
    pub const fn logo(mut self) -> Self {
        self.logo = true;
        self
    }
    #[must_use]
    pub const fn any_modifiers(mut self) -> Self {
        self.any_modifiers = true;
        self
    }
    pub fn matches(self, press: &KeyPress, keysym: u32) -> bool {
        let m = press.modifiers;
        ((self.any_modifiers
            && (!self.control || m.control)
            && (!self.shift || m.shift)
            && (!self.alt || m.alt)
            && (!self.logo || m.logo))
            || (!self.any_modifiers
                && self.control == m.control
                && self.shift == m.shift
                && self.alt == m.alt
                && self.logo == m.logo))
            && match self.key {
                KeyName::Letter(c) => press.letter.is_some_and(|p| p.eq_ignore_ascii_case(&c)),
                KeyName::Named(k) => {
                    press.named == Some(k) || Key::from_keysym_as_command(keysym) == Some(k)
                }
                KeyName::Function(n) => (1..=35).contains(&n) && keysym == 0xffbd + u32::from(n),
            }
    }
    pub fn label(self) -> String {
        let mut label = String::new();
        for (held, name) in [
            (self.control, crate::localization::text("Ctrl+")),
            (self.alt, crate::localization::text("Alt+")),
            (self.shift, crate::localization::text("Shift+")),
            (self.logo, crate::localization::text("Super+")),
        ] {
            if held {
                label.push_str(name);
            }
        }
        label.push_str(&match self.key {
            KeyName::Letter(' ') => crate::localization::text("Space").into(),
            KeyName::Letter(c) => c.to_uppercase().collect(),
            KeyName::Function(n) => format!("F{n}"),
            KeyName::Named(Key::PageUp) => crate::localization::text("Page Up").into(),
            KeyName::Named(Key::PageDown) => crate::localization::text("Page Down").into(),
            KeyName::Named(Key::Character) => crate::localization::text("Text").into(),
            KeyName::Named(k) => crate::localization::text(match k {
                Key::Up => "Up",
                Key::Down => "Down",
                Key::Left => "Left",
                Key::Right => "Right",
                Key::Home => "Home",
                Key::End => "End",
                Key::Enter => "Enter",
                Key::Escape => "Escape",
                Key::Tab => "Tab",
                Key::Backspace => "Backspace",
                Key::Delete => "Delete",
                Key::F2 => "F2",
                Key::F5 => "F5",
                Key::F6 => "F6",
                Key::F8 => "F8",
                Key::Menu => "Menu",
                Key::Space => "Space",
                Key::Plus => "Plus",
                Key::Minus => "Minus",
                Key::PageUp => "Page Up",
                Key::PageDown => "Page Down",
                Key::Character => "Text",
            })
            .into(),
        });
        label
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command<A> {
    pub action: A,
    pub name: String,
    pub icon: AnyPicture,
    pub shortcuts: Vec<Shortcut>,
    pub enabled: bool,
    pub checked: bool,
    pub toolbar: bool,
    /// Whether its button wears its name beside its picture on a toolbar that
    /// otherwise shows pictures alone ([`Command::labelled`]).
    pub toolbar_label: bool,
    /// Widest possible label text to reserve fixed button width (empty if the label never changes);
    /// see Command::room_for.
    pub toolbar_room: String,
    pub group: String,
    pub detail: String,
    pub opens: Option<Mode>,
    pub check_box: bool,
    pub window: Option<WindowAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    Print,
    Help,
    About,
}

impl<A> Command<A> {
    pub fn new(action: A, name: impl Into<String>, icon: impl Into<AnyPicture>) -> Self {
        Self {
            action,
            name: name.into(),
            icon: icon.into(),
            shortcuts: Vec::new(),
            enabled: true,
            checked: false,
            toolbar: false,
            toolbar_label: false,
            toolbar_room: String::new(),
            group: String::new(),
            detail: String::new(),
            opens: None,
            check_box: false,
            window: None,
        }
    }
    pub fn print(action: A) -> Self {
        let mut entry = Self::new(
            action,
            crate::localization::text(crate::localization::PRINT_LABEL),
            Common::Command(crate::icon::CommandIcon::Print),
        )
        .shortcut(Shortcut::letter('p').ctrl())
        .shortcut(Shortcut::letter('p').ctrl().logo())
        .shortcut(Shortcut::letter('p').ctrl().shift().logo())
        .group(crate::localization::text("File"));
        entry.window = Some(WindowAction::Print);
        entry
    }
    pub fn help(action: A) -> Self {
        let mut entry = Self::new(
            action,
            crate::localization::text("Help"),
            Common::Command(crate::icon::CommandIcon::Help),
        )
        .shortcut(Shortcut::letter('h').alt())
        .shortcut(Shortcut::letter('h').alt().shift())
        .group(crate::localization::text("Help"));
        entry.window = Some(WindowAction::Help);
        entry
    }
    pub fn about(action: A) -> Self {
        let mut entry = Self::new(
            action,
            crate::localization::text("About…"),
            Common::Command(crate::icon::CommandIcon::Help),
        )
        .group(crate::localization::text("Help"));
        entry.window = Some(WindowAction::About);
        entry
    }
    #[must_use]
    pub fn shortcut(mut self, key: Shortcut) -> Self {
        self.shortcuts.push(key);
        self
    }
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    #[must_use]
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
    #[must_use]
    pub fn toolbar(mut self) -> Self {
        self.toolbar = true;
        self
    }
    /// Show the label beside the icon even in icon-only toolbars, for commands identified by name
    /// rather than icon.
    #[must_use]
    pub fn labelled(mut self) -> Self {
        self.toolbar_label = true;
        self
    }
    /// Reserve width for widest so dynamic labels (e.g. Compress/Extract) keep a fixed button width
    /// without shifting subsequent toolbar items.
    #[must_use]
    pub fn room_for(mut self, widest: impl Into<String>) -> Self {
        self.toolbar_room = widest.into();
        self
    }
    #[must_use]
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }
    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
    #[must_use]
    pub fn shortcut_help(mut self) -> Self {
        self.opens = Some(Mode::Shortcuts);
        self
    }
    pub fn caption(&self) -> String {
        let mut name = self.name.clone();
        if let Some(key) = self.shortcuts.first() {
            name.push_str(&format!(" ({})", key.label()));
        }
        name
    }
    pub fn tooltip(&self) -> String {
        let mut name = self.caption();
        if !self.detail.is_empty() {
            name.push_str(" — ");
            name.push_str(&self.detail);
        }
        name
    }
}

#[derive(Clone, Debug)]
pub struct Table<A> {
    pub commands: Vec<Command<A>>,
}
impl<A> Default for Table<A> {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
        }
    }
}
impl<A: Copy + PartialEq> Table<A> {
    pub fn new(commands: impl IntoIterator<Item = Command<A>>) -> Self {
        Self {
            commands: commands.into_iter().collect(),
        }
    }
    pub fn map<B: Copy + PartialEq>(self, mut action: impl FnMut(A) -> B) -> Table<B> {
        Table::new(self.commands.into_iter().map(|c| Command {
            action: action(c.action),
            name: c.name,
            icon: c.icon,
            shortcuts: c.shortcuts,
            enabled: c.enabled,
            checked: c.checked,
            toolbar: c.toolbar,
            toolbar_label: c.toolbar_label,
            toolbar_room: c.toolbar_room,
            group: c.group,
            detail: c.detail,
            opens: c.opens,
            check_box: c.check_box,
            window: c.window,
        }))
    }
    pub fn get(&self, action: A) -> Option<&Command<A>> {
        self.commands.iter().find(|c| c.action == action)
    }
    /// Resolves a key press to a command, preferring enabled matches over disabled ones so a
    /// disabled binding never shadows an active one. Returns a disabled match only if no enabled
    /// command matches; callers must consume that key without executing it.
    pub fn matching(&self, press: &KeyPress, keysym: u32) -> Option<&Command<A>> {
        let mut matches = self
            .commands
            .iter()
            .filter(|c| c.shortcuts.iter().any(|s| s.matches(press, keysym)));
        let first = matches.next()?;
        if first.enabled {
            return Some(first);
        }
        Some(matches.find(|c| c.enabled).unwrap_or(first))
    }
    pub fn matching_press(&self, press: &KeyPress) -> Option<&Command<A>> {
        let symbol = press
            .named
            .map(|k| k.keysym(None))
            .or_else(|| press.letter.map(|c| c as u32))
            .unwrap_or(0);
        self.matching(press, symbol)
    }
    pub fn menu(&self, actions: impl IntoIterator<Item = A>) -> Vec<menu::Row<A>> {
        actions
            .into_iter()
            .filter_map(|a| self.get(a))
            .map(|c| {
                let mut item = menu::Item::new(c.action, &c.name)
                    .enabled(c.enabled)
                    .current(c.checked)
                    .icon(c.icon);
                let keys = c
                    .shortcuts
                    .iter()
                    .map(|s| s.label())
                    .collect::<Vec<_>>()
                    .join(", ");
                let detail = match (c.detail.is_empty(), keys.is_empty()) {
                    (true, _) => keys,
                    (_, true) => c.detail.clone(),
                    _ => format!("{} — {}", c.detail, keys),
                };
                if !detail.is_empty() {
                    item = item.detail(detail);
                }
                menu::Row::Item(item)
            })
            .collect()
    }
    pub fn help_text(&self) -> String {
        self.commands
            .iter()
            .map(|c| {
                let keys = c
                    .shortcuts
                    .iter()
                    .map(|s| s.label())
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut line = c.name.clone();
                if !keys.is_empty() {
                    line.push_str(&format!(" ({keys})"));
                }
                if !c.detail.is_empty() {
                    line.push_str(" — ");
                    line.push_str(&c.detail);
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn filtered(&self, query: &str) -> Vec<&Command<A>> {
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        self.commands
            .iter()
            .filter(|c| {
                let text = format!("{} {} {}", c.name, c.group, c.detail).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect()
    }
    /// Visible buttons and everything that folds into More, in declaration order.
    pub fn toolbar(&self, area: Rect, text: &Text) -> Toolbar<A> {
        self.toolbar_with(area, text, false)
    }
    pub fn toolbar_with(&self, area: Rect, text: &Text, icons_only: bool) -> Toolbar<A> {
        self.place_toolbar(area, self.toolbar_widths(text, icons_only), icons_only)
    }
    /// How wide the toolbar is with every one of its buttons showing, so a
    /// layout can give it that room and the rest to what stands beside it.
    pub fn toolbar_width(&self, text: &Text, icons_only: bool) -> i32 {
        self.toolbar_widths(text, icons_only)
            .iter()
            .map(|width| width + 4)
            .sum::<i32>()
            .saturating_sub(4)
    }
    fn toolbar_widths(&self, text: &Text, icons_only: bool) -> Vec<i32> {
        self.commands
            .iter()
            .filter(|c| c.toolbar)
            .map(|c| {
                let size = ButtonStyle::standard(Look::Plain).label_size;
                if icons_only && !c.toolbar_label {
                    36
                } else {
                    (text
                        .measure(&c.name, size)
                        .max(text.measure(&c.toolbar_room, size))
                        + 40)
                        .max(72)
                }
            })
            .collect()
    }
    pub fn toolbar_icons(&self, area: Rect) -> Toolbar<A> {
        self.place_toolbar(
            area,
            self.commands
                .iter()
                .filter(|c| c.toolbar)
                .map(|_| 36)
                .collect(),
            true,
        )
    }
    fn place_toolbar(&self, area: Rect, widths: Vec<i32>, icons_only: bool) -> Toolbar<A> {
        let candidates: Vec<_> = self.commands.iter().filter(|c| c.toolbar).collect();
        let total: i32 = widths.iter().map(|w| w + 4).sum::<i32>().saturating_sub(4);
        let limit = area.right() - if total > area.width { 40 } else { 0 };
        let mut x = area.x;
        let mut buttons = Vec::new();
        let mut overflow = Vec::new();
        for (c, w) in candidates.iter().zip(widths) {
            if overflow.is_empty() && x + w <= limit {
                buttons.push((c.action, Rect::new(x, area.y, w, area.height)));
                x += w + 4;
            } else {
                overflow.push(c.action);
            }
        }
        let more = (!overflow.is_empty()).then(|| {
            Rect::new(
                (area.right() - 36).max(area.x),
                area.y,
                area.width.clamp(0, 36),
                area.height,
            )
        });
        Toolbar {
            buttons,
            overflow,
            more,
            icons_only,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Toolbar<A> {
    pub buttons: Vec<(A, Rect)>,
    pub overflow: Vec<A>,
    pub more: Option<Rect>,
    pub icons_only: bool,
}
impl<A: Copy + PartialEq> Toolbar<A> {
    pub fn action_at(&self, table: &Table<A>, x: f64, y: f64) -> Option<A> {
        self.buttons
            .iter()
            .find(|(_, r)| r.holds(x, y))
            .and_then(|(a, _)| table.get(*a))
            .filter(|c| c.enabled)
            .map(|c| c.action)
    }
    pub fn tooltip_at(&self, table: &Table<A>, x: f64, y: f64) -> Option<String> {
        self.buttons
            .iter()
            .find(|(_, r)| r.holds(x, y))
            .and_then(|(a, _)| table.get(*a))
            .map(Command::tooltip)
    }
    pub fn paint(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        table: &Table<A>,
        pointer: Option<(f64, f64)>,
    ) {
        self.paint_pressed(canvas, text, table, pointer, None, false);
    }
    pub fn paint_pressed(
        &self,
        canvas: &mut Canvas,
        text: &Text,
        table: &Table<A>,
        pointer: Option<(f64, f64)>,
        pressed: Option<A>,
        more_pressed: bool,
    ) {
        for (action, area) in &self.buttons {
            let Some(c) = table.get(*action) else {
                continue;
            };
            let hovered = pointer.is_some_and(|(x, y)| area.holds(x, y));
            let state = if !c.enabled {
                ButtonState::Disabled
            } else if hovered && pressed == Some(*action) {
                ButtonState::Pressed
            } else if hovered {
                ButtonState::Hovered
            } else {
                ButtonState::Idle
            };
            if c.check_box {
                controls::styled_check_box(
                    canvas,
                    text,
                    *area,
                    &c.name,
                    c.checked,
                    state,
                    &controls::CheckBoxStyle::standard(),
                );
                continue;
            }
            controls::button(
                canvas,
                text,
                *area,
                "",
                &ButtonStyle::standard(if c.checked {
                    Look::Primary
                } else {
                    Look::Plain
                }),
                state,
            );
            // An icon-only button centres its icon; a labelled one keeps it in
            // the slot before the label, which starts 32 pixels in.
            let labelled = !self.icons_only || c.toolbar_label;
            let icon_x = if labelled {
                area.x + 8
            } else {
                area.x + (area.width - 18) / 2
            };
            icon::draw(
                canvas,
                Rect::new(icon_x, area.y + (area.height - 18) / 2, 18, 18),
                &c.icon,
                if c.enabled {
                    theme::role_text()
                } else {
                    theme::role_text_muted()
                },
            );
            if labelled {
                text.draw_in(
                    canvas,
                    Rect::new(area.x + 32, area.y, area.width - 36, area.height),
                    Align::Left,
                    &c.name,
                    ButtonStyle::standard(Look::Plain).label_size,
                    if c.enabled {
                        theme::role_text()
                    } else {
                        theme::role_text_muted()
                    },
                );
            }
        }
        if let Some(area) = self.more {
            controls::button(
                canvas,
                text,
                area,
                "…",
                &ButtonStyle::standard(Look::Plain),
                if pointer.is_some_and(|(x, y)| area.holds(x, y)) {
                    if more_pressed {
                        ButtonState::Pressed
                    } else {
                        ButtonState::Hovered
                    }
                } else {
                    ButtonState::Idle
                },
            );
        }
    }
    pub fn overflow_menu(&self, table: &Table<A>) -> Vec<menu::Row<A>> {
        table.menu(self.overflow.iter().copied())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ToolbarArea {
    pub area: Rect,
    pub icons_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarPress {
    Command(u32),
    More,
}

pub struct Overlay {
    pub mode: Option<Mode>,
    pub query: Field,
    selected: usize,
    scroll: crate::scroll_view::ScrollView,
    area: Rect,
    text: Text,
    overflow_skip: usize,
    anchor: Rect,
    bar_pressed: Option<BarPress>,
    bar_pressed_caption: Option<(Rect, String)>,
    /// Tracks any press starting on the toolbar (even unarmed) so its release never reaches the
    /// window.
    bar_gesture: bool,
    /// The buttons whose press went to the window: their releases are the
    /// window's too, whatever the pointer is over or has opened since.
    window_buttons: std::collections::BTreeSet<u32>,
    bar_pointer: Option<(f64, f64)>,
    /// The toolbar button under it, which is drawn lit.
    bar_lit: Option<Rect>,
    row_pressed: Option<Box<dyn std::any::Any>>,
    /// Touchpad distance short of a whole row, kept between packets while it
    /// still belongs to the same list ([`SelectionWheelKey`]).
    selection_wheel: crate::scroll_view::WheelAccumulator,
    selection_wheel_key: Option<SelectionWheelKey>,
    bar_help: crate::tooltip::Hover<(Rect, String)>,
    bar_window: Rect,
}
/// What a retained partial wheel row was scrolling: the open list, the query
/// text that filtered it (not the caret), the overflow's first button and how
/// many choices there were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionWheelKey {
    mode: Option<Mode>,
    query: (u64, u64),
    overflow_skip: usize,
    choices: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Palette,
    Shortcuts,
    Overflow,
}
impl Overlay {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            mode: None,
            query: Field::new(""),
            selected: 0,
            scroll: crate::scroll_view::ScrollView::new(),
            area: Rect::new(0, 0, 1, 1),
            text: Text::new()?,
            overflow_skip: 0,
            anchor: Rect::EMPTY,
            bar_pressed: None,
            bar_pressed_caption: None,
            bar_gesture: false,
            window_buttons: Default::default(),
            bar_pointer: None,
            bar_lit: None,
            row_pressed: None,
            selection_wheel: crate::scroll_view::WheelAccumulator::new(),
            selection_wheel_key: None,
            bar_help: crate::tooltip::Hover::new(),
            bar_window: Rect::EMPTY,
        })
    }
    pub fn open(&mut self, mode: Mode) {
        self.dismiss_help();
        self.bar_pressed = None;
        self.bar_pressed_caption = None;
        self.bar_gesture = false;
        self.mode = Some(mode);
        self.query = Field::new("");
        self.selected = 0;
        self.scroll.reset();
        self.row_pressed = None;
        self.reset_selection_wheel();
    }
    fn reset_selection_wheel(&mut self) {
        self.selection_wheel.reset();
        self.selection_wheel_key = None;
    }
    fn choices<'a, A: Copy + PartialEq>(&self, table: &'a Table<A>) -> Vec<&'a Command<A>> {
        match self.mode {
            Some(Mode::Overflow) => table
                .commands
                .iter()
                .filter(|c| c.toolbar)
                .skip(self.overflow_skip)
                .collect(),
            Some(Mode::Shortcuts) => table
                .filtered(self.query.text())
                .into_iter()
                .filter(|c| !c.shortcuts.is_empty())
                .collect(),
            _ => table.filtered(self.query.text()),
        }
    }
    pub const fn text(&self) -> &Text {
        &self.text
    }
    pub fn toolbar(&self, table: &Table<u32>, area: ToolbarArea) -> Toolbar<u32> {
        table.toolbar_with(area.area, &self.text, area.icons_only)
    }
    /// Start the shared hover delay on the caller's clock. Disabled buttons
    /// still explain their command; a press or key dismisses that explanation.
    pub fn toolbar_hover(
        &mut self,
        table: &Table<u32>,
        area: ToolbarArea,
        pointer: Option<(f64, f64)>,
        now: Instant,
    ) -> bool {
        let bar = self.toolbar(table, area);
        let tip = pointer.and_then(|(x, y)| {
            bar.buttons
                .iter()
                .find(|(_, r)| r.holds(x, y))
                .and_then(|(action, r)| table.get(*action).map(|c| (*r, c.tooltip())))
                .or_else(|| {
                    bar.more
                        .filter(|r| r.holds(x, y))
                        .map(|r| (r, crate::localization::text("More commands").into()))
                })
        });
        self.bar_help.pointer_over(tip, now)
    }
    pub fn dismiss_help(&mut self) -> bool {
        self.bar_help.dismiss()
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        self.bar_help.tick(now)
    }
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.bar_help.wait(now)
    }
    pub fn is_visible(&self) -> bool {
        self.mode.is_some() || self.bar_help.shown().is_some()
    }
    fn tooltip(&self) -> Option<crate::tooltip::Tooltip> {
        self.bar_help.shown().map(|(anchor, words)| {
            crate::tooltip::lay_out(
                &self.text,
                &crate::tooltip::Tip::words(words),
                *anchor,
                self.bar_window,
                crate::tooltip::Style::standard(),
            )
        })
    }
    /// Buttons activate on release over the same button. Releases route to whichever surface owned
    /// the press (toolbar vs window), and while window_holds() is true the window also keeps
    /// pointer motion.
    pub fn toolbar_pointer(
        &mut self,
        table: &Table<u32>,
        area: ToolbarArea,
        x: f64,
        y: f64,
        pressed: Option<bool>,
    ) -> (bool, Option<u32>) {
        self.bar_pointer = area.area.holds(x, y).then_some((x, y));
        let bar = self.toolbar(table, area);
        let target = bar
            .buttons
            .iter()
            .find(|(_, r)| r.holds(x, y))
            .map(|(action, _)| BarPress::Command(*action))
            .or_else(|| bar.more.filter(|r| r.holds(x, y)).map(|_| BarPress::More));
        self.bar_lit = bar
            .buttons
            .iter()
            .map(|(_, area)| *area)
            .chain(bar.more)
            .find(|area| self.bar_pointer.is_some() && area.holds(x, y));
        if pressed == Some(true) {
            // Only a command available at the press may act on its release:
            // a disabled button that background work enables while it is
            // held needs a fresh press. The press is still the toolbar's.
            let armed = target.filter(|press| match press {
                BarPress::Command(action) => table.get(*action).is_some_and(|c| c.enabled),
                BarPress::More => true,
            });
            self.bar_gesture = area.area.holds(x, y);
            self.window_button(BTN_LEFT, !self.bar_gesture);
            self.bar_pressed = armed;
            self.bar_pressed_caption = bar
                .buttons
                .iter()
                .find(|(action, rect)| {
                    Some(BarPress::Command(*action)) == armed && rect.holds(x, y)
                })
                .and_then(|(action, rect)| {
                    table.get(*action).map(|entry| (*rect, entry.name.clone()))
                });
            return (area.area.holds(x, y), None);
        }
        if pressed == Some(false) {
            let armed = self.bar_pressed.take();
            let caption = self.bar_pressed_caption.take();
            let gesture = std::mem::take(&mut self.bar_gesture);
            self.window_button(BTN_LEFT, false);
            if armed.is_some() && armed == target {
                match target {
                    Some(BarPress::Command(action)) => {
                        return (
                            true,
                            table
                                .get(action)
                                .filter(|c| {
                                    c.enabled
                                        && bar.buttons.iter().any(|(id, rect)| {
                                            *id == action
                                                && caption.as_ref().is_some_and(
                                                    |(pressed_rect, name)| {
                                                        rect == pressed_rect && c.name == *name
                                                    },
                                                )
                                        })
                                })
                                .map(|c| c.action),
                        )
                    }
                    Some(BarPress::More) => {
                        self.open(Mode::Overflow);
                        self.anchor = bar.more.unwrap();
                        self.overflow_skip = bar.buttons.len();
                    }
                    None => {}
                }
            }
            return (gesture, None);
        }
        (area.area.holds(x, y) && !self.window_holds(), None)
    }
    /// The toolbar button drawn lit under the pointer: as it changes, the one
    /// left and the one entered are all that looks different.
    pub const fn toolbar_lit(&self) -> Option<Rect> {
        self.bar_lit
    }
    /// A press of `button` went to the window, or the window's press of it
    /// ended. Answers whether the window held it.
    pub fn window_button(&mut self, button: u32, down: bool) -> bool {
        if down {
            !self.window_buttons.insert(button)
        } else {
            self.window_buttons.remove(&button)
        }
    }
    pub fn window_holds(&self) -> bool {
        !self.window_buttons.is_empty()
    }
    /// The window's presses ended without their releases: the pointer left,
    /// or went away.
    pub fn forget_window_buttons(&mut self) {
        self.window_buttons.clear();
    }
    pub fn pointer_left(&mut self) -> bool {
        self.bar_pointer = None;
        self.bar_lit = None;
        self.bar_pressed = None;
        self.bar_pressed_caption = None;
        self.bar_gesture = false;
        self.window_buttons.clear();
        self.dismiss_help()
    }
    pub fn toolbar_cursor(
        &self,
        table: &Table<u32>,
        area: ToolbarArea,
        x: f64,
        y: f64,
    ) -> crate::input::CursorShape {
        let bar = self.toolbar(table, area);
        let enabled = bar.more.is_some_and(|r| r.holds(x, y))
            || bar
                .buttons
                .iter()
                .any(|(action, r)| r.holds(x, y) && table.get(*action).is_some_and(|c| c.enabled));
        crate::input::CursorShape::for_button(enabled.then_some(ButtonState::Hovered))
    }
    pub fn paint_toolbar(
        &mut self,
        canvas: &mut Canvas,
        table: &Table<u32>,
        area: ToolbarArea,
        pointer: Option<(f64, f64)>,
    ) {
        self.text.set_scale(canvas.scale());
        canvas.fill(area.area, theme::role_chrome());
        self.toolbar(table, area).paint_pressed(
            canvas,
            &self.text,
            table,
            pointer.or(self.bar_pointer),
            match self.bar_pressed {
                Some(BarPress::Command(action)) => Some(action),
                _ => None,
            },
            self.bar_pressed == Some(BarPress::More),
        );
    }
    pub fn inspect_toolbar(
        &self,
        table: &Table<u32>,
        area: ToolbarArea,
        x: f64,
        y: f64,
    ) -> Option<crate::widget::WidgetInspectionPayload> {
        if let Some(tip) = self.tooltip() {
            let mut h = crate::widget::Hierarchy::new();
            if tip.inspect(&mut h, x, y, crate::widget_source!(Definition)) {
                return h.finish(x, y);
            }
        }
        if !area.area.holds(x, y) {
            return None;
        }
        let sources = [
            crate::widget_source!(Definition),
            crate::widget_source!(Draw),
            crate::widget_source!(HitTest),
        ];
        let mut h = crate::widget::Hierarchy::new();
        h.push_rect(
            crate::localization::text("Command toolbar"),
            "toolbar",
            false,
            area.area,
            &sources,
        );
        let bar = self.toolbar(table, area);
        for (action, rect) in &bar.buttons {
            if rect.holds(x, y) {
                if let Some(c) = table.get(*action) {
                    h.push_rect(
                        &c.name,
                        if c.check_box { "checkbox" } else { "button" },
                        c.enabled,
                        *rect,
                        &sources,
                    );
                }
            }
        }
        if let Some(rect) = bar.more.filter(|r| r.holds(x, y)) {
            h.push_rect(
                crate::localization::text("More commands"),
                "button",
                true,
                rect,
                &sources,
            );
        }
        h.finish(x, y)
    }
    /// Add the exact shared-toolbar provider to an app's bounded inventory.
    /// Unknown or truncated app coverage remains explicit.
    pub fn toolbar_inventory(
        &self,
        base: impl seeddesk_app_ui::inventory::InventoryAnswer,
        table: &Table<u32>,
        area: ToolbarArea,
        max_nodes: u32,
    ) -> Option<serde_json::Value> {
        let bar = self.toolbar(table, area);
        let areas = std::iter::once(area.area)
            .chain(bar.buttons.iter().map(|(_, r)| *r))
            .chain(bar.more)
            .chain(self.tooltip().map(|tip| tip.area));
        let extra = seeddesk_app_ui::inventory::collect(
            seeddesk_app_ui::build_identity::build_id(),
            max_nodes,
            areas.filter(|r| !r.is_empty()).map(|r| {
                (
                    f64::from(r.x) + f64::from(r.width) / 2.0,
                    f64::from(r.y) + f64::from(r.height) / 2.0,
                )
            }),
            |x, y| self.inspect_toolbar(table, area, x, y),
            &[],
            |n| {
                let mut facts = n.interaction();
                if let Some(command) = table.commands.iter().find(|c| c.name == n.label) {
                    if command.check_box || command.checked {
                        facts.checked = Some(command.checked);
                    }
                }
                facts
            },
        );
        inventory::compose(base, extra, max_nodes)
    }
    fn overflow_menu<A: Copy + PartialEq>(
        &self,
        table: &Table<A>,
        window: Rect,
    ) -> (Vec<menu::Row<A>>, menu::Placed) {
        let choices = self.choices(table);
        let capacity = ((window.height - self.anchor.bottom() - 8).max(window.height / 2)
            / menu::MenuStyle::standard().detail_row_height.max(1))
        .max(1) as usize;
        let rows = table.menu(
            choices
                .into_iter()
                .skip(self.scroll.offset())
                .take(capacity)
                .map(|c| c.action),
        );
        let placed = menu::layout(
            &rows,
            menu::Anchor::Under(self.anchor),
            window,
            &self.text,
            &menu::MenuStyle::standard(),
        );
        (rows, placed)
    }
    pub fn close(&mut self) {
        self.mode = None;
        self.row_pressed = None;
        self.bar_gesture = false;
        self.reset_selection_wheel();
    }
    pub fn opener(press: &KeyPress) -> Option<Mode> {
        window_entries().matching_press(press).and_then(|c| c.opens)
    }
    pub fn key<A: Copy + PartialEq>(&mut self, table: &Table<A>, press: &KeyPress) -> Option<A> {
        if press.named.is_some() {
            self.reset_selection_wheel();
        }
        let choices = self.choices(table);
        self.selected = self.selected.min(choices.len().saturating_sub(1));
        match press.named {
            Some(Key::Escape) => self.close(),
            Some(Key::Down) => {
                if !choices.is_empty() {
                    self.selected = (self.selected + 1) % choices.len();
                }
            }
            Some(Key::Up) => {
                if !choices.is_empty() {
                    self.selected = (self.selected + choices.len() - 1) % choices.len();
                }
            }
            Some(Key::Home) => self.selected = 0,
            Some(Key::End) => self.selected = choices.len().saturating_sub(1),
            Some(Key::PageUp) => self.selected = self.selected.saturating_sub(8),
            Some(Key::PageDown) => {
                self.selected = (self.selected + 8).min(choices.len().saturating_sub(1))
            }
            Some(Key::Enter) if matches!(self.mode, Some(Mode::Palette | Mode::Overflow)) => {
                if let Some(c) = choices.get(self.selected).filter(|c| c.enabled) {
                    let a = c.action;
                    self.close();
                    return Some(a);
                }
            }
            _ => {}
        }
        None
    }
    fn panel(&self, window: Rect) -> Rect {
        let w = window.width.min(620);
        let h = window.height.min(480);
        Rect::new(
            window.x + (window.width - w) / 2,
            window.y + (window.height - h) / 3,
            w,
            h,
        )
    }
    fn palette_rows(panel: Rect) -> usize {
        ((panel.height - 92) / 32).max(0) as usize
    }
    pub fn paint<A: Copy + PartialEq>(
        &mut self,
        canvas: &mut Canvas,
        window: Rect,
        table: &Table<A>,
    ) {
        self.text.set_scale(canvas.scale());
        self.bar_window = window;
        if self.mode.is_none() {
            if let Some(tip) = self.tooltip() {
                tip.paint(canvas, &self.text);
            }
            return;
        }
        if self.mode == Some(Mode::Overflow) {
            let count = self.choices(table).len();
            self.selected = self.selected.min(count.saturating_sub(1));
            let capacity = ((window.height - self.anchor.bottom() - 8).max(window.height / 2)
                / menu::MenuStyle::standard().detail_row_height.max(1))
            .max(1) as usize;
            self.scroll.reveal(
                self.selected,
                1,
                crate::scroll_view::Extent::new(count, capacity),
            );
            let (rows, placed) = self.overflow_menu(table, window);
            menu::paint(
                canvas,
                &self.text,
                &placed,
                &rows,
                Some(self.selected - self.scroll.offset()),
                None,
                &menu::MenuStyle::standard(),
                1.0,
            );
            return;
        }
        canvas.fill_blended(
            window,
            theme::role_scrim(),
            theme::role_command_palette_scrim_alpha(),
        );
        let panel = self.panel(window);
        canvas.fill(panel, theme::role_chrome());
        self.area = Rect::new(panel.x + 12, panel.y + 44, (panel.width - 24).max(0), 32);
        text_title(
            &self.text,
            canvas,
            Rect::new(panel.x + 12, panel.y + 8, panel.width - 24, 28),
            if self.mode == Some(Mode::Palette) {
                crate::localization::text("Commands")
            } else {
                crate::localization::text("Keyboard shortcuts")
            },
        );
        controls::field(canvas, &self.text, self.area, &self.query, true);
        let choices = self.choices(table);
        let capacity = Self::palette_rows(panel);
        self.selected = self.selected.min(choices.len().saturating_sub(1));
        self.scroll.reveal(
            self.selected,
            1,
            crate::scroll_view::Extent::new(choices.len(), capacity),
        );
        for (i, c) in choices
            .iter()
            .enumerate()
            .skip(self.scroll.offset())
            .take(capacity)
        {
            let row = Rect::new(
                panel.x + 12,
                panel.y + 84 + (i - self.scroll.offset()) as i32 * 32,
                panel.width - 24,
                32,
            );
            if i == self.selected {
                canvas.fill(row, theme::role_button_idle());
            }
            icon::draw(
                canvas,
                Rect::new(row.x + 4, row.y + 7, 18, 18),
                &c.icon,
                theme::role_text_muted(),
            );
            let colour = if c.enabled {
                theme::role_text()
            } else {
                theme::role_text_muted()
            };
            self.text.draw_in(
                canvas,
                Rect::new(row.x + 30, row.y, row.width - 160, row.height),
                Align::Left,
                &c.name,
                14.0,
                colour,
            );
            if !c.shortcuts.is_empty() {
                self.text.draw_in(
                    canvas,
                    Rect::new(row.right() - 152, row.y, 148, row.height),
                    Align::Right,
                    &c.shortcuts
                        .iter()
                        .map(|s| s.label())
                        .collect::<Vec<_>>()
                        .join(", "),
                    12.0,
                    colour,
                );
            }
        }
        if choices.is_empty() {
            text_title(
                &self.text,
                canvas,
                Rect::new(panel.x + 12, panel.y + 84, panel.width - 24, 32),
                crate::localization::text("No matching commands"),
            );
        }
    }
    /// Scroll the command list; field input never reaches the window underneath.
    pub fn scroll<A: Copy + PartialEq>(&mut self, table: &Table<A>, rows: i32) {
        self.scroll_selection(table, rows as isize);
    }
    /// The same shared wheel policy as a scroll view; rows remain whole, and
    /// touchpad distance short of a row is kept until it makes one, for as
    /// long as the same list is showing.
    pub fn wheel<A: Copy + PartialEq>(
        &mut self,
        table: &Table<A>,
        wheel: crate::scroll_view::Wheel,
    ) {
        let row_height = if self.mode == Some(Mode::Overflow) {
            menu::MenuStyle::standard().detail_row_height
        } else {
            32
        };
        let choices = self.choices(table).len();
        let key = SelectionWheelKey {
            mode: self.mode,
            query: self.query.content_token(),
            overflow_skip: self.overflow_skip,
            choices,
        };
        if self.selection_wheel_key != Some(key) {
            self.selection_wheel.reset();
            self.selection_wheel_key = Some(key);
        }
        let rows = self
            .selection_wheel
            .distance(wheel, 3, f64::from(row_height.max(1)));
        let before = self.selected;
        self.scroll_selection(table, rows);
        // Pushing past either end keeps no distance to spend later on the
        // way back.
        if rows != 0 && self.selected == before {
            self.selection_wheel.reset();
        }
    }
    fn scroll_selection<A: Copy + PartialEq>(&mut self, table: &Table<A>, rows: isize) {
        let mut selected = crate::scroll_view::ScrollView::at(self.selected);
        selected.scroll_by(
            rows,
            crate::scroll_view::Extent::new(self.choices(table).len(), 1),
        );
        self.selected = selected.offset();
    }
    fn row_at<A: Copy + PartialEq>(
        &self,
        table: &Table<A>,
        window: Rect,
        x: f64,
        y: f64,
    ) -> Option<usize> {
        if self.mode == Some(Mode::Overflow) {
            let (rows, placed) = self.overflow_menu(table, window);
            return placed
                .areas()
                .skip(1)
                .enumerate()
                .find(|(_, r)| r.holds(x, y))
                .and_then(|(i, _)| {
                    rows.get(i)
                        .and_then(menu::Row::item)
                        .map(|_| self.scroll.offset() + i)
                });
        }
        let panel = self.panel(window);
        let rows = Rect::new(
            panel.x + 12,
            panel.y + 84,
            (panel.width - 24).max(0),
            Self::palette_rows(panel) as i32 * 32,
        );
        rows.holds(x, y)
            .then(|| self.scroll.offset() + ((y - f64::from(rows.y)) / 32.0) as usize)
            .filter(|i| *i < self.choices(table).len())
    }
    pub fn pointer<A: Copy + PartialEq + 'static>(
        &mut self,
        table: &Table<A>,
        window: Rect,
        x: f64,
        y: f64,
        pressed: Option<bool>,
    ) -> Option<A> {
        let row = self.row_at(table, window, x, y);
        if let Some(i) = row {
            if self.selected != i {
                self.reset_selection_wheel();
            }
            self.selected = i;
        }
        match pressed {
            Some(true) => {
                // A row unavailable at the press stays selectable for its
                // explanation but arms nothing, even if it becomes available
                // before the release.
                self.row_pressed = row.and_then(|i| {
                    self.choices(table)
                        .get(i)
                        .copied()
                        .filter(|c| c.enabled)
                        .map(|c| Box::new((i, c.action, c.name.clone())) as Box<dyn std::any::Any>)
                });
                let panel = if self.mode == Some(Mode::Overflow) {
                    self.overflow_menu(table, window).1.panel
                } else {
                    self.panel(window)
                };
                if !panel.holds(x, y) {
                    self.close();
                }
            }
            Some(false)
                if self
                    .row_pressed
                    .take()
                    .and_then(|pressed| pressed.downcast::<(usize, A, String)>().ok())
                    .is_some_and(|pressed| {
                        row.and_then(|i| {
                            self.choices(table).get(i).copied().map(|c| {
                                i == pressed.0 && c.action == pressed.1 && c.name == pressed.2
                            })
                        })
                        .unwrap_or(false)
                    }) =>
            {
                if matches!(self.mode, Some(Mode::Palette | Mode::Overflow)) {
                    if let Some(c) = row
                        .and_then(|i| self.choices(table).get(i).copied())
                        .filter(|c| c.enabled)
                    {
                        let action = c.action;
                        self.close();
                        return Some(action);
                    }
                }
            }
            _ => {}
        }
        None
    }
    pub fn inventory<A: Copy + PartialEq>(
        &self,
        table: &Table<A>,
        window: Rect,
        max_nodes: u32,
    ) -> seeddesk_app_ui::inventory::Inventory {
        let mut areas = vec![];
        if self.mode == Some(Mode::Overflow) {
            let (_, placed) = self.overflow_menu(table, window);
            areas.push(placed.panel);
            areas.extend(placed.areas());
        } else {
            let panel = self.panel(window);
            areas.push(panel);
            areas.push(self.area);
            for (i, _) in self
                .choices(table)
                .iter()
                .enumerate()
                .skip(self.scroll.offset())
                .take(Self::palette_rows(panel))
            {
                areas.push(Rect::new(
                    panel.x + 12,
                    panel.y + 84 + (i - self.scroll.offset()) as i32 * 32,
                    panel.width - 24,
                    32,
                ));
            }
        }
        let points = areas.into_iter().filter(|r| !r.is_empty()).map(|r| {
            (
                f64::from(r.x) + f64::from(r.width) / 2.0,
                f64::from(r.y) + f64::from(r.height) / 2.0,
            )
        });
        let mut inventory = seeddesk_app_ui::inventory::collect(
            seeddesk_app_ui::build_identity::build_id(),
            max_nodes,
            points,
            |x, y| self.inspect(table, window, x, y),
            &[],
            |n| n.interaction(),
        );
        if let Some(i) = inventory.nodes.iter().position(|n| n.role == "text-field") {
            inventory.observe_text(i, "commands.query", self.query.text(), None, false);
        }
        inventory
    }
    pub fn inspect<A: Copy + PartialEq>(
        &self,
        table: &Table<A>,
        window: Rect,
        x: f64,
        y: f64,
    ) -> Option<crate::widget::WidgetInspectionPayload> {
        if self.mode == Some(Mode::Overflow) {
            let (rows, placed) = self.overflow_menu(table, window);
            let mut h = crate::widget::Hierarchy::new();
            let sources = [
                crate::widget_source!(Definition),
                crate::widget_source!(Draw),
                crate::widget_source!(HitTest),
            ];
            if !placed.holds(x, y) {
                return None;
            }
            h.push_rect(
                crate::localization::text("More commands"),
                "menu",
                true,
                placed.panel,
                &sources,
            );
            for (row, area) in rows.iter().zip(placed.rows.iter().copied()) {
                if area.holds(x, y) {
                    if let menu::Row::Item(c) = row {
                        h.push_rect(&c.label, "menu-item", c.enabled, area, &sources);
                    }
                }
            }
            return h.finish(x, y);
        }
        let mut hierarchy = crate::widget::Hierarchy::new();
        let panel = self.panel(window);
        let sources = [
            crate::widget_source!(Definition),
            crate::widget_source!(Draw),
            crate::widget_source!(HitTest),
        ];
        if !panel.holds(x, y) {
            return None;
        }
        hierarchy.push_rect(
            if self.mode == Some(Mode::Palette) {
                crate::localization::text("Commands")
            } else {
                crate::localization::text("Keyboard shortcuts")
            },
            "dialog",
            true,
            panel,
            &sources,
        );
        if self.area.holds(x, y) {
            hierarchy.push_rect(
                crate::localization::text("Search commands"),
                "text-field",
                true,
                self.area,
                &sources,
            );
        }
        let choices = self.choices(table);
        for (i, c) in choices
            .iter()
            .enumerate()
            .skip(self.scroll.offset())
            .take(Self::palette_rows(panel))
        {
            let row = Rect::new(
                panel.x + 12,
                panel.y + 84 + (i - self.scroll.offset()) as i32 * 32,
                panel.width - 24,
                32,
            );
            if row.holds(x, y) {
                hierarchy.push_rect(c.tooltip(), "menu-item", c.enabled, row, &sources);
            }
        }
        hierarchy.finish(x, y)
    }
}
fn text_title(text: &Text, canvas: &mut Canvas, area: Rect, label: &str) {
    text.draw_in(canvas, area, Align::Left, label, 16.0, theme::role_text());
}
impl Host for Overlay {
    fn text_field(&self) -> Option<View<'_>> {
        matches!(self.mode, Some(Mode::Palette | Mode::Shortcuts)).then_some(View {
            field: &self.query,
            text: &self.text,
            area: self.area,
            size: controls::FieldStyle::standard().size,
        })
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        matches!(self.mode, Some(Mode::Palette | Mode::Shortcuts)).then_some(&mut self.query)
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.area.holds(x, y)
    }
    fn text_field_changed(&mut self) {
        self.selected = 0;
        self.scroll.reset();
        self.reset_selection_wheel();
    }
}

pub fn press(key: Key, typed: Option<&str>, modifiers: TextFieldModifiers) -> (KeyPress, u32) {
    let symbol = key.keysym(typed);
    (KeyPress::read(symbol, typed, modifiers), symbol)
}

#[cfg(test)]
mod tests;

mod find;
pub use find::{find_action, find_commands, find_id, FIND_COMMAND_START};
pub mod desktop;
pub(crate) mod inventory;
pub mod ordering;
mod zoom;
pub use zoom::zoom_commands;

/// A window's split panes hand keyboard control to the next divider.
pub const DIVIDER_COMMAND: u32 = 0xfffc_ff00; // theme-ratchet: content
pub fn divider(mut table: Table<u32>, enabled: bool) -> Table<u32> {
    table.commands.push(
        Command::new(
            DIVIDER_COMMAND,
            crate::localization::text("Adjust split panes"),
            Common::Grip,
        )
        .shortcut(Shortcut::function(8).any_modifiers())
        .enabled(enabled)
        .group(crate::localization::text("Layout")),
    );
    table
}

/// Reserved window actions. App actions stay below [`FIND_COMMAND_START`].
pub const WINDOW_COMMAND_START: u32 = 0xffff_0000; // theme-ratchet: content
pub const PRINT_COMMAND: u32 = WINDOW_COMMAND_START + 4;
pub const PRINT_DIALOG_START: u32 = WINDOW_COMMAND_START + 16;
/// Document question actions have their own reserved range.
pub const DOCUMENT_COMMAND_START: u32 = 0xfffe_0000; // theme-ratchet: content
