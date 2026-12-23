//! Container page hosting independent child pages beneath a [`tabs`] strip in their own
//! coordinates.
//! Unchosen tabs keep state and receive resize, scale, keymap, and keyboard-less polls so backends
//! never wait; only the chosen tab gets keyboard, selected via section, search result, strip click,
//! or Ctrl+Tab/Ctrl+Shift+Tab.

use crate::localization::text as t;
use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::icon::Common;
use seeddesk_app_drawing::shown_text;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget::{
    build_id, Hierarchy, WidgetInteractionState, WidgetInventoryNode, WidgetInventoryPayload,
    WidgetRegion, WidgetSource, MAX_INVENTORY_NODES,
};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::split_pane::{Memory, SplitPane};
use seeddesk_app_widgets::tabs::{self, Described, Part, Placement, Step, TabStrip, TabStyle};
use seeddesk_ui::accessibility::pointer::{PointerOperation, PointerTarget};
use seeddesk_ui::appearance::metric;
use seeddesk_ui::ButtonState;
use serde_json::Value;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use crate::activation::Show;
use crate::page::{Page, TabbedEntry};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const ACTION: WidgetSource = widget_source!(Action);

/// The commands of the strip itself. A tab's own commands are numbered from
/// [`TAB_COMMANDS`] on, each tab's a whole block of numbers after the one
/// before it, so a command always reaches the tab that published it.
const NEXT_TAB: u32 = 1;
const PREVIOUS_TAB: u32 = 2;
const TAB_COMMANDS: u32 = 1 << 20;

fn strip_height() -> i32 {
    metric(40)
}

/// The shared strip, on the page's own ground and standing as far in from
/// its edge as the heading above it.
fn style() -> TabStyle {
    TabStyle {
        inset: metric(12),
        ..TabStyle::standard().on(crate::theme::role_background())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capture {
    Strip,
    Page,
}

pub struct Tabbed {
    text: Text,
    entry: TabbedEntry,
    pages: Vec<Box<dyn Page>>,
    chosen: usize,
    width: i32,
    height: i32,
    scale: i32,
    keyboard: bool,
    /// Whether the window follows what an assisted pointer could press here, which only the
    /// chosen tab is told.
    pointer_assistance: bool,
    /// Outer visibility is distinct from keyboard focus or the selected tab.
    shown: bool,
    /// Tracks which tabs think they have keyboard focus; updates defer until a call provides &mut
    /// Input.
    believes: Vec<bool>,
    hovered: Option<usize>,
    pressed: Option<usize>,
    /// Whether the pointer was last over the chosen tab's box, so the tab is
    /// told when it leaves for the strip.
    over_page: bool,
    /// A tab the pointer was over when another was chosen, which is told the
    /// pointer left it at the next call that can tell it.
    left_behind: Option<usize>,
    capture: Option<Capture>,
    /// The chosen tab's own frame, kept between frames so it is allocated
    /// once.
    pixels: Vec<u8>,
    pending_tab: Option<usize>,
    /// The setting to show on the tab being waited for, once its turn comes.
    pending_reveal: Option<String>,
    leave_requested: bool,
}

impl Tabbed {
    /// The page `entry` describes, made of `pages`: one for each of its
    /// tabs, in the same order. It opens on the first.
    pub fn new(text: Text, entry: TabbedEntry, pages: Vec<Box<dyn Page>>) -> Self {
        assert_eq!(
            pages.len(),
            entry.tabs.len(),
            "every tab of {} is one page",
            entry.title
        );
        let count = pages.len();
        Self {
            text,
            entry,
            pages,
            chosen: 0,
            width: 1,
            height: 1,
            scale: 1,
            keyboard: true,
            pointer_assistance: false,
            shown: false,
            believes: vec![true; count],
            hovered: None,
            pressed: None,
            over_page: false,
            left_behind: None,
            capture: None,
            pixels: Vec::new(),
            pending_tab: None,
            pending_reveal: None,
            leave_requested: false,
        }
    }

    /// One of the tabs as its own type, for a callback that tab put on the
    /// window's event loop.
    pub fn find_mut<T: Page>(&mut self) -> Option<&mut T> {
        self.pages
            .iter_mut()
            .find_map(|page| page.as_any_mut().downcast_mut::<T>())
    }

    /// The tab at `index` as its own type, for a test of a page with several alike.
    #[cfg(any(test, feature = "test-support"))]
    pub fn tab_mut<T: Page>(&mut self, index: usize) -> Option<&mut T> {
        self.pages.get_mut(index)?.as_any_mut().downcast_mut::<T>()
    }

    fn top(&self) -> i32 {
        strip_height().min(self.height)
    }

    fn below(&self) -> Rect {
        let top = self.top();
        Rect::new(0, top, self.width, (self.height - top).max(1))
    }

    fn faces(&self) -> Vec<tabs::Tab<'static>> {
        self.entry
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let hovered = self.hovered == Some(index);
                tabs::Tab::new(t(tab.title))
                    .chosen(index == self.chosen)
                    .state(ButtonState::from_pointer(
                        true,
                        hovered,
                        hovered && self.pressed == Some(index),
                    ))
            })
            .collect()
    }

    fn strip(&self) -> TabStrip {
        tabs::lay_out(
            &self.text,
            Rect::new(0, 0, self.width, self.top()),
            &self.faces(),
            &style(),
            Placement::default(),
        )
    }

    fn list_label(&self) -> String {
        crate::localization::message("page-tabs", &[("page", self.entry.display_title())])
    }

    fn words<'a>(&self, list: &'a str) -> Described<'a> {
        Described {
            list,
            new_tab: "",
            empty: None,
            placed: DEFINITION,
            select: ACTION,
            close: None,
            open: None,
        }
    }

    fn tab_at(&self, x: f64, y: f64) -> Option<usize> {
        match self.strip().part_at(x, y) {
            Some(Part::Tab(index)) => Some(index),
            _ => None,
        }
    }

    fn hover(&mut self, tab: Option<usize>) -> bool {
        let changed = self.hovered != tab;
        self.hovered = tab;
        changed
    }

    /// Show another tab. The keyboard and the pointer catch up with it at the
    /// next call that lends the text-field controller ([`Tabbed::catch_up`]).
    fn choose(&mut self, index: usize) -> bool {
        if index == self.chosen || index >= self.pages.len() {
            return false;
        }
        if !self.pages[self.chosen].can_leave() {
            self.pending_tab = Some(index);
            self.leave_requested = true;
            return true;
        }
        self.pages[self.chosen].leaving();
        if self.pointer_assistance {
            self.pages[self.chosen].observe_pointer_assistance(false);
        }
        self.pages[self.chosen].shown(false);
        for divider in self.pages[self.chosen].dividers() {
            divider.give_keys_back();
        }
        if self.over_page {
            self.over_page = false;
            self.left_behind = Some(self.chosen);
        }
        // A press held on the tab that is put away was that tab's; what the
        // pointer does next goes wherever it is.
        if self.capture == Some(Capture::Page) {
            self.capture = None;
        }
        self.chosen = index;
        if self.pointer_assistance {
            self.pages[self.chosen].observe_pointer_assistance(true);
        }
        self.pages[self.chosen].shown(self.shown);
        true
    }

    /// Tell the tabs what changed while nothing could tell them: the tab the
    /// pointer was taken from that it left, and every tab whether the keyboard
    /// is its own.
    fn catch_up(&mut self, input: &mut Input, modifiers: Modifiers) -> bool {
        let mut changed = false;
        if let Some(index) = self.left_behind.take() {
            changed |= self.pages[index].pointer(
                input,
                &PointerEventKind::Leave { serial: 0 },
                (-1.0, -1.0),
                modifiers,
            );
        }
        changed | self.settle_keyboard(input)
    }

    /// Notify the tab losing keyboard focus before the one gaining it; they share one Input
    /// controller.
    fn settle_keyboard(&mut self, input: &mut Input) -> bool {
        let wanted = |index: usize| self.keyboard && index == self.chosen;
        if self
            .believes
            .iter()
            .enumerate()
            .all(|(index, believes)| *believes == wanted(index))
        {
            return false;
        }
        for index in 0..self.pages.len() {
            if index != self.chosen && self.believes[index] {
                self.pages[index].keyboard_focus(input, false);
                self.believes[index] = false;
            }
        }
        let keyboard = self.keyboard;
        self.pages[self.chosen].keyboard_focus(input, keyboard);
        self.believes[self.chosen] = keyboard;
        true
    }

    fn leave_page(&mut self, input: &mut Input, modifiers: Modifiers) -> bool {
        if !self.over_page {
            return false;
        }
        self.over_page = false;
        // Tabs treat this exactly as the pointer leaving the window.
        self.pages[self.chosen].pointer(
            input,
            &PointerEventKind::Leave { serial: 0 },
            (-1.0, -1.0),
            modifiers,
        )
    }

    fn step(&mut self, input: &mut Input, step: Step) -> bool {
        let next = tabs::stepped(self.chosen, self.pages.len(), step);
        self.leave_page(input, Modifiers::default());
        let chosen = self.choose(next);
        self.catch_up(input, Modifiers::default());
        chosen
    }

    /// What the chosen tab's pointer targets are named by here, so a control of another tab
    /// standing in the same place is another target.
    fn target_prefix(&self) -> String {
        format!("tab-{}-", self.chosen)
    }

    fn own_nodes(&self) -> Vec<WidgetInventoryNode> {
        let strip = self.strip();
        let label = self.list_label();
        let words = self.words(&label);
        let mut nodes = vec![WidgetInventoryNode {
            control_id: Some("page-tabs".into()),
            value: None,
            parent: None,
            label: label.clone(),
            role: "tab-list",
            interaction: WidgetInteractionState::default(),
            sources: vec![words.placed, tabs::LAYOUT, tabs::DRAW],
            region: WidgetRegion::device(strip.area, strip.scale),
        }];
        for slot in strip.slots.iter().filter(|slot| !slot.visible.is_empty()) {
            let tab = &self.entry.tabs[slot.index];
            nodes.push(WidgetInventoryNode {
                control_id: Some(format!("page-tab-{}", tab.section)),
                value: None,
                parent: Some(0),
                label: t(tab.title).into(),
                role: "tab",
                interaction: WidgetInteractionState {
                    interactive: true,
                    enabled: true,
                    supports_press: true,
                    focused: None,
                    checked: None,
                    selected: Some(slot.index == self.chosen),
                    expanded: None,
                },
                sources: vec![tabs::DRAW, tabs::HIT_TEST, words.select],
                region: WidgetRegion::device(slot.visible, strip.scale),
            });
        }
        nodes
    }
}

fn lowered(mut node: Value, dy: i32) -> Value {
    crate::inspect::translate_region(&mut node, 0, dy);
    node
}

impl Page for Tabbed {
    fn observe_pointer_assistance(&mut self, enabled: bool) {
        self.pointer_assistance = enabled;
        self.pages[self.chosen].observe_pointer_assistance(enabled);
    }

    /// The chosen tab's target, moved from its coordinates into this page's. The strip offers
    /// none of its own.
    fn pointer_target(&self, x: f64, y: f64) -> Option<PointerTarget> {
        let top = self.top();
        if y < f64::from(top) {
            return None;
        }
        let mut target = self.pages[self.chosen].pointer_target(x, y - f64::from(top))?;
        target.identity.insert_str(0, &self.target_prefix());
        target.rectangle.y = target.rectangle.y.checked_add(top)?;
        Some(target)
    }

    fn assist_pointer(
        &mut self,
        target: &PointerTarget,
        operation: PointerOperation,
        (x, y): (f64, f64),
    ) -> bool {
        let top = self.top();
        let Some(identity) = target.identity.strip_prefix(&self.target_prefix()) else {
            return false;
        };
        let Some(local_y) = target.rectangle.y.checked_sub(top) else {
            return false;
        };
        let mut local = target.clone();
        local.identity = identity.to_owned();
        local.rectangle.y = local_y;
        self.pages[self.chosen].assist_pointer(&local, operation, (x, y - f64::from(top)))
    }

    /// The chosen tab's focus, moved from its coordinates into this page's,
    /// and named by the tab, so a focus on another tab is another target.
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let mut geometry = self.pages[self.chosen].focus_geometry()?;
        if geometry.target.is_empty() {
            return Some(geometry);
        }
        geometry.target = format!("tab-{}-{}", self.chosen, geometry.target);
        if let Some(rectangle) = geometry.rectangle.as_mut() {
            rectangle.y = rectangle.y.checked_add(self.top())?;
        }
        Some(geometry)
    }
    fn prepare_close(&mut self) {
        for page in &mut self.pages {
            page.prepare_close();
        }
    }
    fn cancel_close(&mut self) {
        for page in &mut self.pages {
            page.cancel_close();
        }
    }
    fn leave_wait_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        self.pages.iter().find_map(|p| {
            if matches!(p.preclose(), crate::page::Preclose::Saving(_)) {
                p.leave_wait_message()
            } else {
                None
            }
        })
    }
    fn can_leave(&self) -> bool {
        self.pages.iter().all(|p| p.can_leave())
    }
    fn leaving(&mut self) {
        for p in &mut self.pages {
            p.leaving();
        }
    }
    fn take_leave_request(&mut self) -> bool {
        std::mem::take(&mut self.leave_requested)
    }
    fn resume_leave(&mut self, input: &mut Input) -> bool {
        let Some(tab) = self.pending_tab.take() else {
            return false;
        };
        let reveal = self.pending_reveal.take();
        if !self.pages[self.chosen].can_leave() {
            return false;
        }
        let chosen = self.choose(tab) | self.catch_up(input, Modifiers::default());
        reveal.is_some_and(|setting| self.pages[tab].reveal(&setting)) | chosen
    }
    fn cancel_leave(&mut self) {
        self.pending_tab = None;
        self.pending_reveal = None;
        self.leave_requested = false;
    }

    fn preclose(&self) -> crate::page::Preclose<'_> {
        self.pages
            .iter()
            .map(|page| page.preclose())
            .find(|state| matches!(state, crate::page::Preclose::Unsaved(_)))
            .or_else(|| {
                self.pages
                    .iter()
                    .map(|page| page.preclose())
                    .find(|state| matches!(state, crate::page::Preclose::Saving(_)))
            })
            .unwrap_or(crate::page::Preclose::Clean)
    }
    fn save_before_close(&mut self) {
        for page in &mut self.pages {
            if matches!(page.preclose(), crate::page::Preclose::Unsaved(_)) {
                page.save_before_close();
            }
        }
    }
    fn discard_before_close(&mut self) {
        for page in &mut self.pages {
            if matches!(page.preclose(), crate::page::Preclose::Unsaved(_)) {
                page.discard_before_close();
            }
        }
    }

    fn reveal_unsaved(&mut self, input: &mut Input) -> bool {
        let unsaved_tab = |index: &usize| {
            matches!(
                self.pages[*index].preclose(),
                crate::page::Preclose::Unsaved(_)
            )
        };
        let tab = Some(self.chosen)
            .filter(unsaved_tab)
            .or_else(|| (0..self.pages.len()).find(unsaved_tab));
        let Some(tab) = tab else {
            return false;
        };
        let chosen = self.choose(tab);
        let caught_up = self.catch_up(input, Modifiers::default());
        self.pages[tab].reveal_unsaved(input) || chosen || caught_up
    }

    fn commands(&self) -> Table<u32> {
        let several = self.pages.len() > 1;
        let mut table = Table::new([
            Command::new(NEXT_TAB, t("Next tab"), Common::ChevronRight)
                .enabled(several)
                .shortcut(Shortcut::named(Key::Tab).ctrl()),
            Command::new(PREVIOUS_TAB, t("Previous tab"), Common::ChevronLeft)
                .enabled(several)
                .shortcut(Shortcut::named(Key::Tab).ctrl().shift()),
        ]);
        let block = TAB_COMMANDS * (self.chosen as u32 + 1);
        table.commands.extend(
            self.pages[self.chosen]
                .commands()
                .commands
                .into_iter()
                .filter(|command| command.action < TAB_COMMANDS)
                .map(|command| Command {
                    action: block + command.action,
                    ..command
                }),
        );
        table
    }

    fn command(&mut self, input: &mut Input, action: u32) -> bool {
        let caught_up = self.catch_up(input, Modifiers::default());
        match action {
            NEXT_TAB => self.step(input, Step::Next) || caught_up,
            PREVIOUS_TAB => self.step(input, Step::Previous) || caught_up,
            _ => {
                let block = TAB_COMMANDS * (self.chosen as u32 + 1);
                if action < block || action - block >= TAB_COMMANDS {
                    // Published by a tab that is no longer the one shown.
                    return caught_up;
                }
                self.pages[self.chosen].command(input, action - block) || caught_up
            }
        }
    }

    fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        let below = self.below();
        for page in &mut self.pages {
            page.resized(below.width, below.height);
        }
    }

    fn set_scale(&mut self, scale: i32) {
        self.scale = scale.max(1);
        self.text.set_scale(self.scale);
        for page in &mut self.pages {
            page.set_scale(scale);
        }
    }

    fn appearance_changed(&mut self) {
        // The strip is measured in the person's text size too; the window
        // tells this page its size again straight after, which gives every
        // tab its new box.
        for page in &mut self.pages {
            page.appearance_changed();
        }
    }

    fn poll(&mut self, mut input: Option<&mut Input>, now: Instant) -> bool {
        let mut changed = false;
        if let Some(input) = input.as_deref_mut() {
            changed |= self.catch_up(input, Modifiers::default());
        }
        let chosen = self.chosen;
        for (index, page) in self.pages.iter_mut().enumerate() {
            let lent = if index == chosen { input.take() } else { None };
            let page_changed = page.poll(lent, now);
            changed |= page_changed && index == chosen;
        }
        changed
    }

    fn wait(&self) -> Option<Duration> {
        self.pages[self.chosen].wait()
    }

    fn recording_waits(&self) -> bool {
        self.pages[self.chosen].recording_waits()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        let strip = self.strip();
        tabs::paint(
            canvas,
            &self.text,
            &strip,
            &self.faces(),
            &style(),
            ButtonState::Idle,
        );
        let below = self.below();
        let scale = self.scale;
        let (width, height) = (below.width * scale, below.height * scale);
        let bytes = usize::try_from(width * height * 4).unwrap_or(0);
        // Keeps what the last frame left: the clear below writes every pixel.
        self.pixels.resize(bytes, 0);
        {
            let mut inner = Canvas::new(&mut self.pixels, width, height, scale);
            inner.clear(crate::theme::role_background());
            let _in_page = shown_text::translated(below.x, below.y);
            self.pages[self.chosen].paint(&mut inner);
        }
        let stride = usize::try_from(width).unwrap_or(0) * 4;
        for row in 0..height {
            let Some((start, target)) = canvas.device_row(below.y * scale + row, 0, width) else {
                continue;
            };
            let from = usize::try_from(row).unwrap_or(0) * stride
                + usize::try_from(start).unwrap_or(0) * 4;
            if let Some(source) = self.pixels.get(from..from + target.len()) {
                target.copy_from_slice(source);
            }
        }
    }

    fn key_before_commands(
        &mut self,
        input: &mut Input,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        // Only a key the tab takes is answered for: a tab catching up here was chosen by
        // something that has already asked for a redraw.
        self.catch_up(input, key.seat);
        self.pages[self.chosen].key_before_commands(input, key)
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let caught_up = self.catch_up(input, modifiers);
        self.pages[self.chosen].key(input, event, modifiers) || caught_up
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        self.keyboard = focused;
        if self.settle_keyboard(input) {
            return true;
        }
        // Told what it already believed: the chosen tab is told all the
        // same, as the window would tell a page of its own.
        self.pages[self.chosen].keyboard_focus(input, focused)
    }

    fn keymap(&mut self, keymap: &str) -> bool {
        let mut changed = false;
        for page in &mut self.pages {
            changed |= page.keymap(keymap);
        }
        changed
    }

    fn layout_group(&mut self, group: u32) -> bool {
        let mut changed = false;
        for page in &mut self.pages {
            changed |= page.layout_group(group);
        }
        changed
    }

    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        let mut changed = self.catch_up(input, modifiers);
        let top = f64::from(self.top());
        let leaving = matches!(kind, PointerEventKind::Leave { .. });
        let on_strip = y < top && !leaving;
        // A press that started on a tab's box keeps arriving there until it
        // is released, wherever the pointer has wandered meanwhile, as one
        // that started on the strip stays the strip's.
        let to_page = match self.capture {
            Some(Capture::Page) => true,
            Some(Capture::Strip) => false,
            None => !on_strip && !leaving,
        };
        if self.over_page && !to_page {
            changed |= self.leave_page(input, modifiers);
        }
        if to_page {
            changed |= self.hover(None);
            if let PointerEventKind::Press { button, .. } = kind {
                if *button == BTN_LEFT {
                    self.capture = Some(Capture::Page);
                }
            }
            self.over_page = !leaving;
            changed |= self.pages[self.chosen].pointer(input, kind, (x, y - top), modifiers);
            if let PointerEventKind::Release { button, .. } = kind {
                if *button == BTN_LEFT {
                    self.capture = None;
                    if on_strip {
                        changed |= self.leave_page(input, modifiers);
                    }
                }
            }
            return changed;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                changed |= self.hover(self.tab_at(x, y));
            }
            PointerEventKind::Leave { .. } => {
                changed |= self.hover(None);
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.capture = Some(Capture::Strip);
                let tab = self.tab_at(x, y);
                self.hover(tab);
                self.pressed = tab;
                changed = true;
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.capture = None;
                let pressed = self.pressed.take();
                let tab = self.tab_at(x, y);
                if let Some(index) = pressed.filter(|index| tab == Some(*index)) {
                    self.choose(index);
                    self.catch_up(input, modifiers);
                }
                changed = true;
            }
            _ => {}
        }
        changed
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        if self.over_page || self.capture == Some(Capture::Page) {
            return self.pages[self.chosen].hovered_button_state();
        }
        let tab = self.hovered?;
        Some(ButtonState::from_pointer(
            true,
            true,
            self.pressed == Some(tab),
        ))
    }

    fn cursor(&mut self) -> CursorShape {
        if self.over_page || self.capture == Some(Capture::Page) {
            return self.pages[self.chosen].cursor();
        }
        CursorShape::for_button(self.hovered_button_state())
    }

    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        self.pages[self.chosen].dividers()
    }

    fn remember_dividers(&mut self, memory: &Memory) {
        for page in &mut self.pages {
            page.remember_dividers(memory);
        }
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<Value> {
        let strip = self.strip();
        if strip.area.holds(x, y) {
            let mut nodes = Hierarchy::new();
            let label = self.list_label();
            strip.inspect(&mut nodes, &self.faces(), &self.words(&label), x, y);
            return serde_json::to_value(nodes.finish(x, y)?).ok();
        }
        let top = self.top();
        let mut answer = self.pages[self.chosen].inspect(x, y - f64::from(top))?;
        if let Some(nodes) = answer.get_mut("nodes").and_then(Value::as_array_mut) {
            for node in nodes.iter_mut() {
                *node = lowered(node.take(), top);
            }
        }
        Some(answer)
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<Value> {
        let limit = usize::try_from(max_nodes)
            .unwrap_or(usize::MAX)
            .min(MAX_INVENTORY_NODES);
        let own = self.own_nodes();
        let own_count = own.len();
        let mut answer = serde_json::to_value(WidgetInventoryPayload {
            build_id: build_id(),
            nodes_total: None,
            nodes_complete: false,
            nodes: own,
        })
        .ok()?;
        let room = limit.saturating_sub(own_count);
        let inner = self.pages[self.chosen].inventory(u32::try_from(room).unwrap_or(u32::MAX));
        // A tab with no layout to describe yet has an unknown number of
        // controls, so the whole page's count is unknown too.
        let (page_total, page_complete, page_nodes) = match &inner {
            Some(inner) => (
                inner.get("nodes_total").and_then(Value::as_u64),
                inner
                    .get("nodes_complete")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                inner
                    .get("nodes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            ),
            None => (None, false, Vec::new()),
        };
        let top = self.top();
        let nodes = answer.get_mut("nodes")?.as_array_mut()?;
        nodes.truncate(limit);
        let kept_own = nodes.len();
        let mut kept_page = 0;
        // The tab's own roots stay roots, so the window still finds the
        // window state a tab states on its root; every other node keeps its
        // parent, counted after the strip's.
        for node in page_nodes.into_iter().take(limit.saturating_sub(kept_own)) {
            let mut node = lowered(node, top);
            if let Some(parent) = node.get("parent").and_then(Value::as_u64) {
                node["parent"] = Value::from(parent + own_count as u64);
            }
            nodes.push(node);
            kept_page += 1;
        }
        let total = page_total.map(|total| total + own_count as u64);
        let complete = kept_own == own_count
            && page_complete
            && total.is_some_and(|total| total == (kept_own + kept_page) as u64);
        answer["nodes_total"] = total.map_or(Value::Null, Value::from);
        answer["nodes_complete"] = Value::from(complete);
        Some(answer)
    }

    fn wants_frames(&self) -> bool {
        self.pages[self.chosen].wants_frames()
    }

    fn frame_done(&mut self, time: u32) -> bool {
        self.pages[self.chosen].frame_done(time)
    }

    fn reveal(&mut self, setting: &str) -> bool {
        let tabs = self.entry.tabs;
        // A search lists a tab by its title beside the settings on it.
        let tab = tabs
            .iter()
            .position(|tab| tab.title == setting)
            .or_else(|| tabs.iter().position(|tab| tab.settings.contains(&setting)));
        let chosen = tab.is_some_and(|tab| self.choose(tab));
        if self.pending_tab.is_some() {
            self.pending_reveal = Some(setting.to_owned());
            return chosen;
        }
        self.pages[self.chosen].reveal(setting) || chosen
    }

    fn show(&mut self, ask: &Show) -> bool {
        let tab = self
            .entry
            .tabs
            .iter()
            .position(|tab| tab.section == ask.section);
        let chosen = tab.is_some_and(|tab| self.choose(tab));
        if self.pages[self.chosen].show(ask) {
            return true;
        }
        // A section no tab is named for may still be one a tab's own page
        // knows, such as the Keyboard page's list of application shortcuts:
        // that tab is the one shown.
        if tab.is_none() {
            for index in 0..self.pages.len() {
                if index != self.chosen && self.pages[index].show(ask) {
                    self.choose(index);
                    return true;
                }
            }
        }
        chosen
    }

    fn keyboard_removed(&mut self) -> bool {
        let mut changed = false;
        for page in &mut self.pages {
            changed |= page.keyboard_removed();
        }
        changed
    }

    fn shown(&mut self, shown: bool) {
        self.shown = shown;
        for (index, page) in self.pages.iter_mut().enumerate() {
            page.shown(shown && index == self.chosen);
        }
    }

    fn closing(&mut self) {
        self.shown(false);
        for page in &mut self.pages {
            page.closing();
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests;
