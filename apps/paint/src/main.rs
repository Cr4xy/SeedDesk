//! Window shell adapter keeping core logic compositor-free in app, view, image, tool, and inspect.
//! Clipboard paste reads from a compositor pipe asynchronously across turns until EOF, which is why
//! app::Effect exists.

#![forbid(unsafe_code)]

mod app;
mod art;
mod callout;
mod commands;
mod coverage;
mod exports;
mod follow;
mod formats;
mod history;
mod image;
mod inspect;
#[cfg(test)]
mod localization_tests;
mod messages;
#[cfg(test)]
mod performance;
mod pictures;
mod printing;
mod qr;
mod qr_panel;
mod recovery;
mod repaint;
mod saves;
mod smooth;
#[cfg(test)]
pub(crate) mod test_support;
mod text;
mod tool;
mod view;
mod work;

use seeddesk_app_drawing::{canvas, geom};

use std::path::PathBuf;
use std::time::{Duration, Instant};

use seeddesk_app_ui::clipboard::{
    Clipboard, CopyIntent, PasteFailure, Received, Want, MAX_FILE_LIST_BYTES, PICTURE_TYPES,
};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, DndAction, DropTaking, DropWish, Frame, Key, Pinch,
    PointerEvent, WindowId,
};

use crate::app::{App, Effect, FieldHost};
use crate::geom::Rect;
use crate::text::Text;
use seeddesk_app_widgets::keys;

/// The window label, which matches the catalog title.
pub const TITLE: &str = "Paint";
/// The exact repository revision that produced this executable. The app's
/// Makefile supplies it to rustc and appends `-dirty` outside a clean commit.
pub use seeddesk_app_drawing::widget::build_id;

/// The size asked for at startup, which is what `seeddesk-app.toml` requests.
const INITIAL_WIDTH: i32 = 1_100;
const INITIAL_HEIGHT: i32 = 760;
/// Below this the tools, the colours, and a picture stop fitting beside each
/// other at all.
const MINIMUM_WIDTH: u32 = 560;
const MINIMUM_HEIGHT: u32 = 420;

/// The pictures Paint takes from a paste or a drop, best first: the one form every program of this
/// desktop copies a picture as, which also keeps transparency, and then whatever else browsers and
/// other programs offer that Paint reads.
const PICTURES: [&str; 7] = [
    PICTURE_TYPES[0],
    PICTURE_TYPES[1],
    "image/webp",
    "image/jpeg",
    "image/bmp",
    "image/x-ms-bmp",
    "image/gif",
];
/// What Paint will take a paste or a drop as, best first: a picture, and
/// failing that a list of files whose first is opened.
const PASTED_FORMS: [&str; 8] = [
    PICTURES[0],
    PICTURES[1],
    PICTURES[2],
    PICTURES[3],
    PICTURES[4],
    PICTURES[5],
    PICTURES[6],
    seeddesk_app_ui::file_exchange::URI_LIST,
];
// Whether a drag over the window offers anything Paint would take. A drop or
// a paste is then read as one of them, under that form's own bound
// ([`Taking`]).
const PICTURE_OR_FILES: Want = Want::unbounded(&PASTED_FORMS);
/// A picture is the person's own content: limited by representation and
/// available memory, never by a fixed clipboard byte budget.
const PICTURE_FORMS: Want = Want::unbounded(&PICTURES);
/// A list of files is read up to the shared bound every app reads one with.
/// Paint opens only its first file, so the bound can only leave out paths
/// Paint would never use, and a source that never stops writing is refused.
const FILE_LIST: Want = Want::new(
    &[seeddesk_app_ui::file_exchange::URI_LIST],
    MAX_FILE_LIST_BYTES,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taking {
    Picture,
    Files,
}

impl Taking {
    fn want(self) -> Want {
        match self {
            Self::Picture => PICTURE_FORMS,
            Self::Files => FILE_LIST,
        }
    }

    fn offered(offered: &[String]) -> Self {
        if PICTURE_FORMS.choose(offered).is_some() {
            Self::Picture
        } else {
            Self::Files
        }
    }
}

fn main() {
    if let Some(code) = paint::qr_provider::private_mode() {
        std::process::exit(code);
    }
    let startup = shell::Arguments::new("paint").path().start();
    shell::finish("paint", run(startup.path));
}

fn run(path: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let window = shell::Window::new(crate::messages::text(TITLE), INITIAL_WIDTH, INITIAL_HEIGHT)
        .minimum(MINIMUM_WIDTH, MINIMUM_HEIGHT);
    shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| {
            let mut app = App::start()?;
            // A worker that finishes rings, and the turn of the loop that brings reads its answer.
            let (bell, rung) = shell::calloop::ping::make_ping()?;
            desk.handle().insert_source(rung, |(), (), _| {})?;
            let wake: work::Wake = std::sync::Arc::new(move || bell.ping());
            app.wake_with(&wake);
            app.resized(INITIAL_WIDTH, INITIAL_HEIGHT, 1);
            if let Some(path) = path.as_deref() {
                app.open_path(path);
            }
            app.look_for_unsaved_work();
            // The worker that follows the picture's file as other programs change
            // it. Without one, a clean Save still reads the file first.
            let follower = match follow::Follower::start()
                .and_then(|follower| follower.wake(desk.handle()).map(|()| follower))
            {
                Ok(follower) => Some(follower),
                Err(error) => {
                    app.file_heard(follow::Heard::Trouble {
                        generation: 0,
                        reason: error.to_string(),
                    });
                    None
                }
            };
            Ok(Paint {
                pending_paste: Default::default(),
                pending_drop: None,
                copy_intent: None,
                follower,
                app,
                text: Text::new()?,
                window,
                opened: desk.now(),
            })
        },
    )
}

struct Paint {
    pending_paste: seeddesk_app_ui::paste::PendingPaste<(u64, Taking)>,
    /// The window and document the drop being read was let go over, and what
    /// it is being read as. The shell reads one drop at a time, and what
    /// arrives belongs to the document that took it, not to one started
    /// while it was arriving.
    pending_drop: Option<(WindowId, u64, Taking)>,
    /// The press that asked for the copy being made ready, by the copy's number: what the
    /// clipboard is offered it under, whichever window has the keyboard by then.
    copy_intent: Option<(u64, CopyIntent)>,
    follower: Option<follow::Follower>,
    app: App,
    text: Text,
    window: WindowId,
    opened: Instant,
}

impl Paint {
    fn clock(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.opened).as_millis()).unwrap_or(u64::MAX)
    }

    /// Have painted again what the last event changed, and no more than that.
    fn show_changes(&mut self, desk: &mut Desk<Self>) {
        self.note_copy(desk);
        let (changed, looks) = self.app.repaint.take();
        desk.damage(self.window, changed);
        desk.damage_look(self.window, looks);
    }

    /// Keep hold of the press that just asked for a copy.
    fn note_copy(&mut self, desk: &mut Desk<Self>) {
        let mut asked = None;
        self.app.effects.retain(|effect| match effect {
            Effect::IntendCopy(id) => {
                asked = Some(*id);
                false
            }
            _ => true,
        });
        if let Some(id) = asked {
            self.copy_intent = desk.clipboard().intend_copy().map(|intent| (id, intent));
        }
    }

    /// What the pointer would do changed with a key rather than with the pointer, so its shape is
    /// asked for now instead of when it next moves.
    fn refresh_cursor(&self, desk: &mut Desk<Self>, window: WindowId) {
        let shape = self.cursor(window);
        if self.app.pointer_on_canvas() && desk.cursor_shape() != shape {
            desk.show_cursor(shape);
        }
    }

    fn settle_effects(&mut self, desk: &mut Desk<Self>) {
        if let Some((path, generation)) = self.app.take_follow_request() {
            if let Some(follower) = &mut self.follower {
                follower.follow(path, generation);
            }
        }
        self.note_copy(desk);
        for effect in std::mem::take(&mut self.app.effects) {
            match effect {
                // Taken note of above, before anything else.
                Effect::IntendCopy(_) => {}
                Effect::OfferClipboard(id) => {
                    let intent = self.copy_intent.take_if(|(of, _)| *of == id);
                    let accepted = intent.zip(self.app.take_prepared_copy(id)).is_some_and(
                        |((_, intent), prepared)| desk.clipboard().offer_prepared(intent, prepared),
                    );
                    self.app.clipboard_offered(id, accepted);
                }
                Effect::OfferQrCopy(target) => {
                    // Resolve this stable press target against the live source
                    // on the same turn as publication, never at decode time.
                    let accepted = self.app.qr_text_for_copy(&target).is_some_and(|text| {
                        let mut payload = String::new();
                        if payload.try_reserve_exact(text.len()).is_err() {
                            return false;
                        }
                        payload.push_str(text);
                        desk.clipboard().copy_text(payload)
                    });
                    self.app.qr_clipboard_offered(target, accepted);
                }
                Effect::RequestPaste(context) => {
                    if context != self.app.paste_context() {
                        continue;
                    }
                    self.request_paste(desk.clipboard(), context, Taking::Picture);
                }
                Effect::Exit => desk.exit(),
            }
        }
    }

    /// Read the clipboard as `taking` for the document `context` names. A
    /// paste asks for a picture first, with no bound, and for a bounded list
    /// of files only once no picture is offered.
    fn request_paste(&mut self, clipboard: &mut Clipboard, context: u64, taking: Taking) {
        if !self
            .pending_paste
            .request(clipboard, taking.want(), (context, taking))
        {
            self.app.paste_found_nothing();
        }
    }

    fn receive_paste(&mut self, clipboard: &mut Clipboard, pasted: Result<Received, PasteFailure>) {
        let Some(((context, taking), result)) = self.pending_paste.take(pasted) else {
            return;
        };
        if context != self.app.paste_context() {
            return;
        }
        if taking == Taking::Picture && matches!(result, Err(PasteFailure::Unsuitable)) {
            self.request_paste(clipboard, context, Taking::Files);
            return;
        }
        self.use_transfer(result, taking, false);
    }

    fn use_transfer(
        &mut self,
        transfer: Result<Received, PasteFailure>,
        taking: Taking,
        dropped: bool,
    ) {
        match transfer {
            Err(PasteFailure::Unsuitable) => self.app.paste_found_nothing(),
            Err(PasteFailure::Unreadable) => self.app.report_trouble(messages::plain(
                match (dropped, taking) {
                    (true, Taking::Picture) => "The dropped picture could not be read.",
                    (true, Taking::Files) => "The dropped list of files could not be read.",
                    (false, _) => "The clipboard could not be read.",
                },
            )),
            Err(PasteFailure::TooLong) => self.app.report_trouble(messages::plain(match taking {
                Taking::Picture => "That picture is larger than Paint can take in.",
                Taking::Files => {
                    "That list of files is too long for Paint to read. Copy or drag only the picture you want to open."
                }
            })),
            Ok(received) if received.bytes.is_empty() => self.app.paste_found_nothing(),
            Ok(received) if received.format == seeddesk_app_ui::file_exchange::URI_LIST => {
                self.app.pasted_files(&received.bytes);
            }
            Ok(received) => self.app.pasted_picture(received.bytes),
        }
    }
}

impl Application for Paint {
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    // All text fields (picker, lettering, Paint panels) share one FieldHost so shared field input
    // gets every key first and Paint handles only leftovers.
    type Fields<'a> = seeddesk_app_documents::printing::Fields<'a, FieldHost<'a>>;

    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        if self.app.print.active() {
            seeddesk_app_documents::printing::Fields::Print(&mut self.app.print)
        } else {
            seeddesk_app_documents::printing::Fields::App({
                FieldHost {
                    app: &mut self.app,
                    text: &self.text,
                }
            })
        }
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        let now = self.app.now();
        view::paint(&self.app, &self.text, &mut frame.canvas().at_time(now));
        self.app.paint_qr_panel(&self.text, &mut frame.canvas());
        // **Save changes?** is the shared document flow's, drawn over the
        // very same bytes after the window, so it lands over the picture
        // Paint has just drawn rather than beside it.
        let (width, height) = frame.logical();
        self.app
            .document
            .paint(&mut frame.canvas(), Rect::new(0, 0, width, height));
        self.app.paint_asked(&mut frame.canvas(), &self.text);
        self.app.print.paint(&mut frame.canvas());
    }

    fn paint_foreground(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        // The shell has just painted the command toolbar, so the signs that
        // stand on its buttons are drawn over it here.
        if self.app.shell_toolbar().is_some() {
            view::paint_toolbar_badges(&self.app, &self.app.layout(), &mut frame.canvas());
        }
    }

    fn resized(&mut self, desk: &mut Desk<Self>, window: WindowId, width: i32, height: i32) {
        self.app.set_clock(desk.now());
        self.app.resized(width, height, desk.scale(window));
    }

    fn scale_changed(&mut self, desk: &mut Desk<Self>, window: WindowId, scale: i32) {
        // Everything is drawn at the scale it will be shown at, so a window
        // on a dense output is crisp rather than magnified.
        self.text.set_scale(scale);
        let (width, height) = desk.size(window);
        self.app.resized(width, height, scale);
    }

    fn command_toolbar(
        &self,
        _: WindowId,
    ) -> Option<seeddesk_app_documents::commands::ToolbarArea> {
        self.app.shell_toolbar()
    }
    fn commands(&self, _: WindowId) -> seeddesk_app_documents::commands::Table<u32> {
        if !self.app.print.active() && self.app.qr_open() {
            return self.app.qr_panel_commands();
        }
        seeddesk_app_documents::commands::printing(self.app.window_commands(), &self.app.print)
    }
    fn command(&mut self, desk: &mut Desk<Self>, _: WindowId, action: u32) -> bool {
        self.app.set_clock(desk.now());
        if let Some(handled) = self.app.print.window_command(action) {
            return handled;
        }
        if self.app.qr_open() {
            return self.app.qr_panel_command(action);
        }
        let handled = self.app.run_window_command(action);
        self.note_copy(desk);
        handled
    }

    fn key_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        self.app.set_clock(desk.now());
        if self.app.print.active() {
            let taken = self.app.print.key(key);
            desk.redraw(window);
            return taken;
        }
        if self.app.qr_open() {
            self.app.qr_panel_key(key, &self.text);
            desk.redraw(window);
            return true;
        }
        if let Some(action) = self
            .commands(window)
            .matching(&key.press(), key.keysym())
            .filter(|c| c.window == Some(seeddesk_app_documents::commands::WindowAction::Print))
            .map(|c| c.action)
        {
            if !key.repeat {
                self.command(desk, window, action);
                desk.redraw(window);
            }
            return true;
        }
        let taken = self.app.lettering_key(&key.press());
        if taken {
            self.refresh_cursor(desk, window);
            self.show_changes(desk);
        }
        taken
    }

    fn appearance_changed(&mut self, _: &mut Desk<Self>, layout_changed: bool) {
        self.app.refresh_language();
        // Every control moved with the new sizes, so whatever the pointer was
        // standing on is not what it stands on now.
        if layout_changed {
            self.app.clamp_column();
            self.app.pointer_left();
        }
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &Key<'_>) -> bool {
        if self.app.print.active() || self.app.qr_open() {
            return true;
        }
        let press = key.press();
        // A held key keeps acting, as every key always has here: a held arrow
        // keeps nudging what floats, or the picture. Only a control of a panel
        // is pressed once, however long its key is held.
        if key.repeat && self.app.on_a_panel_control() && press.named != Some(keys::Key::Tab) {
            return false;
        }
        self.app.key(&press);
        self.refresh_cursor(desk, window);
        self.show_changes(desk);
        false
    }

    fn key_released(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &Key<'_>) -> bool {
        self.app.key_released(&key.press());
        self.refresh_cursor(desk, window);
        self.show_changes(desk);
        false
    }

    fn modifiers_changed(
        &mut self,
        desk: &mut Desk<Self>,
        modifiers: shell::Modifiers,
        _: u32,
    ) -> bool {
        self.app.set_modifiers(keys::modifiers(modifiers));
        self.refresh_cursor(desk, self.window);
        self.show_changes(desk);
        false
    }

    fn keyboard_focus(&mut self, desk: &mut Desk<Self>, window: WindowId, focused: bool) -> bool {
        if focused {
            self.app.set_modifiers(desk.modifiers());
        } else {
            self.app.release_held_keys();
        }
        self.refresh_cursor(desk, window);
        // The caret and the focus marks come and go with the keyboard.
        true
    }

    fn keyboard_removed(&mut self, desk: &mut Desk<Self>) -> bool {
        self.app.release_held_keys();
        self.refresh_cursor(desk, self.window);
        self.show_changes(desk);
        false
    }

    fn pointer_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        self.app.set_clock(desk.now());
        if self.app.print.active() {
            let taken = self.app.print.pointer(event);
            desk.redraw(window);
            return taken;
        }
        if self.app.qr_open() {
            self.app.qr_panel_pointer(event, &self.text);
            desk.redraw(window);
            return true;
        }
        if self.app.words_take_keys() {
            self.app.aim_at_words(event.position.1);
            if matches!(event.kind, shell::PointerEventKind::Axis { .. }) {
                // All the lines of the words are shown at once, so the wheel over them turns the
                // picture larger and smaller as it does beside them.
                self.pointer(desk, window, event);
                return true;
            }
        }
        false
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        if self.app.print.active() || self.app.qr_open() {
            return true;
        }
        self.app
            .pointer_event(event.position, &event.kind, desk.modifiers());
        self.show_changes(desk);
        false
    }

    fn tablet_tool(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: shell::TabletToolEvent,
    ) -> bool {
        self.app.set_clock(desk.now());
        if self.app.print.active()
            && matches!(event.kind, shell::TabletToolEventKind::ProximityIn { .. })
        {
            return false;
        }
        let occupied = desk.tablet_tool_input_suppressed(event.tool)
            || (desk.pointer_input_occupied()
                && !self.app.tablet_controls_own(event.tool)
                && !desk.tablet_tool_owns_input(event.tool));
        self.app.tablet_tool_owned(event, occupied);
        for pointer in self.app.take_tablet_pointers() {
            desk.forward_pointer(window, pointer);
        }
        self.show_changes(desk);
        true
    }

    fn pinch(&mut self, desk: &mut Desk<Self>, _: WindowId, pinch: &Pinch) -> bool {
        if self.app.print.active() || self.app.qr_open() {
            return true;
        }
        self.app.set_clock(desk.now());
        self.app.pinch(pinch);
        self.show_changes(desk);
        false
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        if self.app.qr_open() {
            return CursorShape::for_button(self.app.qr_panel.hovered_state(&self.app));
        }
        self.app.cursor()
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        [self.app.wait(self.clock(now)), self.app.print.wait()]
            .into_iter()
            .flatten()
            .min()
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if self.app.print.poll() {
            desk.redraw_all();
        }

        for heard in self.follower.iter().flat_map(follow::Follower::heard) {
            self.app.file_heard(heard);
        }
        self.app.set_clock(now);
        self.app.tick(self.clock(now));
        // What the status line shows of exporting follows what the tick
        // brought in: a copy written, and the buttons of a failed one.
        self.app.follow_exports();
        self.settle_effects(desk);
        desk.set_title(self.window, &self.app.window_title());
        self.show_changes(desk);
        seeddesk_app_window::footage::hold_while(self.app.recording_waits());
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.app.set_clock(desk.now());
        // Close dismisses a print dialog still being prepared and continues closing in the same
        // turn, but keeps the dialog and aborts close if the printing service already holds the
        // job.
        if self.app.print.active()
            && self.app.print.try_dismiss()
                != seeddesk_app_documents::printing::Dismissal::Withdrawn
        {
            desk.redraw(window);
            return;
        }

        self.app.qr_cancel();
        // A changed picture asks first; the window closes once there is no
        // unsaved work, through [`Effect::Exit`].
        self.app.request_close();
    }

    fn pasted(&mut self, desk: &mut Desk<Self>, pasted: Result<Received, PasteFailure>) {
        self.app.set_clock(desk.now());
        self.receive_paste(desk.clipboard(), pasted);
    }

    fn drag_over(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        offered: &[String],
    ) -> Option<DropWish> {
        if self.app.qr_open() {
            return None;
        }
        DropWish::copy_of(PICTURE_OR_FILES, offered)
    }

    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        window: WindowId,
        _: f64,
        _: f64,
        offered: &[String],
        _: DndAction,
    ) -> DropTaking {
        if self.app.qr_open() {
            self.pending_drop = None;
            return DropTaking::Refused;
        }
        let taking = Taking::offered(offered);
        self.pending_drop = Some((window, self.app.paste_context(), taking));
        DropTaking::Read(taking.want())
    }

    fn drop_received(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        dropped: Result<Received, PasteFailure>,
    ) {
        self.app.set_clock(desk.now());
        // Whatever arrives, success or failure, answers the drop that was
        // taken; one for a document replaced meanwhile says nothing to the
        // document that replaced it.
        let Some((taken, context, taking)) = self.pending_drop.take() else {
            return;
        };
        if (taken, context) != (window, self.app.paste_context()) {
            return;
        }
        if self.app.qr_open() {
            return;
        }
        // Unsuitable drops were already refused during drag hover, so ignore them without an error.
        if !matches!(dropped, Err(PasteFailure::Unsuitable)) {
            self.use_transfer(dropped, taking, true);
        }
    }

    fn accessibility_snapshot(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        snapshot: &mut seeddesk_app_window::accessibility::WindowSnapshot,
    ) {
        if self.app.qr_open() {
            return;
        }
        if let Some((picking, places)) = self
            .app
            .picking()
            .and_then(|picking| Some((picking, self.app.layout().picker(picking.choosing)?)))
        {
            snapshot.range(
                places.strip,
                seeddesk_app_window::accessibility::Range {
                    current: picking.picker.hue(),
                    minimum: 0.0,
                    maximum: 360.0,
                    increment: 1.0,
                    writable: true,
                },
            );
        }
    }
    fn accessibility_action(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        target: &seeddesk_app_window::accessibility::Target,
        action: &seeddesk_app_window::accessibility::Action,
    ) -> Option<bool> {
        if self.app.qr_open() {
            return Some(false);
        }
        if let seeddesk_app_window::accessibility::Action::Value(value) = action {
            // The strip is known by where it stands: its name follows the
            // interface language.
            let strip = self
                .app
                .picking()
                .and_then(|picking| self.app.layout().picker(picking.choosing))
                .map(|places| places.strip);
            let on_strip = target.role == "slider"
                && strip
                    .zip(target.point())
                    .is_some_and(|(strip, (x, y))| strip.holds(x, y));
            let accepted = on_strip && self.app.set_picker_hue(*value);
            if accepted {
                desk.redraw(window);
            }
            return Some(accepted);
        }
        None
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        seeddesk_app_documents::printing::inspect_or(&self.app.print, x, y, || {
            inspect::payload(&self.app, &self.text, x, y)
        })
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        seeddesk_app_documents::printing::inventory_or(&self.app.print, max_nodes, || {
            inspect::inventory(&self.app, &self.text, max_nodes)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        chose_file, open_window as window, plain_recovery_copy, AppearanceGuard,
    };
    use seeddesk_app_ui::clipboard::PICTURE;
    use seeddesk_app_window::shell::test::TestWindow;

    #[test]
    fn an_idle_window_asks_to_be_woken_for_nothing() {
        let mut window = window();
        window.advance(Duration::from_secs(5));
        let now = window.now();
        assert_eq!(
            Application::wait(window.app(), now),
            None,
            "a window with nothing under way sleeps until something happens"
        );
    }

    #[test]
    fn an_unsaved_stroke_survives_a_refused_window_resize() {
        let mut window = window();
        let before = window.app.image.clone();
        let at = window.app.placement().window_point(100.5, 100.5);
        window.click(at.0, at.1);
        let painted = window.app.image.clone();
        assert_ne!(painted, before);
        assert!(window.app.can_undo());
        window
            .refuse_frame_allocations(true)
            .resize(3000, 1600)
            .set_scale(2);
        assert!(window.drawing_refused());
        assert!(window.is_open(window.window()));
        assert_eq!(window.app.image, painted);
        assert!(window.app.can_undo());
        window.click(200.0, 150.0);
        assert_eq!(window.app.image, painted);
        window.refuse_frame_allocations(false).resize(800, 600);
        assert!(!window.drawing_refused());
        assert_eq!(window.app.image, painted);
    }

    #[test]
    fn a_paste_for_a_replaced_document_cannot_apply_or_report_a_failure() {
        let results = || {
            [
                Err(PasteFailure::Unsuitable),
                Err(PasteFailure::Unreadable),
                Err(PasteFailure::TooLong),
                Ok(Received::new(
                    PICTURE,
                    formats::encode(&image::Image::new(2, 3, image::WHITE).unwrap()).unwrap(),
                )),
                Ok(Received::new(
                    seeddesk_app_ui::file_exchange::URI_LIST,
                    b"file:///no-such-old-picture.png\r\n".to_vec(),
                )),
            ]
        };
        for taking in [Taking::Picture, Taking::Files] {
            for result in results() {
                let mut window = window();
                let paint = window.app_mut();
                let context = paint.app.paste_context();
                paint.pending_paste.request_with((context, taking), || true);
                paint.app.run(app::Command::New);
                let original = paint.app.image.clone();
                let status = paint.app.status.text().to_owned();
                window.with(|paint, desk| paint.receive_paste(desk.clipboard(), result));
                let paint = window.app();
                assert_eq!(paint.app.image, original);
                assert_eq!(paint.app.status.text(), status);
                assert!(paint.app.floating.is_none());
                assert!(paint.app.document.path().is_none());
            }
        }
    }

    #[test]
    fn a_drop_taken_before_the_document_was_replaced_cannot_apply_or_report() {
        fn picture() -> Vec<u8> {
            formats::encode(&image::Image::new(2, 3, 0xffff_0000).unwrap()).unwrap()
        }
        let results = || {
            [
                Err(PasteFailure::Unsuitable),
                Err(PasteFailure::Unreadable),
                Err(PasteFailure::TooLong),
                Ok(Received::new(PICTURE, Vec::new())),
                Ok(Received::new(PICTURE, picture())),
                Ok(Received::new(
                    seeddesk_app_ui::file_exchange::URI_LIST,
                    b"file:///no-such-old-picture.png\r\n".to_vec(),
                )),
            ]
        };
        for replacement in [app::Command::New, app::Command::Open] {
            for result in results() {
                // File Explorer, standing in, is still being asked which file.
                let _explorer = seeddesk_app_services::file_question::stand_in::answering(|_| None);
                let mut window = window();
                let taking = window.with(|paint, desk| {
                    let target = paint.window;
                    paint.drop_here(desk, target, 5.0, 5.0, &[], DndAction::Copy)
                });
                assert!(matches!(taking, DropTaking::Read(_)));
                window.app_mut().app.run(replacement);
                let before = window.app().app.image.clone();
                let status = window.app().app.status.text().to_owned();
                window.with(move |paint, desk| {
                    let target = paint.window;
                    paint.drop_received(desk, target, result);
                });
                let paint = window.app();
                assert!(paint.app.image == before);
                assert_eq!(paint.app.status.text(), status);
                assert!(paint.app.floating.is_none());
                assert!(paint.app.document.path().is_none());
                assert!(!paint.app.opening());
            }
        }
        let mut window = window();
        window.with(|paint, desk| {
            let target = paint.window;
            paint.drop_here(desk, target, 5.0, 5.0, &[], DndAction::Copy);
            // Zooming changes how the picture is shown, not which it is.
            paint.app.run(app::Command::ZoomIn);
            paint.drop_received(desk, target, Ok(Received::new(PICTURE, picture())));
        });
        assert!(window.app().app.image == image::Image::new(2, 3, 0xffff_0000).unwrap());
        let status = window.app().app.status.text().to_owned();
        window.with(|paint, desk| {
            let target = paint.window;
            paint.drop_received(desk, target, Err(PasteFailure::Unreadable));
        });
        assert_eq!(window.app().app.status.text(), status);
        window.with(|paint, desk| {
            let target = paint.window;
            paint.drop_here(desk, target, 5.0, 5.0, &[], DndAction::Copy);
            paint.drop_received(desk, target, Err(PasteFailure::Unreadable));
        });
        assert!(window.app().app.status.is_trouble());
    }

    #[test]
    fn dragged_rows_and_columns_survive_release_but_one_pixel_deselects() {
        for (end, expected) in [
            ((120, 50), Rect::new(100, 50, 21, 1)),
            ((100, 80), Rect::new(100, 50, 1, 31)),
        ] {
            let mut window = window();
            window.app_mut().app.choose_tool(tool::Tool::Select);
            window.app_mut().app.settings.selecting = tool::Selecting::Box;
            let at = |window: &TestWindow<Paint>, (x, y): (i32, i32)| {
                window
                    .app
                    .placement()
                    .window_point(f64::from(x) + 0.5, f64::from(y) + 0.5)
            };
            let from = at(&window, (100, 50));
            let to = at(&window, end);
            window
                .move_to(from.0, from.1)
                .press(shell::BTN_LEFT)
                .move_to(to.0, to.1);
            assert_eq!(window.app.selection, Some(expected));
            window.release(shell::BTN_LEFT);
            assert_eq!(window.app.selection, Some(expected));
            assert!(window.app.drag.is_none());

            let click = at(&window, (200, 150));
            window.click(click.0, click.1);
            assert_eq!(window.app.selection, None);
        }
    }

    #[test]
    fn file_commands_finish_held_strokes_even_when_the_question_is_closed() {
        let _explorer = seeddesk_app_services::file_question::stand_in::answering(|_| {
            Some(seeddesk_app_services::file_question::Answer::Cancelled)
        });
        for tool in [tool::Tool::Brush, tool::Tool::Rectangle] {
            for command in [
                app::Command::New,
                app::Command::Open,
                app::Command::Save,
                app::Command::SaveAs,
            ] {
                let mut window = window();
                window.app_mut().app.choose_tool(tool);
                let from = window.app.placement().window_point(100.5, 100.5);
                let to = window.app.placement().window_point(140.5, 120.5);
                window
                    .move_to(from.0, from.1)
                    .press(shell::BTN_LEFT)
                    .move_to(to.0, to.1);
                let (held, letter) = match command {
                    app::Command::New => (seeddesk_app_window::shell::test::CTRL, 'n'),
                    app::Command::Open => (seeddesk_app_window::shell::test::CTRL, 'o'),
                    app::Command::Save => (seeddesk_app_window::shell::test::CTRL, 's'),
                    app::Command::SaveAs => (seeddesk_app_window::shell::test::CTRL_SHIFT, 's'),
                    _ => unreachable!(),
                };
                window.chord(held, shell::Keysym::new(u32::from(letter)));
                assert!(window.app.drag.is_none());
                assert!(window.app.can_undo());
                let picture = window.app.image.clone();
                window
                    .release(shell::BTN_LEFT)
                    .press_key(seeddesk_app_widgets::keys::Key::Escape);
                window.move_to(to.0 + 30.0, to.1 + 30.0);
                assert_eq!(window.app.image, picture);
                window.app_mut().app.run(app::Command::Undo);
                assert_ne!(window.app.image, picture);
            }
        }
    }

    #[test]
    fn a_drag_prefers_direct_png_bytes_over_a_file_list() {
        let offered = vec!["text/uri-list".to_owned(), "image/png".to_owned()];
        assert_eq!(PICTURE_OR_FILES.choose(&offered), Some("image/png"));
        assert_eq!(
            PICTURE_OR_FILES.choose(&["text/uri-list".to_owned()]),
            Some("text/uri-list")
        );
    }

    fn oversized_file_list() -> Vec<u8> {
        let line = b"file:///pictures/not-there.png\r\n";
        line.repeat(MAX_FILE_LIST_BYTES / line.len() + 1)
    }

    /// A picture whose file is larger than a list of files may be: noise,
    /// which compresses to nearly its whole size.
    fn large_picture() -> (image::Image, Vec<u8>) {
        let mut picture = image::Image::new(700, 700, image::WHITE).unwrap();
        let mut noise = 0x2545_f491_u32;
        for y in 0..700 {
            for x in 0..700 {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                picture.set(x, y, 0xff00_0000 | (noise >> 8));
            }
        }
        let bytes = formats::encode(&picture).unwrap();
        assert!(bytes.len() > MAX_FILE_LIST_BYTES);
        (picture, bytes)
    }

    fn paste(window: &mut TestWindow<Paint>) {
        window.app_mut().app.run(app::Command::Paste);
        // A turn asks for a picture; with none offered, the next asks for a
        // list of files.
        for _ in 0..4 {
            window.turn().settle_transfers();
        }
    }

    #[test]
    fn only_a_list_of_files_is_bounded_and_a_picture_never_is() {
        assert!(!PICTURE_FORMS.is_bounded());
        assert_eq!(PICTURE_FORMS.formats(), &PICTURES[..]);
        assert!(FILE_LIST.is_bounded());
        assert_eq!(
            FILE_LIST.formats(),
            &[seeddesk_app_ui::file_exchange::URI_LIST]
        );
        let offered = |forms: &[&str]| {
            forms
                .iter()
                .map(|form| (*form).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            Taking::offered(&offered(&["text/uri-list", "image/png"])),
            Taking::Picture
        );
        assert_eq!(Taking::offered(&offered(&["image/x-png"])), Taking::Picture);
        assert_eq!(Taking::offered(&offered(&["text/uri-list"])), Taking::Files);
    }

    #[test]
    fn an_oversized_pasted_file_list_is_refused_as_a_list_and_a_picture_paste_follows() {
        let refused = crate::messages::text(
            "That list of files is too long for Paint to read. Copy or drag only the picture you want to open.",
        );
        let mut window = window();
        let blank = window.app().app.image.clone();
        window.put_on_clipboard(vec![(
            seeddesk_app_ui::file_exchange::URI_LIST.to_owned(),
            oversized_file_list(),
        )]);
        paste(&mut window);
        assert_eq!(window.app().app.status.text(), refused);
        assert!(window.app().app.status.is_trouble());
        assert!(window.app().app.image == blank);
        assert!(!window.app().app.opening());

        let (picture, bytes) = large_picture();
        window.put_on_clipboard(vec![(PICTURE.to_owned(), bytes)]);
        paste(&mut window);
        assert!(window.app().app.image == picture);
        assert_ne!(window.app().app.status.text(), refused);
    }

    #[test]
    fn an_oversized_dropped_file_list_is_refused_as_a_list_and_a_dropped_picture_is_taken() {
        let refused = crate::messages::text(
            "That list of files is too long for Paint to read. Copy or drag only the picture you want to open.",
        );
        let mut window = window();
        let blank = window.app().app.image.clone();
        let taking = window.drop_at(
            5.0,
            5.0,
            vec![(
                seeddesk_app_ui::file_exchange::URI_LIST.to_owned(),
                oversized_file_list(),
            )],
            DndAction::Copy,
        );
        assert!(matches!(taking, DropTaking::Read(want) if want == FILE_LIST));
        assert_eq!(window.app().app.status.text(), refused);
        assert!(window.app().app.status.is_trouble());
        assert!(window.app().app.image == blank);

        let (picture, bytes) = large_picture();
        let taking = window.drop_at(
            5.0,
            5.0,
            vec![
                (
                    seeddesk_app_ui::file_exchange::URI_LIST.to_owned(),
                    oversized_file_list(),
                ),
                (PICTURE.to_owned(), bytes),
            ],
            DndAction::Copy,
        );
        assert!(matches!(taking, DropTaking::Read(want) if want == PICTURE_FORMS));
        assert!(window.app().app.image == picture);
    }

    #[test]
    fn an_unreadable_drop_is_said_of_what_was_dropped() {
        for (offered, said) in [
            (
                seeddesk_app_ui::file_exchange::URI_LIST,
                "The dropped list of files could not be read.",
            ),
            (PICTURE, "The dropped picture could not be read."),
        ] {
            let mut window = window();
            window.with(|paint, desk| {
                let target = paint.window;
                paint.drop_here(
                    desk,
                    target,
                    5.0,
                    5.0,
                    &[offered.to_owned()],
                    DndAction::Copy,
                );
                paint.drop_received(desk, target, Err(PasteFailure::Unreadable));
            });
            assert_eq!(window.app().app.status.text(), crate::messages::text(said));
            assert!(window.app().app.status.is_trouble());
        }
    }

    /// The same two pixels in every form a browser or another program may offer them in.
    fn forms() -> Vec<(&'static str, Vec<u8>)> {
        use seeddesk_app_media::picture::jpeg;
        let red = 0xffff_0000;
        let png = formats::encode(&image::Image::new(16, 8, red).unwrap()).unwrap();
        let jpeg = jpeg::encode(16, 8, &[red; 128], 95).unwrap();
        let mut bmp = Vec::from(*b"BM");
        bmp.extend_from_slice(&[0; 8]);
        bmp.extend_from_slice(&54_u32.to_le_bytes());
        bmp.extend_from_slice(&40_u32.to_le_bytes());
        bmp.extend_from_slice(&16_i32.to_le_bytes());
        bmp.extend_from_slice(&8_i32.to_le_bytes());
        bmp.extend_from_slice(&1_u16.to_le_bytes());
        bmp.extend_from_slice(&24_u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        bmp.extend([0, 0, 255].repeat(128));
        vec![
            ("image/png", png.clone()),
            ("image/x-png", png),
            ("image/jpeg", jpeg),
            ("image/bmp", bmp.clone()),
            ("image/x-ms-bmp", bmp),
        ]
    }

    #[test]
    fn pictures_other_programs_offer_are_pasted_and_dropped_whatever_their_form() {
        for (form, bytes) in forms() {
            let mut window = window();
            window.put_on_clipboard(vec![
                ("text/html".to_owned(), b"<img>".to_vec()),
                (form.to_owned(), bytes.clone()),
            ]);
            paste(&mut window);
            let pasted = &window.app().app.image;
            assert_eq!((pasted.width(), pasted.height()), (16, 8), "{form}");
            assert!(pasted.pixel(8, 4) >> 16 & 0xff > 0xf0, "{form}");

            let mut window = self::window();
            assert!(window.drag_over(5.0, 5.0, &["text/html", form]).is_some());
            let offered = vec![(form.to_owned(), bytes)];
            let taking = window.drop_at(5.0, 5.0, offered, DndAction::Copy);
            assert!(matches!(taking, DropTaking::Read(want) if want == PICTURE_FORMS));
            assert_eq!(window.app().app.image.width(), 16, "{form}");
        }
        // Where a program offers several, the one that keeps transparency and every pixel wins.
        let offered = |forms: &[&str]| -> Vec<String> {
            forms.iter().map(|form| (*form).to_owned()).collect()
        };
        for (forms, read) in [
            (&["image/jpeg", "image/webp", "image/png"][..], "image/png"),
            (&["image/gif", "image/jpeg"], "image/jpeg"),
            (&["text/uri-list", "image/webp"], "image/webp"),
            (&["image/gif"], "image/gif"),
        ] {
            assert_eq!(PICTURE_OR_FILES.choose(&offered(forms)), Some(read));
        }
    }

    #[test]
    fn a_copy_made_ready_later_is_offered_for_the_press_that_asked_unless_a_newer_one_was() {
        use crate::test_support::hold_work;
        use seeddesk_app_window::shell::test::CTRL;
        use seeddesk_app_window::shell::Keysym;
        let copied = |window: &TestWindow<Paint>| {
            let bytes = window.copied("image/png")?;
            Some(formats::decode(&bytes).expect("a picture"))
        };
        for newer in [false, true] {
            let mut window = window();
            window.app_mut().app.image = image::Image::new(5, 4, 0xffff_0000).unwrap();
            let held = hold_work(window.app_mut().app.copy_work_for_test());
            window.chord(CTRL, Keysym::c);
            assert!(window.app().copy_intent.is_some(), "taken at the press");
            assert!(copied(&window).is_none());
            // The keyboard goes to another window before the picture is ready.
            window.focus(false);
            if newer {
                window.put_text_on_clipboard("copied there since");
            }
            let (job, reply) = held.borrow_mut().remove(0);
            reply.send(app::work_copy(job)).unwrap();
            window.turn();
            let status = window.app().app.status.text().to_owned();
            if newer {
                assert_eq!(window.copied_text().as_deref(), Some("copied there since"));
                assert!(window.app().app.status.is_trouble(), "{status}");
            } else {
                assert_eq!(copied(&window).map(|picture| picture.width()), Some(5));
                assert!(!window.app().app.status.is_trouble(), "{status}");
            }
            assert!(window.app().copy_intent.is_none());
        }
    }

    #[test]
    fn an_unusable_drag_is_not_accepted() {
        assert_eq!(PICTURE_OR_FILES.choose(&["text/plain".to_owned()]), None);
        assert_eq!(
            DropWish::copy_of(PICTURE_OR_FILES, &["text/plain".to_owned()]),
            None
        );
    }
    #[test]
    fn text_size_changes_clamp_the_column_before_revealing_a_command() {
        use seeddesk_app_window::shell::Application;
        use seeddesk_ui::appearance;
        let appearance = AppearanceGuard::new();
        appearance.adopt_with(|s| s.preferences.text_size = appearance::TextSize::LARGEST);
        let mut window = window();
        window.app_mut().app.resized(560, 420, 1);
        window.app_mut().app.choose_tool(tool::Tool::Text);
        let bottom = window.app().app.layout().column_extent.furthest();
        window.app_mut().app.column_scroll =
            seeddesk_app_widgets::scroll_view::ScrollView::at(bottom);
        appearance.adopt_with(|s| s.preferences.text_size = appearance::TextSize::SMALLEST);
        window.with(|paint, desk| paint.appearance_changed(desk, true));
        assert!(
            window.app().app.column_scroll.offset()
                <= window.app().app.layout().column_extent.furthest()
        );
        window.app_mut().app.choose_tool(tool::Tool::Select);
        let chosen = window
            .app()
            .app
            .layout()
            .area_of(app::Target::Tool(tool::Tool::Select))
            .unwrap();
        assert_eq!(
            chosen.intersect(window.app().app.layout().column_view),
            chosen
        );
    }
    #[test]
    fn delayed_png_and_file_list_pastes_are_retired_by_open_open_path_and_recovery() {
        use seeddesk_app_documents::document;
        use seeddesk_app_services::file_question;
        use seeddesk_app_storage::test_support::Directory;
        for replacement in 0..3 {
            for files in [false, true] {
                let directory = Directory::new(&format!("paste-context-{replacement}-{files}"));
                let path = directory.path.join("opened.png");
                let new = image::Image::new(7, 4, 0xff00_00ff).unwrap();
                seeddesk_atomic_file::write(&path, formats::encode(&new).unwrap()).unwrap();
                let mut window = window();
                let paint = window.app_mut();
                let context = paint.app.paste_context();
                paint.pending_paste.request_with(
                    (
                        context,
                        if files {
                            Taking::Files
                        } else {
                            Taking::Picture
                        },
                    ),
                    || true,
                );
                match replacement {
                    0 => {
                        let reads = paint.app.withhold_reads_for_test();
                        let chosen = path.clone();
                        let _files =
                            file_question::stand_in::answering(move |_| Some(chose_file(&chosen)));
                        paint.app.run(app::Command::Open);
                        paint.app.tick(0);
                        assert!(paint.app.opening());
                        let deliver = reads.borrow_mut().remove(0);
                        deliver(new.clone());
                        paint.app.tick(0);
                        assert!(!paint.app.opening());
                    }
                    1 => paint.app.open_path(&path),
                    _ => {
                        let copy = plain_recovery_copy(new.clone());
                        paint.app.recover(&document::Recovery {
                            name: "Recovered".into(),
                            path: None,
                            bytes: copy.encode().unwrap(),
                        });
                    }
                }
                assert!(paint.app.image == new);
                let before = paint.app.image.clone();
                let status = paint.app.status.text().to_owned();
                let opened = paint.app.document.path().map(std::path::Path::to_path_buf);
                let result = if files {
                    Received::new(
                        seeddesk_app_ui::file_exchange::URI_LIST,
                        b"file:///a/stale/picture.png\r\n".to_vec(),
                    )
                } else {
                    Received::new(
                        PICTURE,
                        formats::encode(&image::Image::new(2, 3, 0xffff_0000).unwrap()).unwrap(),
                    )
                };
                window.with(move |paint, desk| {
                    paint.receive_paste(desk.clipboard(), Ok(result));
                    desk.redraw(paint.window);
                });
                assert!(window.app().app.image == before);
                assert_eq!(window.app().app.status.text(), status);
                assert_eq!(window.app().app.document.path(), opened.as_deref());
                assert!(window.app().app.floating.is_none());
            }
        }
    }
    #[test]
    fn a_current_png_replaces_blank_pixels_floats_over_a_saved_picture_and_survives_save_as() {
        use seeddesk_app_services::file_question;
        use seeddesk_app_storage::test_support::Directory;
        for saved in [false, true] {
            let directory = Directory::new(if saved { "paste-saved" } else { "paste-blank" });
            let path = directory.path.join("saved.png");
            let renamed = directory.path.join("renamed.png");
            let mut window = window();
            let paint = window.app_mut();
            if saved {
                paint.app.document.opened(&path);
            }
            let context = paint.app.paste_context();
            paint
                .pending_paste
                .request_with((context, Taking::Picture), || true);
            if saved {
                paint.app.drive_saves_for_test();
                let chosen = renamed.clone();
                let _files = file_question::stand_in::answering(move |_| Some(chose_file(&chosen)));
                paint.app.run(app::Command::SaveAs);
                paint.app.tick(0);
                assert_eq!(paint.app.document.path(), Some(renamed.as_path()));
                assert_eq!(paint.app.paste_context(), context);
            }
            let before = window.app().app.image.clone();
            let pasted = image::Image::new(2, 3, 0xffff_0000).unwrap();
            let bytes = formats::encode(&pasted).unwrap();
            window.with(move |paint, desk| {
                paint.receive_paste(desk.clipboard(), Ok(Received::new(PICTURE, bytes)));
                desk.redraw(paint.window);
            });
            if saved {
                assert!(window.app().app.image == before);
                assert!(window.app().app.floating.as_ref().unwrap().image == pasted);
            } else {
                assert!(window.app().app.image == pasted);
                assert!(window.app().app.floating.is_none());
            }
        }
    }

    /// The shell paints and describes the toolbar; Paint only marks the button
    /// whose work is under way, over it.
    #[test]
    fn the_toolbar_is_the_shells_and_a_waiting_open_still_shows_on_its_button() {
        let mut window = window();
        let layout = window.app.layout();
        let button = |command| {
            let area = layout.commands.iter().find(|(shown, _)| *shown == command);
            area.unwrap().1
        };
        let (open, resize) = (button(app::Command::Open), button(app::Command::Resize));
        let badge = Rect::new(open.right() - 13, open.bottom() - 13, 10, 10);
        let idle = window.frame();
        let described = window
            .inspect(resize.middle().0, resize.middle().1)
            .unwrap()
            .to_string();
        assert_eq!(described.matches("\"role\":\"toolbar\"").count(), 1);
        assert!(described.contains("Resize"), "{described}");

        let _reads = window.app_mut().app.withhold_reads_for_test();
        window.with(|paint, desk| {
            paint.app.open_path(std::path::Path::new("waiting.png"));
            desk.redraw(paint.window);
        });
        assert!(window.app.opening());
        let busy = window.frame();
        let differs = |area: Rect| {
            (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .any(|(x, y)| idle.at(x, y) != busy.at(x, y))
        };
        assert!(differs(badge), "the sign that it is opening shows");
        assert!(!differs(resize), "no other button changed");
        // Behind a modal the shell withholds the toolbar, and it stays in view.
        window.with(|paint, desk| {
            paint.app.run(app::Command::Resize);
            desk.redraw(paint.window);
        });
        let behind = window.frame();
        assert!(behind.colours(resize.inset(4)).len() > 1);
    }

    #[test]
    fn the_hue_answers_a_screen_reader_in_every_language() {
        use seeddesk_app_services::regional::{self, Language, Preferences};
        use seeddesk_app_window::accessibility::{Action, Target};
        for language in [Language::English, Language::German] {
            let preferences = Preferences {
                language,
                ..Preferences::default()
            };
            regional::with_preferences(&preferences, || {
                let mut window = window();
                let layout = window.app.layout();
                window.click_in(layout.primary);
                let places = layout.picker(app::Choosing::First).unwrap();
                let target = |window: &TestWindow<Paint>, area: Rect| {
                    let (x, y) = area.middle();
                    let answer = inspect::payload(&window.app, &window.text, x, y).unwrap();
                    let node = serde_json::to_value(answer.nodes.last().unwrap()).unwrap();
                    Target {
                        window: 0,
                        control_id: None,
                        role: node["role"].as_str().unwrap().into(),
                        label: node["label"].as_str().unwrap().into(),
                        region: serde_json::from_value(node["region"].clone()).unwrap(),
                        sources: Vec::new(),
                    }
                };
                let strip = target(&window, places.strip);
                let square = target(&window, places.square);
                window.with(|paint, desk| {
                    let id = paint.window;
                    let value = Action::Value(200.0);
                    let set = |paint: &mut Paint, desk: &mut _, target| {
                        paint.accessibility_action(desk, id, target, &value)
                    };
                    assert_eq!(set(paint, desk, &square), Some(false));
                    assert_eq!(set(paint, desk, &strip), Some(true), "{}", strip.label);
                    let hue = paint.app.picking().unwrap().picker.hue();
                    assert!((hue - 200.0).abs() < 0.01, "{hue}");
                });
            });
        }
    }

    /// The question is drawn over the window, described whole, answered with
    /// the pointer, and keeps every other command from running meanwhile.
    #[test]
    fn the_changed_file_question_stands_over_the_whole_window() {
        use seeddesk_app_storage::test_support::Directory;
        let directory = Directory::new("paint-question-window");
        let path = directory.path.join("holiday.png");
        let write = |colour| {
            let picture = image::Image::new(60, 40, colour).unwrap();
            seeddesk_atomic_file::write(&path, formats::encode(&picture).unwrap()).unwrap();
        };
        write(0xffff_0000);
        let mut window = window();
        window.app_mut().app.drive_saves_for_test();
        window.app_mut().app.open_path(&path);
        let at = window.app.placement().window_point(20.5, 20.5);
        window.click(at.0, at.1);
        write(0xff00_00ff);
        let before = window.frame();
        window.chord(
            seeddesk_app_window::shell::test::CTRL,
            shell::Keysym::new(u32::from('s')),
        );
        assert!(window.app.standing());
        let shown = window.frame();
        assert_ne!(shown.at(3, 755), before.at(3, 755), "the window is dimmed");
        let described = window.inspect(550.0, 380.0).unwrap().to_string();
        assert!(described.contains("Another program changed this file"));
        let inventory = crate::inspect::inventory(&window.app, &window.text, 256);
        for label in ["Cancel", "Save as…", "Replace"] {
            assert!(inventory.nodes.iter().any(|node| node.label == label));
        }
        let commands = Application::commands(window.app(), window.window());
        let enabled = commands.commands.iter().filter(|entry| entry.enabled);
        assert_eq!(enabled.count(), 3, "only its answers run");
        window.press_key(seeddesk_app_widgets::keys::Key::Escape);
        assert!(!window.app.standing() && window.app.document.unsaved());
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");
