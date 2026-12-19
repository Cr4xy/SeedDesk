//! Metadata and notice texts are embedded at compile time relative to the app's manifest directory;
//! no source checkout or network is needed at runtime. [`show`] opens About directly and [`help`]
//! (or the shell's Alt+H binding for menu-less apps) opens the Help menu sharing the same window
//! and notice reader.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_ui::ButtonState;
use serde::Deserialize;

use crate::shell::{
    self, Application, CursorShape, Desk, Frame, Key, NoFields, PointerEvent, PointerEventKind,
    WindowId, BTN_LEFT,
};
use crate::widget::{Hierarchy, WidgetInspectionPayload};
use crate::widget_source;
use crate::{canvas::Canvas, dialog, geom::Rect, menu, picture, text::Text};

pub type AppComponent = seeddesk_app_ui::stall::SeedDeskComponent;

/// The app's own compile-time inputs, never paths read at runtime.
#[derive(Clone, Copy)]
pub struct Info {
    pub manifest: &'static str,
    pub version: &'static str,
    pub license: &'static str,
    pub inventory: &'static str,
    /// The manifest's icon path and its embedded bytes. An app with no icon
    /// passes `None`; a supplied path is checked against the manifest.
    pub icon: Option<(&'static str, &'static [u8])>,
    pub component: seeddesk_app_ui::stall::SeedDeskComponent,
}

#[macro_export]
macro_rules! app_about {
    () => { $crate::app_about!(@info None) };
    ($icon:literal) => { $crate::app_about!(@info Some(($icon, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $icon))))) };
    (@info $icon:expr) => {
        $crate::about::Info {
            manifest: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/seeddesk-app.toml")),
            version: env!("CARGO_PKG_VERSION"),
            license: env!("CARGO_PKG_LICENSE"),
            inventory: include_str!(env!("SEEDDESK_APP_NOTICE_INVENTORY")),
            icon: $icon,
            component: { const COMPONENT: $crate::about::AppComponent = $crate::about::component(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/seeddesk-app.toml"))); COMPONENT },
        }
    };
}

#[macro_export]
macro_rules! app_about_test {
    ($icon:literal) => {
        #[test]
        fn the_embedded_about_data_matches_this_apps_manifest() {
            let info = $crate::app_about!($icon);
            let details = info.details().expect("the app's embedded About data");
            assert!(!details.title.is_empty());
            assert!(!details.version.is_empty());
            assert!(!details.license.is_empty());
            assert!(details.icon.is_some());
        }
    };
}

pub const fn component(manifest: &'static str) -> seeddesk_app_ui::stall::SeedDeskComponent {
    seeddesk_app_ui::stall::SeedDeskComponent::Application(
        seeddesk_app_ui::stall::ApplicationId::declared(seeddesk_app_ui::stall::manifest_id(
            manifest,
        )),
    )
}

/// Read a quoted top-level manifest property. SeedDesk's app manifest uses
/// one-line strings for its title and icon; table properties are excluded.
fn property(manifest: &str, name: &str) -> Result<Option<String>, String> {
    property_at(manifest, None, name)
}
fn property_at(manifest: &str, table: Option<&str>, name: &str) -> Result<Option<String>, String> {
    let mut selected = table.is_none();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            let header = line.split('#').next().unwrap_or(line).trim();
            selected = table.is_some_and(|table| {
                header
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .is_some_and(|s| s.trim() == table)
            });
            continue;
        }
        if !selected {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != name {
            continue;
        }
        let unreadable = || format!("The app's {name} cannot be read.");
        let value = value.trim();
        if let Some(rest) = value.strip_prefix('\'') {
            let (string, tail) = rest.split_once('\'').ok_or_else(unreadable)?;
            if !tail.trim().is_empty() && !tail.trim().starts_with('#') {
                return Err(unreadable());
            }
            return Ok(Some(string.into()));
        }
        let mut characters = value.char_indices();
        if characters.next().map(|(_, c)| c) != Some('"') {
            return Err(unreadable());
        }
        let mut decoded = String::new();
        while let Some((at, character)) = characters.next() {
            match character {
                '"' => {
                    let tail = value[at + 1..].trim();
                    if !tail.is_empty() && !tail.starts_with('#') {
                        return Err(unreadable());
                    }
                    return Ok(Some(decoded));
                }
                '\\' => {
                    let escape = characters.next().map(|(_, c)| c).ok_or_else(unreadable)?;
                    decoded.push(match escape {
                        'b' => '\u{0008}',
                        't' => '\t',
                        'n' => '\n',
                        'f' => '\u{000c}',
                        'r' => '\r',
                        '"' => '"',
                        '\\' => '\\',
                        'u' | 'U' => {
                            let mut number = 0_u32;
                            for _ in 0..if escape == 'u' { 4 } else { 8 } {
                                let digit = characters
                                    .next()
                                    .and_then(|(_, c)| c.to_digit(16))
                                    .ok_or_else(unreadable)?;
                                number = number
                                    .checked_mul(16)
                                    .and_then(|n| n.checked_add(digit))
                                    .ok_or_else(unreadable)?;
                            }
                            char::from_u32(number).ok_or_else(unreadable)?
                        }
                        _ => return Err(unreadable()),
                    });
                }
                _ => decoded.push(character),
            }
        }
        return Err(unreadable());
    }
    Ok(None)
}

#[derive(Deserialize)]
struct Inventory {
    schema: u32,
    notices: BTreeMap<String, Notice>,
}

/// One complete notice, including its copyright and license text.
#[derive(Deserialize, Debug, PartialEq, Eq)]
pub struct Notice {
    pub origins: Vec<String>,
    pub text: String,
}

/// Validated data displayed by the window. It reads every notice in the
/// inventory, including material and native sources as well as crates.
#[derive(Debug)]
pub struct Details {
    pub title: String,
    pub version: &'static str,
    pub license: &'static str,
    pub icon: Option<picture::Picture>,
    pub notices: Vec<Notice>,
}

/// Read an embedded localized title/description, independently falling back to
/// the canonical root value. Only data already embedded in this app is read.
pub fn localized_property(
    manifest: &str,
    name: &str,
    language: crate::regional::Language,
) -> Result<Option<String>, String> {
    let table = format!("locales.{}", language.tag());
    match property_at(manifest, Some(&table), name)? {
        Some(value) if !value.trim().is_empty() => Ok(Some(value)),
        _ => property(manifest, name),
    }
}

impl Info {
    pub fn details(self) -> Result<Details, String> {
        let title = localized_property(
            self.manifest,
            "title",
            crate::regional::preferences().language,
        )?
        .filter(|s| !s.is_empty())
        .ok_or("The app's name is missing from its manifest.")?;
        let icon = match (property(self.manifest, "icon")?, self.icon) {
            (None, None) => None,
            (Some(path), Some((embedded_path, bytes))) if path == embedded_path => Some(
                picture::decode(
                    bytes,
                    picture::Limits {
                        max_edge: 1024,
                        max_pixels: 1024 * 1024,
                    },
                )
                .map_err(|error| error.to_string())?,
            ),
            _ => return Err("The embedded icon does not match the app's manifest.".into()),
        };
        let inventory: Inventory = serde_json::from_str(self.inventory)
            .map_err(|_| "The app's third-party notices cannot be read.")?;
        if inventory.schema != 2 {
            return Err("The app's third-party notices use an unsupported format.".into());
        }
        let mut notices: Vec<_> = inventory.notices.into_values().collect();
        notices.sort_by(|a, b| a.origins.cmp(&b.origins).then_with(|| a.text.cmp(&b.text)));
        Ok(Details {
            title,
            version: self.version,
            license: self.license,
            icon,
            notices,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Help,
    Summary,
    Notice(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    About,
    Notices,
    Previous,
    Next,
    Back,
    Close,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::About => crate::localization::text("About…"),
            Self::Notices => crate::localization::text("Third-party notices"),
            Self::Previous => crate::localization::text("Previous"),
            Self::Next => crate::localization::text("Next"),
            Self::Back => crate::localization::text("About"),
            Self::Close => crate::localization::text("Close"),
        }
    }
}

pub struct View {
    pub details: Details,
    /// The display title in each of [`crate::regional::Language::ALL`].
    titles: Option<Vec<String>>,
    pub page: Page,
    text: Text,
    /// A notice is wrapped once for its width, not on every layout.
    wrapping: dialog::WrapMemory,
    size: (i32, i32),
    scroll: crate::scroll_view::ScrollView,
    focused: usize,
    hovered: Option<usize>,
    pressed: Option<usize>,
    pub closed: bool,
    complaint: Option<String>,
    app_build: String,
    shared_build: Option<String>,
    /// A compact Help menu opens the full About window after its own shell
    /// closes. Both stay on the same owned window thread.
    next_window: Option<Rc<Cell<Option<Page>>>>,
}

impl View {
    pub fn new(
        details: Details,
        page: Page,
        app_build: &str,
        shared_build: Option<&str>,
    ) -> Result<Self, String> {
        Ok(Self {
            details,
            titles: None,
            page,
            text: Text::new()?,
            wrapping: dialog::WrapMemory::default(),
            size: (720, 560),
            scroll: crate::scroll_view::ScrollView::new(),
            focused: 0,
            hovered: None,
            pressed: None,
            closed: false,
            complaint: None,
            app_build: app_build.into(),
            shared_build: shared_build.map(str::to_owned),
            next_window: None,
        })
    }

    /// Parse embedded display names once. Notice text and canonical identity stay opaque.
    pub fn with_manifest(mut self, manifest: &str) -> Result<Self, String> {
        use crate::regional::Language;
        let fallback = self.details.title.clone();
        let mut titles = Vec::with_capacity(Language::ALL.len());
        for language in Language::ALL {
            titles.push(
                localized_property(manifest, "title", language)?
                    .unwrap_or_else(|| fallback.clone()),
            );
        }
        self.titles = Some(titles);
        Ok(self)
    }
    pub fn display_title(&self) -> &str {
        self.titles.as_ref().map_or(&self.details.title, |titles| {
            &titles[crate::regional::preferences().language.index()]
        })
    }

    pub fn title(&self) -> String {
        match self.page {
            Page::Help => {
                crate::localization::format("about.help", &[("app", self.display_title())])
            }
            Page::Summary => {
                crate::localization::format("about.title", &[("app", self.display_title())])
            }
            Page::Notice(index) => crate::localization::format(
                "about.notices",
                &[
                    ("index", &crate::regional::integer(index + 1)),
                    (
                        "count",
                        &crate::regional::integer(self.details.notices.len()),
                    ),
                ],
            ),
        }
    }

    pub fn message(&self) -> String {
        match self.page {
            Page::Help => String::new(),
            Page::Summary => {
                let shared = self
                    .shared_build
                    .as_deref()
                    .map(|s| crate::localization::format("about.shared", &[("build", s)]))
                    .unwrap_or_default();
                crate::localization::format(
                    "about.summary",
                    &[
                        ("app", self.display_title()),
                        ("version", self.details.version),
                        ("license", self.details.license),
                        ("build", &self.app_build),
                        ("shared", &shared),
                        (
                            "count",
                            &crate::regional::integer(self.details.notices.len()),
                        ),
                    ],
                )
            }
            Page::Notice(index) => self
                .details
                .notices
                .get(index)
                .map(|notice| format!("{}\n\n{}", notice.origins.join("\n"), notice.text))
                .unwrap_or_default(),
        }
    }

    pub fn command_table(&self) -> crate::commands::Table<Action> {
        use crate::commands::{Command, Shortcut, Table};
        use crate::{icon::Common, keys::Key};
        let close = Command::new(Action::Close, Action::Close.label(), Common::Close);
        let mut table = match self.page {
            Page::Help => Table::new([
                Command::new(
                    Action::About,
                    crate::localization::format("about.action", &[("app", self.display_title())]),
                    Common::Command(crate::icon::CommandIcon::Help),
                ),
                close,
            ]),
            Page::Summary => Table::new([
                Command::new(Action::Notices, Action::Notices.label(), Common::Open)
                    .enabled(!self.details.notices.is_empty()),
                close,
            ]),
            Page::Notice(index) => Table::new([
                Command::new(
                    Action::Previous,
                    Action::Previous.label(),
                    Common::ChevronLeft,
                )
                .enabled(index > 0),
                Command::new(Action::Next, Action::Next.label(), Common::ChevronRight)
                    .enabled(index.saturating_add(1) < self.details.notices.len()),
                Command::new(Action::Back, Action::Back.label(), Common::ChevronLeft),
                close,
            ]),
        };
        let escape = if matches!(self.page, Page::Notice(_)) {
            Action::Back
        } else {
            Action::Close
        };
        let enter = if self.page == Page::Help {
            0
        } else {
            self.focused
        };
        for (index, entry) in table.commands.iter_mut().enumerate() {
            if entry.action == escape {
                entry.shortcuts.extend([
                    Shortcut::named(Key::Escape),
                    Shortcut::named(Key::Escape).shift(),
                ]);
            }
            if index == enter {
                entry.shortcuts.extend([
                    Shortcut::named(Key::Enter),
                    Shortcut::named(Key::Enter).shift(),
                ]);
            }
        }
        table
    }

    pub fn actions(&self) -> Vec<(Action, dialog::Button<'static>)> {
        self.command_table()
            .commands
            .into_iter()
            .filter(|c| self.page != Page::Help || c.action == Action::About)
            .map(|c| {
                let button = if matches!(c.action, Action::About | Action::Close) {
                    dialog::Button::primary(c.action.label())
                } else {
                    dialog::Button::plain(c.action.label())
                };
                (c.action, button.enabled(c.enabled))
            })
            .collect()
    }

    pub fn act(&mut self, action: Action) {
        match action {
            Action::About | Action::Back => {
                if self.page == Page::Help {
                    if let Some(next) = &self.next_window {
                        next.set(Some(Page::Summary));
                        self.closed = true;
                    }
                }
                self.page = Page::Summary;
            }
            Action::Notices if !self.details.notices.is_empty() => self.page = Page::Notice(0),
            Action::Previous => {
                if let Page::Notice(index) = self.page {
                    self.page = Page::Notice(index.saturating_sub(1));
                }
            }
            Action::Next => {
                if let Page::Notice(index) = self.page {
                    self.page = Page::Notice(
                        index
                            .saturating_add(1)
                            .min(self.details.notices.len().saturating_sub(1)),
                    );
                }
            }
            Action::Close => self.closed = true,
            Action::Notices => return,
        }
        self.scroll.reset();
        self.focused = self
            .actions()
            .iter()
            .position(|(_, b)| b.enabled)
            .unwrap_or(0);
        self.hovered = None;
        self.pressed = None;
    }

    fn spec<'a>(
        &'a self,
        title: &'a str,
        message: &'a str,
        buttons: &'a [dialog::Button<'a>],
    ) -> dialog::Spec<'a> {
        dialog::Spec::new(title, message, buttons)
            .width(self.size.0 - 24)
            .scrolled(self.scroll.offset())
            .scrollable()
            .remembered(&self.wrapping)
            .focused(Some(self.focused))
            .complaint(self.complaint.as_deref())
            .content(
                if self.page == Page::Summary && self.details.icon.is_some() {
                    dialog::Content::exactly(64)
                } else {
                    dialog::Content::NONE
                },
            )
    }

    fn layout(&self) -> dialog::Placed {
        let actions = self.actions();
        let buttons: Vec<_> = actions.iter().map(|(_, b)| *b).collect();
        dialog::layout(
            Rect::new(0, 0, self.size.0, self.size.1),
            &self.text,
            &self.spec(&self.title(), &self.message(), &buttons),
            &dialog::DialogStyle::standard(),
        )
    }

    fn menu(&self) -> (Vec<menu::Row<Action>>, menu::Placed) {
        let rows = self.command_table().menu([Action::About]);
        let placed = menu::layout(
            &rows,
            menu::Anchor::Point(12, 12),
            Rect::new(0, 0, self.size.0, self.size.1),
            &self.text,
            &menu::MenuStyle::standard(),
        );
        (rows, placed)
    }

    pub fn paint(&mut self, canvas: &mut Canvas) {
        self.size = canvas.size();
        self.text.set_scale(canvas.scale());
        canvas.fill(
            Rect::new(0, 0, self.size.0, self.size.1),
            crate::theme::role_background(),
        );
        if self.page == Page::Help {
            let (rows, placed) = self.menu();
            menu::paint(
                canvas,
                &self.text,
                &placed,
                &rows,
                Some(0),
                self.pressed,
                &menu::MenuStyle::standard(),
                1.0,
            );
            return;
        }
        let actions = self.actions();
        let buttons: Vec<_> = actions.iter().map(|(_, b)| *b).collect();
        let title = self.title();
        let message = self.message();
        let placed = self.layout();
        self.scroll.clamp(placed.message_extent);
        let spec = self.spec(&title, &message, &buttons);
        dialog::paint(
            canvas,
            &self.text,
            &placed,
            &spec,
            &dialog::DialogStyle::standard(),
            |index| {
                ButtonState::from_pointer(
                    buttons[index].enabled,
                    self.hovered == Some(index),
                    self.pressed == Some(index),
                )
            },
        );
        if self.page == Page::Summary {
            if let Some(icon) = &self.details.icon {
                canvas.picture(Rect::new(placed.content.x, placed.content.y, 64, 64), icon);
            }
        }
    }

    fn scroll_by(&mut self, lines: isize) {
        let placed = self.layout();
        let first = placed
            .message_first
            .saturating_mul(placed.message_line_height);
        self.scroll.set(first, placed.message_extent);
        self.scroll.scroll_by(
            lines.saturating_mul(placed.message_line_height as isize),
            placed.message_extent,
        );
    }

    pub fn key_press(&mut self, keysym: u32, shift: bool, repeat: bool) {
        let press = crate::keys::KeyPress::read(
            keysym,
            None,
            seeddesk_ui::TextFieldModifiers {
                shift,
                ..Default::default()
            },
        );
        if let Some(entry) = self.command_table().matching(&press, keysym) {
            if !repeat && entry.enabled {
                self.act(entry.action);
            }
            return;
        }
        self.navigate(keysym, shift);
    }

    fn navigate(&mut self, keysym: u32, shift: bool) {
        match keysym {
            0xff09 | 0xfe20 => {
                let actions = self.actions();
                for _ in 0..actions.len() {
                    self.focused = if shift {
                        (self.focused + actions.len() - 1) % actions.len()
                    } else {
                        (self.focused + 1) % actions.len()
                    };
                    if actions[self.focused].1.enabled {
                        break;
                    }
                }
            }
            0xff55 => {
                self.scroll_by(-((self.layout().lines.len().saturating_sub(1)).max(1) as isize))
            }
            0xff56 => self.scroll_by((self.layout().lines.len().saturating_sub(1)).max(1) as isize),
            0xff52 => self.scroll_by(-3),
            0xff54 => self.scroll_by(3),
            0xff50 => {
                self.scroll.reset();
            }
            0xff57 => self.scroll_by(isize::MAX),
            _ => {}
        }
    }

    pub fn pointer_event(&mut self, event: &PointerEvent) {
        let (x, y) = event.position;
        if self.page != Page::Help {
            let placed = self.layout();
            let extent = placed.message_extent;
            match event.kind {
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } if self.scroll.press(placed.message_bar, x, y, extent) => {
                    self.pressed = None;
                    self.hovered = None;
                    let offset = self.scroll.offset() / placed.message_line_height
                        * placed.message_line_height;
                    self.scroll.set(offset, extent);
                    return;
                }
                PointerEventKind::Motion { .. } if self.scroll.held() => {
                    self.scroll.drag(placed.message_bar, x, y, extent);
                    let offset = self.scroll.offset() / placed.message_line_height
                        * placed.message_line_height;
                    self.scroll.set(offset, extent);
                    return;
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } if self.scroll.release() => {
                    self.pressed = None;
                    return;
                }
                PointerEventKind::Leave { .. } => {
                    self.scroll.release();
                }
                PointerEventKind::Axis { vertical, .. } => {
                    self.scroll.clamp(extent);
                    self.scroll.wheel_lines(
                        crate::scroll_view::Wheel::of(&vertical),
                        3,
                        placed.message_line_height,
                        extent,
                    );
                    return;
                }
                _ => {}
            }
        }
        let hit = if self.page == Page::Help {
            let (_, p) = self.menu();
            p.row_at(x, y)
        } else {
            self.layout().button_at(x, y)
        };
        match &event.kind {
            PointerEventKind::Leave { .. } => {
                self.hovered = None;
                self.pressed = None;
            }
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => self.hovered = hit,
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.hovered = hit;
                self.pressed = hit;
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let pressed = self.pressed.take();
                self.hovered = hit;
                if pressed.is_some() && pressed == hit {
                    if self.page == Page::Help {
                        self.act(Action::About);
                    } else if let Some((action, button)) =
                        hit.and_then(|hit| self.actions().get(hit).copied())
                    {
                        if button.enabled {
                            self.act(action);
                        }
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let lines = if vertical.discrete != 0 {
                    vertical.discrete as isize * 3
                } else {
                    (vertical.absolute / 12.0) as isize
                };
                self.scroll_by(lines);
            }
            _ => {}
        }
    }

    pub fn at(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        let mut hierarchy = Hierarchy::new();
        hierarchy.push_rect(
            self.title(),
            "window",
            false,
            Rect::new(0, 0, self.size.0, self.size.1),
            &[widget_source!(Definition)],
        );
        if self.page == Page::Help {
            let (rows, placed) = self.menu();
            menu::inspect(
                &mut hierarchy,
                &placed,
                &rows,
                crate::localization::text("Help"),
                x,
                y,
                &[widget_source!(Definition)],
                |_| vec![widget_source!(Action)],
            );
        } else {
            let actions = self.actions();
            let buttons: Vec<_> = actions.iter().map(|(_, b)| *b).collect();
            dialog::inspect(
                &mut hierarchy,
                &self.layout(),
                &self.spec(&self.title(), &self.message(), &buttons),
                x,
                y,
                &[widget_source!(Definition)],
                &[widget_source!(Action)],
            );
            if self.page == Page::Summary && self.details.icon.is_some() {
                let content = self.layout().content;
                let icon = Rect::new(content.x, content.y, 64, 64);
                if icon.holds(x, y) {
                    hierarchy.push_rect(
                        crate::localization::text("App icon"),
                        "image",
                        false,
                        icon,
                        &[widget_source!(Draw)],
                    );
                }
            }
        }
        hierarchy.finish(x, y)
    }
}

impl Application for View {
    fn appearance_changed(&mut self, desk: &mut Desk<Self>, _: bool) {
        for window in desk.windows().collect::<Vec<_>>() {
            desk.set_title(window, &self.title());
        }
    }

    type Fields<'a> = NoFields;
    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }
    fn commands(&self, _: WindowId) -> crate::commands::Table<u32> {
        self.command_table().map(|action| action as u32)
    }
    fn command(&mut self, desk: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        let Some(entry) = self
            .command_table()
            .commands
            .into_iter()
            .find(|c| c.action as u32 == action && c.enabled)
        else {
            return false;
        };
        self.act(entry.action);
        desk.set_title(window, &self.title());
        if self.closed {
            desk.close(window);
        }
        true
    }
    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        View::paint(self, &mut frame.canvas());
    }
    fn resized(&mut self, desk: &mut Desk<Self>, window: WindowId, width: i32, height: i32) {
        self.size = (width, height);
        let placed = self.layout();
        self.scroll.set(
            placed
                .message_first
                .saturating_mul(placed.message_line_height),
            placed.message_extent,
        );
        desk.set_title(window, &self.title());
    }
    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.text.set_scale(scale);
    }
    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &Key<'_>) -> bool {
        if let Some(entry) = self.command_table().matching(&key.press(), key.keysym()) {
            if !key.repeat && entry.enabled {
                self.act(entry.action);
            }
        } else {
            self.navigate(key.keysym(), key.modifiers.shift);
        }
        desk.set_title(window, &self.title());
        if self.closed {
            desk.close(window);
        }
        true
    }
    fn pointer(&mut self, desk: &mut Desk<Self>, window: WindowId, event: &PointerEvent) -> bool {
        self.pointer_event(event);
        desk.set_title(window, &self.title());
        if self.closed {
            desk.close(window);
        }
        true
    }
    fn cursor(&self, _: WindowId) -> CursorShape {
        CursorShape::for_button(self.hovered.map(|index| {
            ButtonState::from_pointer(
                self.page == Page::Help
                    || self
                        .actions()
                        .get(index)
                        .is_some_and(|(_, button)| button.enabled),
                true,
                self.pressed == self.hovered,
            )
        }))
    }
    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        self.at(x, y)
    }
    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        let mut areas: Vec<_> = if self.page == Page::Help {
            self.menu().1.areas().collect()
        } else {
            self.layout().areas().collect()
        };
        if self.page == Page::Summary && self.details.icon.is_some() {
            let content = self.layout().content;
            areas.push(Rect::new(content.x, content.y, 64, 64));
        }
        seeddesk_app_ui::inventory::collect(
            crate::widget::build_id(),
            max_nodes,
            std::iter::once(Rect::new(0, 0, self.size.0, self.size.1))
                .chain(areas)
                .map(|r| {
                    (
                        f64::from(r.x) + f64::from(r.width) / 2.0,
                        f64::from(r.y) + f64::from(r.height) / 2.0,
                    )
                }),
            |x, y| self.at(x, y),
            &[],
            |node| seeddesk_app_ui::inventory::Interaction {
                interactive: node.interactive,
                enabled: node.interactive,
                supports_press: node.interactive,
                ..Default::default()
            },
        )
    }
}

thread_local! {
    static PENDING: RefCell<Option<(Info, Page)>> = const { RefCell::new(None) };
}

/// Take the app's pending menu request. Tests use the same request the shell
/// consumes, so driving a command never opens a real desktop in a test.
pub fn take_request() -> Option<(Info, Page)> {
    PENDING.with(|pending| pending.borrow_mut().take())
}

/// The shell carries out a menu request on the window loop's thread.
pub(crate) fn dispatch_pending() {
    if let Some((info, page)) = take_request() {
        launch(info, page);
    }
}

static OPEN: AtomicBool = AtomicBool::new(false);

/// Open the app's About box. One app process holds at most one such window.
pub fn show(info: Info) {
    PENDING.with(|pending| *pending.borrow_mut() = Some((info, Page::Summary)));
}

pub fn help(info: Info) {
    PENDING.with(|pending| *pending.borrow_mut() = Some((info, Page::Help)));
}

fn launch(info: Info, page: Page) {
    if OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("about-window".into())
        .spawn(move || {
            struct Open;
            impl Drop for Open {
                fn drop(&mut self) {
                    OPEN.store(false, Ordering::Release);
                }
            }
            let _open = Open;
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                let next = Rc::new(Cell::new(Some(page)));
                while let Some(page) = next.take() {
                    let (details, complaint) = match info.details() {
                        Ok(details) => (details, None),
                        Err(reason) => (
                            Details {
                                title: property(info.manifest, "title")
                                    .ok()
                                    .flatten()
                                    .unwrap_or_else(|| info.component.id().into()),
                                version: info.version,
                                license: info.license,
                                icon: None,
                                notices: Vec::new(),
                            },
                            Some(reason),
                        ),
                    };
                    let mut view = View::new(
                        details,
                        if complaint.is_some() {
                            Page::Summary
                        } else {
                            page
                        },
                        crate::widget::build_id(),
                        Some(seeddesk_app_ui::build_identity::shared_build_id()),
                    )?
                    .with_manifest(info.manifest)?;
                    view.complaint = complaint;
                    view.next_window = Some(next.clone());
                    let window = if view.page == Page::Help {
                        shell::Window::new(view.title(), 400, 80).minimum(280, 72)
                    } else {
                        shell::Window::new(view.title(), 720, 560).minimum(620, 420)
                    };
                    shell::run(info.component, window, |_, _| Ok(view))?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("The About window could not be opened: {error}");
            }
        });
    if let Err(error) = spawned {
        OPEN.store(false, Ordering::Release);
        eprintln!("The About window could not be opened: {error}");
    }
}

/// Whether this key opens the app's Help menu, before it reaches a field.
pub fn help_key(key: &Key<'_>) -> bool {
    !key.repeat
        && crate::commands::Command::help(())
            .shortcuts
            .iter()
            .any(|s| s.matches(&key.press(), key.keysym()))
}

#[cfg(test)]
mod tests;
