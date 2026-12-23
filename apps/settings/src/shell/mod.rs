//! Window shell state (active page, sidebar, search, focus, pointer routing) decoupled from Wayland
//! so tests can drive input and painting without a compositor.

mod close;
mod commands;
mod history;
pub mod inspect;
pub mod layout;
pub mod paint;
mod pointer_assist;
pub mod search;

pub use close::CloseOutcome;

use seeddesk_app_drawing::widget_source;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input::{Host, Input, View};
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
use seeddesk_app_widgets::split_pane::{self, Kept, Memory, Orientation, SplitPane};
use seeddesk_ui::accessibility::geometry::FocusGeometry;
use seeddesk_ui::composition::CursorRectangle;
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use crate::activation::Show;
use crate::page::{entry, Page, PageId, CATALOG};
use layout::Target;
use search::Hit;
use seeddesk_app_drawing::widget::WidgetSource;

pub const ACTION: WidgetSource = widget_source!(Action);

const SEARCH_LIMIT: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Search,
    Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capture {
    Sidebar,
    Page,
}

pub type Opener<'a> = &'a mut dyn FnMut(PageId) -> Box<dyn Page>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Navigation {
    Group(crate::page::Group),
    Page(PageId),
}

pub struct Shell {
    pointer_assist: std::cell::RefCell<pointer_assist::Observation>,
    pub(super) leaving: seeddesk_control_ui::leaving::Leaving,
    close_pressed: bool,
    /// A final close receipt found new work; review any draft it leaves
    /// rather than treating it as a failed save requested by this window.
    review_after_wait: bool,
    pending_navigation: Option<PageId>,
    ready_navigation: Option<PageId>,
    /// The setting to show on the page being waited for, once the window may go there.
    pending_reveal: Option<(PageId, &'static str)>,
    history: history::History,
    /// The keyboard moved to the page by a press the page itself had no use for, which the next
    /// turn draws: asking for a frame at once would count as using the press, and keep it from
    /// selecting the text under it.
    focus_undrawn: bool,
    pub text: Text,
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    pub selected: PageId,
    pub tree: seeddesk_app_widgets::tree::Tree<Navigation>,
    pub icons: paint::Icons,
    pages: Vec<Option<Box<dyn Page>>>,
    pub search: Field,
    pub hits: Vec<Hit>,
    displayed_query: String,
    search_results: seeddesk_ui::stable_list::StableList<String>,
    enter_after_search: bool,
    /// The search result the keyboard has reached, which Enter opens.
    pub highlighted: Option<usize>,
    pub focus: Focus,
    /// Whether the window has the keyboard at all.
    pub keyboard: bool,
    pub hovered: Option<Target>,
    pub pressed: Option<Target>,
    pointer: Option<(f64, f64)>,
    /// Whether the pointer was last over the page, so the page is told when
    /// it leaves it for the sidebar.
    over_page: bool,
    capture: Option<Capture>,
    pub sidebar: ScrollView,
    pub sidebar_split: SplitPane,
    /// Where the window's divider and every page's own are written down, when
    /// the session has somewhere to write them.
    memory: Option<Memory>,
    pub modifiers: Modifiers,
    /// The session's keymap and its active layout, kept for a page opened
    /// after the compositor last sent them.
    keymap: Option<String>,
    layout_group: u32,
}

fn navigation_tree(icons: &paint::Icons) -> seeddesk_app_widgets::tree::Tree<Navigation> {
    use seeddesk_app_widgets::tree::{Node, Tree};
    let roots = crate::page::Group::ALL
        .into_iter()
        .map(|group| {
            let children = CATALOG
                .iter()
                .filter(|e| e.group == group)
                .map(|e| {
                    let mut node = Node::leaf(Navigation::Page(e.id), e.display_title()).with_icon(
                        seeddesk_app_widgets::tree::Icon::Artwork {
                            picture: icons
                                .of(e.id)
                                .expect("Every Settings page has an icon")
                                .clone(),
                            mark: e.id.mark(),
                        },
                    );
                    node.height = Some(seeddesk_ui::appearance::metric(38));
                    node
                })
                .collect();
            let mut node = Node::branch(Navigation::Group(group), group.label(), children);
            node.expanded = true;
            node.height = Some(seeddesk_ui::appearance::metric(30));
            node
        })
        .collect();
    let mut tree = Tree::new(roots).expect("Unique settings pages");
    tree.select(&Navigation::Page(PageId::Appearance));
    tree
}

impl Shell {
    /// A closing question replaces the current page as the owner of input.
    /// The identity is local to this window, never a permission token.
    pub fn decision(&self) -> Option<u32> {
        let page = self.selected as u32;
        let count = PageId::ALL.len() as u32;
        if self.leaving.asking() {
            // A wait offers only Cancel. Replacing it with a question can
            // put a different action in the same place.
            let question = if self.leaving.waiting() {
                1
            } else if self.pending_navigation.is_some() {
                2
            } else {
                3
            };
            Some(question * count + page)
        } else {
            self.selected.protected().then_some(page)
        }
    }

    pub fn decision_appearance(&self) -> Option<seeddesk_ui::appearance::TrustedSurface> {
        self.decision()
            .map(|_| seeddesk_ui::appearance::TrustedSurface::enter())
    }

    pub fn new(text: Text) -> Self {
        let icons = paint::Icons::new();
        let tree = navigation_tree(&icons);
        Self {
            pointer_assist: Default::default(),
            leaving: Default::default(),
            close_pressed: false,
            review_after_wait: false,
            pending_navigation: None,
            ready_navigation: None,
            pending_reveal: None,
            history: history::History::default(),
            focus_undrawn: false,
            text,
            width: 1280,
            height: 800,
            scale: 1,
            selected: PageId::Appearance,
            tree,
            icons,
            pages: PageId::ALL.iter().map(|_| None).collect(),
            search: Field::new("")
                .with_limit(SEARCH_LIMIT)
                .with_purpose(seeddesk_ui::composition::Purpose::Search),
            hits: Vec::new(),
            displayed_query: String::new(),
            search_results: seeddesk_ui::stable_list::StableList::press_only(),
            enter_after_search: false,
            highlighted: None,
            // The window opens ready to be typed into: what somebody opening
            // Settings usually knows is the name of the setting they want.
            focus: Focus::Search,
            keyboard: false,
            hovered: None,
            pressed: None,
            pointer: None,
            over_page: false,
            capture: None,
            sidebar: ScrollView::new(),
            sidebar_split: SplitPane::new(
                "sidebar",
                Orientation::SideBySide,
                Kept::First,
                layout::sidebar_sizes,
            ),
            memory: None,
            modifiers: Modifiers::default(),
            keymap: None,
            layout_group: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn install_page(&mut self, id: PageId, page: Box<dyn Page>) {
        self.pages[id.index()] = Some(page);
    }

    pub fn searching(&self) -> bool {
        !self.displayed_query.trim().is_empty()
    }

    pub fn current(&mut self) -> Option<&mut (dyn Page + 'static)> {
        self.pages[self.selected.index()].as_deref_mut()
    }

    pub fn current_ref(&self) -> Option<&(dyn Page + 'static)> {
        self.pages[self.selected.index()].as_deref()
    }

    /// Downcast an opened page—or one of its tabs—for an event-loop callback.
    pub fn page_mut<T: Page>(&mut self, id: PageId) -> Option<&mut T> {
        let page = self.pages[id.index()].as_deref_mut()?;
        if page.as_any_mut().is::<T>() {
            return page.as_any_mut().downcast_mut::<T>();
        }
        page.as_any_mut()
            .downcast_mut::<crate::tabbed::Tabbed>()?
            .find_mut::<T>()
    }

    pub fn opened(&mut self) -> impl Iterator<Item = (PageId, &mut Box<dyn Page>)> {
        PageId::ALL
            .into_iter()
            .zip(self.pages.iter_mut())
            .filter_map(|(id, page)| page.as_mut().map(|page| (id, page)))
    }

    /// Tell newly opened pages their focus state; pages assume focused until told otherwise.
    pub fn ensure_open(&mut self, input: &mut Input, open: Opener<'_>) {
        let _appearance = self.decision_appearance();
        let index = self.selected.index();
        if self.pages[index].is_none() {
            let mut page = open(self.selected);
            let area = layout::page(self);
            page.set_scale(self.scale);
            if let Some(memory) = &self.memory {
                page.remember_dividers(memory);
            }
            page.resized(area.width, area.height);
            if let Some(keymap) = &self.keymap {
                page.keymap(keymap);
            }
            page.layout_group(self.layout_group);
            if !(self.keyboard && self.focus == Focus::Page) {
                page.keyboard_focus(input, false);
            }
            page.observe_pointer_assistance(self.pointer_assist.borrow().enabled);
            page.shown(true);
            self.pages[index] = Some(page);
        }
    }

    /// Show another page. The keyboard follows it unless it is in the search.
    pub fn select(&mut self, id: PageId, input: &mut Input, open: Opener<'_>) -> bool {
        if self.leaving.asking() {
            return false;
        }
        self.cancel_search_press();
        if id == self.selected && self.pages[id.index()].is_some() {
            return false;
        }
        if self.current_ref().is_some_and(|p| !p.can_leave()) {
            self.pending_navigation = Some(id);
            self.request_close(input);
            self.navigation_question();
            return true;
        }
        let previous = self.decision_appearance();
        if let Some(page) = self.current() {
            page.leaving();
        }
        let page_had_keyboard = self.keyboard && self.focus == Focus::Page;
        if page_had_keyboard {
            if let Some(page) = self.current() {
                page.keyboard_focus(input, false);
            }
        }
        self.leave_page(input);
        if let Some(page) = self.current() {
            page.observe_pointer_assistance(false);
            page.shown(false);
        }
        self.pointer_assist.borrow_mut().current = None;
        self.capture = None;
        self.pressed = None;
        drop(previous);
        self.history.went(self.selected, id);
        self.selected = id;
        let _appearance = self.decision_appearance();
        self.tree.select(&Navigation::Page(id));
        self.ensure_open(input, open);
        let observed = self.pointer_assist.borrow().enabled;
        if let Some(page) = self.current() {
            page.observe_pointer_assistance(observed);
            page.shown(true);
        }
        if page_had_keyboard {
            if let Some(page) = self.current() {
                page.keyboard_focus(input, true);
            }
        }
        true
    }

    pub fn focus_on(&mut self, focus: Focus, input: &mut Input) -> bool {
        if self.focus == focus {
            return false;
        }
        if self.keyboard {
            match self.focus {
                Focus::Search => input.focus(&mut SearchHost(self), false),
                Focus::Page => {
                    if let Some(page) = self.current() {
                        page.keyboard_focus(input, false);
                    }
                }
            }
        }
        self.focus = focus;
        if self.keyboard {
            match focus {
                Focus::Search => input.focus(&mut SearchHost(self), true),
                Focus::Page => {
                    if let Some(page) = self.current() {
                        page.keyboard_focus(input, true);
                    }
                }
            }
        }
        true
    }

    pub fn keyboard_entered(&mut self, input: &mut Input, entered: bool) -> bool {
        self.keyboard = entered;
        if self.leaving.asking() {
            return true;
        }
        // A divider that had the keys gives them back with the window.
        if !entered {
            self.sidebar_split.give_keys_back();
        }
        match self.focus {
            Focus::Search => {
                input.focus(&mut SearchHost(self), entered);
                true
            }
            Focus::Page => self
                .current()
                .is_some_and(|page| page.keyboard_focus(input, entered)),
        }
    }

    /// Open an externally requested page/section, clearing any in-progress search and focusing the
    /// page; returns false without changes if ask names no page.
    pub fn show(&mut self, ask: &Show, input: &mut Input, open: Opener<'_>) -> bool {
        if self.leaving.asking() {
            return false;
        }
        let Some(id) = crate::activation::page_of(&ask.section) else {
            return false;
        };
        self.clear_search();
        self.highlighted = None;
        self.select(id, input, open);
        let _appearance = self.decision_appearance();
        self.focus_on(Focus::Page, input);
        if let Some(page) = self.current() {
            page.show(ask);
        }
        self.reveal(Target::Page(id));
        true
    }

    /// The seat no longer has a keyboard. The keymap it had is forgotten, so
    /// a page opened later is not handed the layouts of a keyboard that left.
    pub fn keyboard_removed(&mut self) -> bool {
        self.keymap = None;
        self.layout_group = 0;
        let mut changed = false;
        for (_, page) in self.opened() {
            changed |= page.keyboard_removed();
        }
        changed
    }

    pub fn keymap(&mut self, keymap: String) -> bool {
        let mut changed = false;
        for (_, page) in self.opened() {
            changed |= page.keymap(&keymap);
        }
        self.keymap = Some(keymap);
        changed
    }

    pub fn layout_group(&mut self, group: u32) -> bool {
        self.layout_group = group;
        let mut changed = false;
        for (_, page) in self.opened() {
            changed |= page.layout_group(group);
        }
        changed
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.sidebar.clamp(layout::extent(self));
        self.pages_resized();
        self.layout_question();
    }

    fn pages_resized(&mut self) {
        let area = layout::page(self);
        for (id, page) in self.opened() {
            let _appearance = id.protected_appearance();
            page.resized(area.width, area.height);
        }
    }

    /// Stand the sidebar's divider where `memory` says the person left it,
    /// and hand the same memory to every page for its own dividers: to those
    /// opened already here, and to each one opened later as it opens.
    pub fn remember_in(&mut self, memory: Memory) {
        self.sidebar_split = self.sidebar_split.clone().remembered_in(&memory);
        for (_, page) in self.opened() {
            page.remember_dividers(&memory);
        }
        self.memory = Some(memory);
        self.pages_resized();
    }

    fn divider_moved(&mut self, before: Rect) -> bool {
        if layout::page(self) == before {
            return false;
        }
        self.pages_resized();
        true
    }

    /// Cycle keyboard focus on F8: sidebar divider, then the active page's dividers, then back to
    /// prior focus; a page divider brings focus into the page.
    fn hand_divider_keys(&mut self, input: &mut Input) -> bool {
        let index = self.selected.index();
        let page_has_them = {
            let mut dividers = vec![&mut self.sidebar_split];
            if let Some(page) = self.pages[index].as_deref_mut() {
                dividers.extend(page.dividers());
            }
            split_pane::hand_keys(&mut dividers);
            dividers.iter().skip(1).any(|divider| divider.has_keys())
        };
        if page_has_them {
            self.focus_on(Focus::Page, input);
        }
        true
    }

    pub fn cursor(&mut self) -> CursorShape {
        let _appearance = self.decision_appearance();
        if let Some(q) = self.leaving.question() {
            return CursorShape::for_button(q.hovered().map(|i| q.state(i)));
        }
        if let Some(shape) = self.sidebar_split.cursor() {
            return shape;
        }
        if self.over_page || self.capture == Some(Capture::Page) {
            return self
                .current()
                .map_or(CursorShape::Default, |page| page.cursor());
        }
        CursorShape::for_button(self.hovered_button_state())
    }

    pub fn set_scale(&mut self, scale: i32) {
        self.scale = scale;
        self.text.set_scale(scale);
        self.layout_question();
        for (id, page) in self.opened() {
            let _appearance = id.protected_appearance();
            page.set_scale(scale);
        }
    }

    pub fn appearance_changed(&mut self) {
        // Rebuild stored labels without changing the tree's navigation state.
        let selected = self.tree.selected().cloned();
        let collapsed: Vec<_> = crate::page::Group::ALL
            .into_iter()
            .filter(|group| {
                self.tree.interaction(&Navigation::Group(*group)).expanded == Some(false)
            })
            .collect();
        self.tree = navigation_tree(&self.icons);
        for group in collapsed {
            self.tree.toggle(&Navigation::Group(group));
        }
        if let Some(selected) = selected {
            self.tree.select(&selected);
        } else {
            self.tree.deselect();
        }
        // The query is the person's text; only its result labels and matching
        // language change. Keep a highlighted result by its canonical identity.
        let highlighted = self
            .highlighted
            .and_then(|index| self.hits.get(index))
            .copied();
        self.hits = search::hits(&self.displayed_query);
        self.highlighted = highlighted
            .and_then(|hit| self.hits.iter().position(|shown| *shown == hit))
            .or_else(|| (!self.hits.is_empty()).then_some(0));

        for entry in CATALOG.iter() {
            self.tree.set_detail(
                &Navigation::Group(entry.group),
                None,
                Some(seeddesk_ui::appearance::metric(30)),
            );
            self.tree.set_detail(
                &Navigation::Page(entry.id),
                None,
                Some(seeddesk_ui::appearance::metric(38)),
            );
        }
        let width = self.width;
        let height = self.height;
        for (id, page) in self.opened() {
            let _appearance = id.protected_appearance();
            page.appearance_changed();
        }
        self.refresh_close_language();
        self.resized(width, height);
    }

    /// Drain non-visible pages too so their backends never stall waiting on an unshown tab.
    pub fn poll(&mut self, input: &mut Input, now: Instant) -> bool {
        let selected = self.selected;
        let page_has_keyboard =
            self.focus == Focus::Page && self.keyboard && !self.leaving.asking();
        let mut changed = std::mem::take(&mut self.focus_undrawn);
        if self.focus == Focus::Search && !self.leaving.asking() {
            let _appearance = self.decision_appearance();
            input.set_surface_offset(0, 0);
            changed |= input.poll(&mut SearchHost(self), now);
        }
        if page_has_keyboard {
            let _appearance = self.decision_appearance();
            let area = layout::page(self);
            input.set_surface_offset(area.x, area.y);
        }
        let mut lent = Some(&mut *input);
        for (id, page) in self.opened() {
            let _appearance = id.protected_appearance();
            let borrowed = if id == selected && page_has_keyboard {
                lent.take()
            } else {
                None
            };
            let page_changed = page.poll(borrowed, now);
            changed |= page_changed && id == selected;
        }
        if !self.leaving.asking()
            && !self.leaving.waiting()
            && self.current().is_some_and(|p| p.take_leave_request())
        {
            self.pending_navigation = Some(self.selected);
            self.request_close(input);
            self.navigation_question();
            changed = true;
        }
        changed | self.poll_close(input)
    }

    /// How long the loop may sleep before something here has to happen. Only
    /// the page being looked at has a deadline; the others catch up whenever
    /// the loop wakes, and wholly when they are shown again.
    pub fn wait(&self) -> Option<Duration> {
        if self.leaving.waiting() {
            self.pages
                .iter()
                .flatten()
                .filter_map(|page| page.wait())
                .min()
        } else {
            self.current_ref().and_then(|page| page.wait())
        }
    }

    pub fn hovered_button_state(&mut self) -> Option<ButtonState> {
        if self.over_page || self.capture == Some(Capture::Page) {
            return self.current().and_then(|page| page.hovered_button_state());
        }
        let target = self.hovered?;
        if matches!(target, Target::Search | Target::Scrollbar) {
            return None;
        }
        Some(ButtonState::from_pointer(
            true,
            true,
            self.pressed == Some(target),
        ))
    }

    fn search_changed(&mut self) {
        let query = self.search.text().to_owned();
        if query == self.displayed_query && self.search_results.pending().is_none() {
            return;
        }
        if let Some(query) = self.search_results.offer(query) {
            self.apply_query(query);
        }
    }

    fn apply_query(&mut self, query: String) {
        self.hits = search::hits(&query);
        self.displayed_query = query;
        self.highlighted = (!self.hits.is_empty()).then_some(0);
        self.sidebar.reset();
        if let Some((x, y)) = self.pointer {
            self.hovered = layout::target_at(self, x, y);
        }
    }

    fn cancel_search_press(&mut self) {
        if self.search_results.release().is_some() {
            self.pressed = None;
            self.capture = None;
            self.sidebar.release();
            self.enter_after_search = false;
            if let Some(query) = self.search_results.take_ready() {
                self.apply_query(query);
            }
        }
    }

    fn clear_search(&mut self) -> bool {
        if self.search.is_empty() {
            return false;
        }
        self.search.set("");
        self.search_changed();
        true
    }

    fn open_hit(&mut self, hit: Hit, input: &mut Input, open: Opener<'_>) -> bool {
        self.highlighted = self.hits.iter().position(|shown| *shown == hit);
        self.select(hit.page(), input, open);
        if let Hit::Setting(page, setting) = hit {
            if self.selected == page {
                self.reveal_on_page(setting);
            } else if self.pending_navigation == Some(page) {
                self.pending_reveal = Some((page, setting));
            }
        }
        true
    }

    fn reveal_on_page(&mut self, setting: &str) {
        let _appearance = self.decision_appearance();
        if let Some(page) = self.current() {
            page.reveal(setting);
        }
    }

    /// Back to the page shown before this one, or forward again. A page with unsaved changes is
    /// asked about first, as on any other way out of it.
    fn travel(&mut self, way: history::Way, input: &mut Input, open: Opener<'_>) -> bool {
        let Some(id) = self.history.begin(way) else {
            return false;
        };
        let changed = self.select(id, input, open);
        if self.pending_navigation.is_none() {
            self.history.stay();
        }
        self.reveal(Target::Page(self.selected));
        changed
    }

    fn move_highlight(&mut self, step: isize) -> bool {
        if self.hits.is_empty() {
            return false;
        }
        let last = self.hits.len() - 1;
        let next = match self.highlighted {
            None => 0,
            Some(at) => at.saturating_add_signed(step).min(last),
        };
        self.highlighted = Some(next);
        self.reveal(Target::Hit(self.hits[next]));
        true
    }

    fn reveal(&mut self, target: Target) {
        let Some(area) = layout::area_of(self, target) else {
            return;
        };
        // Where the line stands in the whole list, unscrolled.
        let start = area.y - layout::list(self).y + self.sidebar.pixels();
        let length = |pixels: i32| usize::try_from(pixels).unwrap_or(0);
        let extent = layout::extent(self);
        self.sidebar
            .reveal(length(start), length(area.height), extent);
    }

    fn step_page(&mut self, step: isize, input: &mut Input, open: Opener<'_>) -> bool {
        let count = CATALOG.len() as isize;
        let next = (self.selected.index() as isize + step).rem_euclid(count) as usize;
        self.select(PageId::ALL[next], input, open)
    }

    /// One key. Answers whether anything visible changed.
    pub fn key(
        &mut self,
        input: &mut Input,
        event: &KeyEvent,
        modifiers: Modifiers,
        repeat: bool,
        open: Opener<'_>,
    ) -> bool {
        // A held answer cannot agree to the question its first press opened.
        // Space remains repeatable text when it has no command target.
        let appearance = self.decision_appearance();
        let symbol = event.keysym.raw();
        let activation = keys::Key::from_keysym_as_command(symbol);
        if repeat && matches!(activation, Some(keys::Key::Enter | keys::Key::Escape)) {
            return true;
        }
        if repeat && activation == Some(keys::Key::Space) {
            let press =
                keys::KeyPress::read(symbol, event.utf8.as_deref(), keys::modifiers(modifiers));
            if self.command_table().matching(&press, symbol).is_some() {
                return true;
            }
        }
        if self.leaving.asking() {
            return self.close_key(input, event, modifiers);
        }
        let press = keys::KeyPress::read(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        );
        // The divider owns its adjustment keys until it declines one; F8
        // still reaches the command that cycles through the window's dividers.
        let mut gave_back = false;
        if self.sidebar_split.has_keys() && press.named != Some(keys::Key::F8) && !modifiers.alt {
            let before = layout::page(self);
            let split = layout::split(self);
            let key = press.named.unwrap_or(keys::Key::Character);
            if self.sidebar_split.key(&split, key, modifiers.ctrl) {
                self.divider_moved(before);
                return true;
            }
            gave_back = true;
        }
        if let Some(c) = self.command_table().matching(&press, event.keysym.raw()) {
            let action = c.action;
            if action != 4 {
                self.sidebar_split.give_keys_back();
            }
            drop(appearance);
            return self.run_table_command(input, open, action) || gave_back;
        }
        let changed = match self.focus {
            Focus::Search if commands::search_uses(&press, event.keysym.raw()) => {
                self.search_key(input, event, modifiers, open)
            }
            Focus::Search => self
                .current()
                .is_some_and(|page| page.key(input, event, modifiers)),
            Focus::Page => self
                .current()
                .is_some_and(|page| page.key(input, event, modifiers)),
        };
        changed || gave_back
    }

    fn search_key(
        &mut self,
        input: &mut Input,
        event: &KeyEvent,
        modifiers: Modifiers,
        open: Opener<'_>,
    ) -> bool {
        let pending_search =
            self.search_results.protected() && self.search_results.pending().is_some();
        if pending_search {
            match keys::Key::from_keysym(event.keysym.raw()) {
                Some(keys::Key::Enter) => {
                    self.enter_after_search = true;
                    return true;
                }
                Some(keys::Key::Up | keys::Key::Down) => return true,
                _ => {}
            }
        }
        if !pending_search && !self.searching() && !modifiers.ctrl && !modifiers.alt {
            if let Some(key) = keys::Key::from_keysym(event.keysym.raw()) {
                if matches!(
                    key,
                    keys::Key::Up
                        | keys::Key::Down
                        | keys::Key::Left
                        | keys::Key::Right
                        | keys::Key::Home
                        | keys::Key::End
                        | keys::Key::Enter
                ) {
                    let event = self.tree.key(key);
                    match event {
                        seeddesk_app_widgets::tree::Event::Selected(Navigation::Page(id)) => {
                            self.select(id, input, open);
                        }
                        seeddesk_app_widgets::tree::Event::Activated(Navigation::Page(id)) => {
                            self.select(id, input, open);
                            self.focus_on(Focus::Page, input);
                        }
                        seeddesk_app_widgets::tree::Event::Activated(Navigation::Group(group)) => {
                            self.tree.toggle(&Navigation::Group(group));
                        }
                        seeddesk_app_widgets::tree::Event::None => return false,
                        _ => {}
                    }
                    if let Some(id) = self.tree.selected() {
                        let top = layout::tree_layout(self).reveal(id, self.sidebar.pixels());
                        self.sidebar
                            .set(usize::try_from(top).unwrap_or(0), layout::extent(self));
                    }
                    self.sidebar.clamp(layout::extent(self));
                    return true;
                }
            }
        }
        match keys::Key::from_keysym(event.keysym.raw()) {
            Some(keys::Key::Down) => return self.move_highlight(1),
            Some(keys::Key::Up) => return self.move_highlight(-1),
            Some(keys::Key::Enter) => {
                if self.search_results.protected() && self.search_results.pending().is_some() {
                    self.enter_after_search = true;
                    return true;
                }
                let Some(index) = self.highlighted else {
                    return false;
                };
                let opened = self.open_hit(self.hits[index], input, open);
                return self.focus_on(Focus::Page, input) || opened;
            }
            Some(keys::Key::Escape) => {
                if self.clear_search() {
                    return true;
                }
                return self.focus_on(Focus::Page, input);
            }
            Some(keys::Key::Tab) if !modifiers.shift => return self.focus_on(Focus::Page, input),
            _ => {}
        }
        let before = self.search.text().to_owned();
        let changed = input.key(
            &mut SearchHost(self),
            event.keysym.raw(),
            keys::typed_text(
                event.keysym.raw(),
                event.utf8.as_deref(),
                keys::modifiers(modifiers),
            )
            .as_deref(),
            keys::modifiers(modifiers),
        );
        if self.search.text() != before {
            self.search_changed();
        }
        changed
    }

    pub fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        position: (f64, f64),
        open: Opener<'_>,
    ) -> bool {
        let appearance = self.decision_appearance();
        if self.leaving.asking() {
            return self.close_pointer(input, kind, position);
        }
        let (x, y) = position;
        let page_area = layout::page(self);
        let on_page = page_area.holds(x, y);
        let mut changed = false;
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.pointer = Some((x, y));
            }
            PointerEventKind::Leave { .. } => {
                self.pointer = None;
            }
            _ => {}
        }

        // Sidebar divider's grip overlaps both sidebar and page edges, so it intercepts pointer
        // events first unless another capture is already active.
        if self.capture.is_none() || self.sidebar_split.is_held() {
            let before = layout::page(self);
            let split = layout::split(self);
            let pointed = self.sidebar_split.pointer_at(&split, position, kind);
            changed |= pointed.redraw;
            changed |= self.divider_moved(before);
            if pointed.taken {
                // Divider hit clears sidebar hover, sends pointer leave to the page, and drops any
                // page divider's keyboard grab.
                changed |= self.hover(None);
                changed |= self.leave_page(input);
                if self.sidebar_split.has_keys() {
                    if let Some(page) = self.current() {
                        for divider in page.dividers() {
                            changed |= divider.give_keys_back();
                        }
                    }
                }
                return changed;
            }
        }

        let to_page = match self.capture {
            Some(Capture::Page) => true,
            Some(Capture::Sidebar) => false,
            None => on_page && !matches!(kind, PointerEventKind::Leave { .. }),
        };

        if self.over_page && !to_page {
            changed |= self.leave_page(input);
        }

        if to_page {
            changed |= self.hover(None);
            if let PointerEventKind::Press { button, .. } = kind {
                if *button == BTN_LEFT {
                    self.capture = Some(Capture::Page);
                }
                self.focus_undrawn |= self.focus_on(Focus::Page, input);
            }
            let translated = (x - f64::from(page_area.x), y - f64::from(page_area.y));
            self.over_page = !matches!(kind, PointerEventKind::Leave { .. });
            let modifiers = self.modifiers;
            if let Some(page) = self.current() {
                changed |= page.pointer(input, kind, translated, modifiers);
            }
            if let PointerEventKind::Release { button, .. } = kind {
                if *button == BTN_LEFT {
                    self.capture = None;
                    if !on_page {
                        changed |= self.leave_page(input);
                    }
                }
            }
            return changed;
        }

        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                if self.sidebar.held() {
                    let (bar, extent) = (layout::scrollbar(self), layout::extent(self));
                    changed |= self.sidebar.drag(bar, x, y, extent);
                    return changed;
                }
                changed |= self.hover(layout::target_at(self, x, y));
                if self.capture == Some(Capture::Sidebar) && self.pressed == Some(Target::Search) {
                    changed |= input.motion(&mut SearchHost(self), x);
                }
            }
            PointerEventKind::Leave { .. } => {
                self.cancel_search_press();
                changed |= self.hover(None);
            }
            PointerEventKind::Press { button, serial, .. } if *button == BTN_LEFT => {
                input.clipboard.serial(*serial);
                self.capture = Some(Capture::Sidebar);
                let target = layout::target_at(self, x, y);
                self.hover(target);
                self.pressed = target;
                if layout::list(self).holds(x, y) {
                    self.search_results.press(());
                }
                if target == Some(Target::Scrollbar) {
                    let (bar, extent) = (layout::scrollbar(self), layout::extent(self));
                    self.sidebar.press(bar, x, y, extent);
                }
                if target == Some(Target::Search) {
                    self.focus_on(Focus::Search, input);
                    let shift = self.modifiers.shift;
                    input.press(&mut SearchHost(self), x, y, shift);
                }
                changed = true;
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.capture = None;
                self.sidebar.release();
                let pressed = self.pressed.take();
                self.search_results.release();
                if pressed == Some(Target::Search) {
                    input.release(&mut SearchHost(self));
                }
                let target = layout::target_at(self, x, y);
                drop(appearance);
                if pressed.is_some() && pressed == target {
                    self.activate(target.unwrap_or(Target::Search), input, open);
                }
                let activated = pressed.is_some() && pressed == target;
                if let Some(query) = self.search_results.take_ready() {
                    self.apply_query(query);
                }
                let enter = std::mem::take(&mut self.enter_after_search);
                if enter && !activated {
                    if let Some(hit) = self.highlighted.and_then(|at| self.hits.get(at)).copied() {
                        self.open_hit(hit, input, open);
                        self.focus_on(Focus::Page, input);
                    }
                }
                if let Some((x, y)) = self.pointer {
                    let _appearance = self.decision_appearance();
                    self.hovered = layout::target_at(self, x, y);
                }
                changed = true;
            }
            PointerEventKind::Axis { vertical, .. } => {
                // A notch moves the list by as much as one of its pages'
                // lines is tall, and a touchpad as far as it was stroked.
                let notch = usize::try_from(seeddesk_ui::appearance::metric(38)).unwrap_or(0);
                let extent = layout::extent(self);
                changed |= self.sidebar.wheel(Wheel::of(vertical), notch, 1.0, extent);
                changed |= self.hover(layout::target_at(self, x, y));
            }
            _ => {}
        }
        changed
    }

    fn hover(&mut self, target: Option<Target>) -> bool {
        let changed = self.hovered != target;
        self.hovered = target;
        changed
    }

    fn leave_page(&mut self, input: &mut Input) -> bool {
        if !self.over_page {
            return false;
        }
        self.over_page = false;
        let modifiers = self.modifiers;
        let Some(page) = self.current() else {
            return false;
        };
        // Pages treat this exactly as the pointer leaving the window.
        page.pointer(
            input,
            &PointerEventKind::Leave { serial: 0 },
            (-1.0, -1.0),
            modifiers,
        )
    }

    fn activate(&mut self, target: Target, input: &mut Input, open: Opener<'_>) -> bool {
        match target {
            Target::Search | Target::Scrollbar => false,
            Target::ClearSearch => {
                let cleared = self.clear_search();
                self.focus_on(Focus::Search, input) || cleared
            }
            Target::Group(group) => {
                self.tree.toggle(&Navigation::Group(group));
                self.tree.select(&Navigation::Group(group));
                self.sidebar.clamp(layout::extent(self));
                self.focus_on(Focus::Search, input);
                true
            }
            Target::Page(page) => {
                self.select(page, input, open);
                self.focus_on(Focus::Page, input);
                true
            }
            Target::Hit(hit) => {
                self.open_hit(hit, input, open);
                self.focus_on(Focus::Page, input);
                true
            }
        }
    }

    pub fn heading(&self) -> (&'static str, &'static str) {
        let entry = entry(self.selected);
        (entry.display_title(), entry.display_summary())
    }
}

impl Shell {
    /// Window-coordinate rect of the focused control for the magnifier (modal question > search
    /// field > active page control), or None when unfocused.
    pub fn focus_geometry(&self) -> Option<FocusGeometry> {
        if !self.keyboard {
            return None;
        }
        let visible = |target: String, area: Rect| {
            FocusGeometry::visible(
                target,
                CursorRectangle {
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    height: area.height,
                },
            )
        };
        if let Some(question) = self.leaving.question() {
            let area = *question.placed()?.buttons.get(question.focused())?;
            return Some(visible(
                format!("question-choice-{}", question.focused()),
                area,
            ));
        }
        match self.focus {
            Focus::Search => Some(visible("search".to_owned(), layout::search_box(self))),
            Focus::Page => {
                let mut geometry = self.current_ref()?.focus_geometry()?;
                if geometry.target.is_empty() {
                    return Some(geometry);
                }
                geometry.target = format!("page-{}-{}", self.selected.index(), geometry.target);
                if let Some(rectangle) = geometry.rectangle.as_mut() {
                    let area = layout::page(self);
                    rectangle.x = rectangle.x.checked_add(area.x)?;
                    rectangle.y = rectangle.y.checked_add(area.y)?;
                }
                Some(geometry)
            }
        }
    }
}

pub struct SearchHost<'a>(pub &'a mut Shell);

impl Host for SearchHost<'_> {
    fn text_field(&self) -> Option<View<'_>> {
        Some(paint::search_field().view(&self.0.text, &self.0.search, layout::search_text(self.0)))
    }

    fn text_field_mut(&mut self) -> Option<&mut Field> {
        Some(&mut self.0.search)
    }

    fn text_field_changed(&mut self) {
        self.0.search_changed();
    }

    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        layout::search_box(self.0).holds(x, y)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod navigation_tests;
