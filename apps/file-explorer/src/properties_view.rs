//! Modal read-only properties overlay driven by crate::file_manager_host: notifies the host once
//! painted and closes only the exact request lifetime it drew.
//! Captures all keyboard and pointer input so events cannot reach or dismiss underlying browser
//! mutation dialogs.

use std::time::Duration;

use seeddesk_app_file_browser::canvas::Canvas;
use seeddesk_app_file_browser::file_manager::Host;
use seeddesk_app_file_browser::file_properties::{Completion, Kind, Metadata, Properties, Request};
use seeddesk_app_file_browser::geom::Rect;
use seeddesk_app_file_browser::localtime::{self, TimeZone};
use seeddesk_app_file_browser::scroll_view::{ScrollView, Wheel};
use seeddesk_app_file_browser::shell::{
    CursorShape, Desk, Key, PointerEvent, PointerEventKind, WindowId, BTN_LEFT,
};
use seeddesk_app_file_browser::text::Text;
use seeddesk_app_file_browser::widget::{Hierarchy, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_file_browser::{dialog, regional, widget_source};
use seeddesk_ui::ButtonState;

use super::{Browser, Explorer};

#[cfg(test)]
#[path = "properties_view_tests.rs"]
mod tests;

const DEFINITION: WidgetSource = widget_source!(Definition);
const ACTION: WidgetSource = widget_source!(Action);
const CLOSE: [dialog::Button<'static>; 1] = [dialog::Button::primary("Close")];

/// What the view keeps between frames. Everything it shows is read from the
/// host every time.
pub(super) struct View {
    /// The request the last frame drew, which is the one a close names.
    painted: Option<u64>,
    /// The request the host has been told is shown.
    reported: Option<u64>,
    scroll: ScrollView,
    hovered: bool,
    pressed: bool,
    size: (i32, i32),
}

impl View {
    pub(super) fn new() -> Self {
        Self {
            painted: None,
            reported: None,
            scroll: ScrollView::new(),
            hovered: false,
            pressed: false,
            size: (0, 0),
        }
    }
}

struct Words {
    lifetime: u64,
    title: String,
    message: String,
    note: Option<&'static str>,
}

fn words(host: &Host, zone: &TimeZone) -> Option<Words> {
    let request = host.properties_request()?;
    let completion = host
        .properties()
        .filter(|completion| completion.lifetime == request.lifetime);
    Some(Words {
        lifetime: request.lifetime,
        title: title(request),
        message: completion.map_or_else(|| waiting(request), |done| describe(done, zone)),
        note: completion.is_none().then_some("Reading the details…"),
    })
}

impl Explorer {
    pub(super) fn showing_properties(&self) -> bool {
        matches!(self.app, Browser::Own(_))
            && self
                .file_manager
                .as_ref()
                .is_some_and(|connection| connection.host.properties_request().is_some())
    }

    fn with_properties_layout<R>(
        &self,
        body: impl FnOnce(&Text, &Words, &dialog::Spec<'_>, &dialog::Placed) -> R,
    ) -> Option<R> {
        let Browser::Own(app) = &self.app else {
            return None;
        };
        let words = words(&self.file_manager.as_ref()?.host, &app.zone)?;
        let view = &self.properties;
        let spec = dialog::Spec::new(&words.title, &words.message, &CLOSE)
            .width(dialog::standard_width() * 3 / 2)
            .scrollable()
            .scrolled(view.scroll.offset())
            .note(words.note)
            .steady(1)
            .focused(Some(0));
        let placed = dialog::layout(
            Rect::new(0, 0, view.size.0, view.size.1),
            &app.text,
            &spec,
            &dialog::DialogStyle::standard(),
        );
        Some(body(&app.text, &words, &spec, &placed))
    }

    pub(super) fn paint_properties(&mut self, canvas: &mut Canvas) {
        self.properties.size = canvas.size();
        let current = if self.showing_properties() {
            self.file_manager
                .as_ref()
                .and_then(|connection| connection.host.properties_request())
                .map(|request| request.lifetime)
        } else {
            None
        };
        let Some(lifetime) = current else {
            self.properties.painted = None;
            return;
        };
        if self.properties.painted != Some(lifetime) {
            self.properties.scroll = ScrollView::new();
            self.properties.hovered = false;
            self.properties.pressed = false;
        }
        if let Some(extent) = self.with_properties_layout(|_, _, _, placed| placed.message_extent) {
            self.properties.scroll.clamp(extent);
        }
        let (hovered, pressed) = (self.properties.hovered, self.properties.pressed);
        let drawn = self.with_properties_layout(|text, words, spec, placed| {
            dialog::paint(
                canvas,
                text,
                placed,
                spec,
                &dialog::DialogStyle::standard(),
                |_| ButtonState::from_pointer(true, hovered, pressed),
            );
            words.lifetime
        });
        self.properties.painted = drawn;
    }

    /// After the frame that drew a request, tell the host it is shown, once.
    /// The host hands the window the focus the asking program passed on.
    pub(super) fn report_properties_shown(&mut self, desk: &mut Desk<Self>) {
        let current = self
            .file_manager
            .as_ref()
            .and_then(|connection| connection.host.properties_request())
            .map(|request| request.lifetime);
        let painted = self.properties.painted;
        if current.is_none() || painted != current || self.properties.reported == painted {
            return;
        }
        let (Some(connection), Some(lifetime)) = (self.file_manager.as_mut(), painted) else {
            return;
        };
        self.properties.reported = Some(lifetime);
        connection.properties_shown(desk, self.window, lifetime);
    }

    /// How soon the loop has to turn again to report a panel just drawn.
    pub(super) fn properties_wait(&self) -> Option<Duration> {
        (self.properties.painted.is_some()
            && self.properties.painted != self.properties.reported
            && self.showing_properties())
        .then_some(Duration::ZERO)
    }

    /// Close the request the panel drew, and let the host go on with what it
    /// held back while the panel stood.
    fn close_properties_view(&mut self, desk: &mut Desk<Self>) {
        let Some(lifetime) = self.properties.painted.take() else {
            return;
        };
        self.properties.reported = None;
        self.properties.hovered = false;
        self.properties.pressed = false;
        if let Some(connection) = self.file_manager.as_mut() {
            connection.close_properties(lifetime);
        }
        self.dirty = true;
        self.flush_requests(desk);
        desk.redraw(self.window);
    }

    fn scroll_properties(&mut self, lines: isize) {
        let Some((first, line, extent)) = self.with_properties_layout(|_, _, _, placed| {
            (
                placed.message_first,
                placed.message_line_height,
                placed.message_extent,
            )
        }) else {
            return;
        };
        let scroll = &mut self.properties.scroll;
        scroll.set(first.saturating_mul(line), extent);
        scroll.scroll_by(
            lines.saturating_mul(isize::try_from(line).unwrap_or(1)),
            extent,
        );
    }

    pub(super) fn properties_key(&mut self, desk: &mut Desk<Self>, key: &Key<'_>) -> bool {
        const RETURN: u32 = 0xff0d;
        const KEYPAD_ENTER: u32 = 0xff8d;
        const ESCAPE: u32 = 0xff1b;
        const SPACE: u32 = 0x20;
        const HOME: u32 = 0xff50;
        const UP: u32 = 0xff52;
        const DOWN: u32 = 0xff54;
        const PAGE_UP: u32 = 0xff55;
        const PAGE_DOWN: u32 = 0xff56;
        const END: u32 = 0xff57;
        if !self.showing_properties() {
            return false;
        }
        let page = self
            .with_properties_layout(|_, _, _, placed| placed.lines.len().saturating_sub(1).max(1))
            .and_then(|lines| isize::try_from(lines).ok())
            .unwrap_or(1);
        match key.keysym() {
            RETURN | KEYPAD_ENTER | ESCAPE | SPACE if !key.repeat => {
                self.close_properties_view(desk);
            }
            UP => self.scroll_properties(-3),
            DOWN => self.scroll_properties(3),
            PAGE_UP => self.scroll_properties(-page),
            PAGE_DOWN => self.scroll_properties(page),
            HOME => {
                self.properties.scroll.reset();
            }
            END => self.scroll_properties(isize::MAX),
            _ => {}
        }
        true
    }

    /// Every pointer event while the panel stands is the panel's: behind it
    /// is the wash, which a press puts nowhere.
    pub(super) fn properties_pointer(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        if !self.showing_properties() {
            return false;
        }
        let (x, y) = event.position;
        let Some((close, bar, extent, line)) = self.with_properties_layout(|_, _, _, placed| {
            (
                placed.buttons.first().copied(),
                placed.message_bar,
                placed.message_extent,
                placed.message_line_height,
            )
        }) else {
            return false;
        };
        let on_close = close.is_some_and(|button| button.holds(x, y));
        let view = &mut self.properties;
        match &event.kind {
            PointerEventKind::Press { button, .. }
                if *button == BTN_LEFT && view.scroll.press(bar, x, y, extent) =>
            {
                view.pressed = false;
            }
            PointerEventKind::Motion { .. } if view.scroll.held() => {
                view.scroll.drag(bar, x, y, extent);
            }
            PointerEventKind::Release { button, .. }
                if *button == BTN_LEFT && view.scroll.release() => {}
            PointerEventKind::Leave { .. } => {
                view.scroll.release();
                view.hovered = false;
                view.pressed = false;
            }
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                view.hovered = on_close;
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                view.hovered = on_close;
                view.pressed = on_close;
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let pressed = std::mem::take(&mut view.pressed);
                view.hovered = on_close;
                if pressed && on_close {
                    self.close_properties_view(desk);
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                view.scroll.clamp(extent);
                view.scroll
                    .wheel_lines(Wheel::of(vertical), 3, line, extent);
            }
            _ => {}
        }
        desk.redraw(window);
        true
    }

    pub(super) fn properties_cursor(&self) -> Option<CursorShape> {
        self.showing_properties().then(|| {
            CursorShape::for_button(
                self.properties
                    .hovered
                    .then(|| ButtonState::from_pointer(true, true, self.properties.pressed)),
            )
        })
    }

    fn properties_at(&self, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
        let mut hierarchy = Hierarchy::new();
        let size = self.properties.size;
        self.with_properties_layout(|_, words, spec, placed| {
            hierarchy.push_rect(
                words.title.clone(),
                "window",
                false,
                Rect::new(0, 0, size.0, size.1),
                &[DEFINITION],
            );
            dialog::inspect(&mut hierarchy, placed, spec, x, y, &[DEFINITION], &[ACTION]);
        })?;
        hierarchy.finish(x, y)
    }

    /// What **Point at...** says while the panel stands, or nothing when it
    /// does not and the browser answers.
    pub(super) fn properties_inspect(
        &self,
        x: f64,
        y: f64,
    ) -> Option<Option<WidgetInspectionPayload>> {
        self.showing_properties().then(|| self.properties_at(x, y))
    }

    pub(super) fn properties_inventory(
        &self,
        max_nodes: u32,
    ) -> Option<seeddesk_app_ui::inventory::Inventory> {
        if !self.showing_properties() {
            return None;
        }
        let size = self.properties.size;
        let areas =
            self.with_properties_layout(|_, _, _, placed| placed.areas().collect::<Vec<_>>())?;
        Some(seeddesk_app_ui::inventory::collect(
            seeddesk_app_file_browser::widget::build_id(),
            max_nodes,
            std::iter::once(Rect::new(0, 0, size.0, size.1))
                .chain(areas)
                .map(Rect::middle),
            |x, y| self.properties_at(x, y),
            &[],
            |node| seeddesk_app_ui::inventory::Interaction {
                interactive: node.interactive,
                enabled: node.interactive,
                supports_press: node.interactive,
                ..Default::default()
            },
        ))
    }
}

fn title(request: &Request) -> String {
    match request.paths.as_slice() {
        [only] => format!(
            "Properties of {}",
            only.file_name()
                .unwrap_or(only.as_os_str())
                .to_string_lossy()
        ),
        paths => format!("Properties of {} items", regional::integer(paths.len())),
    }
}

fn waiting(request: &Request) -> String {
    request
        .paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn describe(completion: &Completion, zone: &TimeZone) -> String {
    if completion.entries.is_empty() {
        return "There was nothing to read.".to_owned();
    }
    completion
        .entries
        .iter()
        .map(|entry| facts(entry, zone))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn facts(entry: &Properties, zone: &TimeZone) -> String {
    let mut lines = vec![format!("Name: {}", entry.name.to_string_lossy())];
    if let Some(parent) = entry.path.parent() {
        lines.push(format!("In: {}", parent.display()));
    }
    match &entry.metadata {
        Ok(metadata) => metadata_lines(metadata, zone, &mut lines),
        Err(error) => lines.push(format!("Its details could not be read: {error}")),
    }
    match &entry.link_target {
        Some(Ok(target)) => lines.push(format!("Points to: {}", target.display())),
        Some(Err(error)) => lines.push(format!("Where it points could not be read: {error}")),
        None => {}
    }
    match &entry.target_metadata {
        Some(Ok(target)) => lines.push(format!(
            "What it points to: {}, {}",
            kind(target.kind).to_lowercase(),
            size(target)
        )),
        Some(Err(error)) => lines.push(format!(
            "What it points to is missing or cannot be read: {error}"
        )),
        None => {}
    }
    lines.join("\n")
}

fn metadata_lines(metadata: &Metadata, zone: &TimeZone, lines: &mut Vec<String>) {
    lines.push(format!("Kind: {}", kind(metadata.kind)));
    lines.push(format!("Size: {}", size(metadata)));
    lines.push(format!(
        "Space used on disk: {}",
        regional::size(metadata.allocated_bytes)
    ));
    lines.push(format!("Permissions: {}", permissions(metadata.mode)));
    lines.push(format!(
        "Owner: user {}, group {}",
        metadata.uid, metadata.gid
    ));
    lines.push(format!(
        "Modified: {}",
        when(metadata.modified.seconds, zone)
    ));
    lines.push(format!(
        "Accessed: {}",
        when(metadata.accessed.seconds, zone)
    ));
    // Unix's change time is when the entry's details last changed — its
    // name, owner or permissions as well as its contents — never when it
    // was made.
    lines.push(format!(
        "Details changed: {}",
        when(metadata.changed.seconds, zone)
    ));
    lines.push(format!(
        "Created: {}",
        metadata.created.map_or_else(
            || "not recorded by this file system".to_owned(),
            |created| when(localtime::unix_seconds(created), zone),
        )
    ));
    lines.push(format!(
        "Names for it on this disk: {}",
        regional::integer(metadata.hard_links)
    ));
    lines.push(format!(
        "Identity: inode {} on device {}",
        metadata.inode, metadata.device
    ));
}

const fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::File => "File",
        Kind::Directory => "Folder",
        Kind::Symlink => "Link",
        Kind::Socket => "Socket",
        Kind::Fifo => "Named pipe",
        Kind::BlockDevice => "Block device",
        Kind::CharacterDevice => "Character device",
        Kind::Other => "Other",
    }
}

/// How large an entry is. A folder's own size is its entry's, not what it
/// holds, and a link's is the path it stores.
fn size(metadata: &Metadata) -> String {
    let exact = format!(
        "{} ({} bytes)",
        regional::size(metadata.bytes),
        regional::integer(metadata.bytes)
    );
    match metadata.kind {
        Kind::Directory => format!("{exact} for the folder entry itself, not what it holds"),
        Kind::Symlink => format!("{exact} for the link itself"),
        _ => exact,
    }
}

fn permissions(mode: u32) -> String {
    let bit = |mask: u32, letter: char| if mode & mask == 0 { '-' } else { letter };
    let mut text = String::new();
    for (read, write, run, special, with_run, without_run) in [
        (0o400, 0o200, 0o100, 0o4000, 's', 'S'),
        (0o40, 0o20, 0o10, 0o2000, 's', 'S'),
        (0o4, 0o2, 0o1, 0o1000, 't', 'T'),
    ] {
        text.push(bit(read, 'r'));
        text.push(bit(write, 'w'));
        text.push(match (mode & run != 0, mode & special != 0) {
            (true, true) => with_run,
            (false, true) => without_run,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    format!("{text} ({:04o})", mode & 0o7777)
}

fn when(seconds: i64, zone: &TimeZone) -> String {
    regional::date_time(localtime::civil(seconds, zone.offset_at(seconds)))
}
