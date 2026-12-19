//! Math, analysis, plotting, and UI state live in compositor-free modules.
//! When a GPU is available, gpu and shader render the plane beneath the CPU-painted UI overlay
//! using seeddesk_app_window::shell.

#![forbid(unsafe_code)]

mod analysis;
mod app;
mod bessel;
mod camera;
mod commands;
mod complex;
mod complex_range;
mod copying;
mod derive;
mod eval;
mod exact;
mod expr;
mod field;
mod fitting;
mod flow;
mod format;
mod gpu;
mod inspect;
mod keypad;
mod layout;
mod locale;
#[cfg(test)]
mod locale_tests;
mod orbit;
mod paint;
#[cfg(test)]
mod performance;
mod plot;
mod preparation;
mod quadrature;
mod queries;
mod realness;
mod recovery;
mod scrub;
mod session;
mod shader;
mod simplify;
mod solid;
mod solve;
mod space;
mod tape;
#[cfg(test)]
mod test_support;
mod theme;
mod time_slider;
mod whole;
mod work;
mod zeros;
mod zeta;

use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::{canvas, geom, text};

use std::time::{Duration, Instant};

use seeddesk_app_gpu::layer::{Area, Image};
use seeddesk_app_gpu::{FrameError, Presenter, SharedMemory, WINDOW_CLOSED};
use seeddesk_app_ui::clipboard::CopyIntent;
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_ui::native::WindowLease;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, Frame, Pinch, PointerEvent, PointerEventKind, Target,
    WindowId, BTN_LEFT, BTN_RIGHT,
};
use seeddesk_ui::TextFieldModifiers;

use crate::app::{App, Key};

/// The window label, which matches the catalog title.
const TITLE: &str = "Calculator";

fn main() {
    let _ = shell::Arguments::new("calculator").start();
    shell::finish("calculator", run());
}

/// How long the process waits, once its window has gone, for the graphics
/// card's worker to put the card down ([`preparation::Gone`]).
const CARD_PUT_DOWN: Duration = Duration::from_secs(3);

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let gone: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<preparation::Gone>>>> =
        std::sync::Arc::default();
    let ran = window_loop(&gone);
    // The window is gone, so nobody waits for this but the process.
    let card = gone
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(card) = card {
        if !card.wait(CARD_PUT_DOWN) {
            eprintln!("calculator: the graphics card was still being put down as Calculator ended");
        }
    }
    ran
}

fn window_loop(
    gone: &std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<preparation::Gone>>>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let gone = std::sync::Arc::clone(gone);
    // Uses .presented() so the GPU can present plane plots directly, falling back to CPU painting
    // when unavailable or not ready.
    let window = shell::Window::new(
        crate::locale::text(TITLE),
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
    )
    .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT)
    .presented();
    // Event-driven loop: never wakes on an idle timer; only redraws on input, async work
    // completion, or active plot refinement/playback.
    shell::run(seeddesk_app_ui::this_application!(), window, |desk, _| {
        let text = text::Text::new()?;
        let (bell, rung) = shell::calloop::ping::make_ping()?;
        desk.handle()
            .insert_source(rung, |(), (), _| {})
            .map_err(|error| error.error)?;
        let card = {
            let bell = bell.clone();
            preparation::Card::new(move || bell.ping())
        };
        *gone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(card.gone());
        let recovery = {
            let bell = bell.clone();
            session::Recovery::of_app(move || bell.ping())
        };
        let copier = {
            let bell = bell.clone();
            copying::Copier::new(move || bell.ping())
        };
        let mut app = App::with_wake(text, Some(bell));
        if let Some(memory) = split_pane::Memory::of_session("seeddesk-calculator") {
            app.keypad_split = app.keypad_split.clone().remembered_in(&memory);
        }
        Ok(Calculator {
            app,
            card,
            interface: Vec::new(),
            interface_over_card: false,
            refining: false,
            recovery,
            copier,
        })
    })
}

struct Calculator {
    app: App,
    /// Lazily initialized off-thread on the first plane plot; non-plotting sessions never open the
    /// GPU, and the UI thread never blocks on init.
    card: preparation::Card<gpu::Renderer>,
    /// The window as the processor paints it over the card's picture, kept
    /// between frames.
    interface: Vec<u8>,
    /// Whether [`Calculator::interface`] was painted with the plot left to
    /// the card, as the last frame laid it over the card's picture.
    interface_over_card: bool,
    /// Whether the card's picture had more to be worked out after the last
    /// frame: the next one goes on with it though nothing else changed.
    refining: bool,
    recovery: session::Recovery,
    copier: copying::Copier,
}

/// The commands of a standing question, after every command of the window's
/// own.
const QUESTION_COMMANDS: u32 = 0x5100;

impl Calculator {
    fn copy(&mut self, desk: &mut Desk<Self>, copy: app::Copy) {
        match copy {
            app::Copy::Text(text) => {
                self.copier.forget();
                desk.clipboard().copy(text);
            }
            app::Copy::List(values) => {
                let Some(intent) = desk.clipboard().intend_copy() else {
                    return;
                };
                if let Some(written) = self.copier.begin(intent, values) {
                    Self::offer(desk, written);
                }
            }
        }
    }

    /// Offer a list written out for the copy that asked for it, unless
    /// something copied since took its place.
    fn offer(desk: &mut Desk<Self>, (intent, written): (CopyIntent, copying::Written)) {
        if let Ok(written) = written {
            desk.clipboard().offer_prepared(intent, written);
        }
    }

    fn answered(&mut self, desk: &mut Desk<Self>, answer: app::Answered) {
        self.recovery.answered(&mut self.app, desk, answer);
        desk.redraw_all();
    }

    fn changed(&mut self) -> bool {
        // An edit withdraws what the card was asked for at once, rather
        // than at the next frame.
        self.card.withdraw_unless(preparation::wanted(&self.app));
        std::mem::take(&mut self.app.dirty)
    }

    /// Returns Ok(Some(true)) if presented, Ok(Some(false)) if backpressured waiting on compositor
    /// shm buffers,
    /// or Ok(None) if the GPU is not ready (caller falls back to CPU).
    fn present_on_the_card(
        &mut self,
        target: &mut Target<'_, Self>,
    ) -> Result<Option<bool>, FrameError> {
        let deadline = Instant::now() + paint::REFINING;
        let scale = target.scale();
        let (width, height) = target.pixels();
        // Asked every frame, so what it answers is what changed since the
        // last one, however that one was drawn.
        let changed = target.take_changed();
        let Self {
            app,
            card,
            interface,
            interface_over_card,
            refining,
            ..
        } = self;
        let wake = card.wake();
        card.ask(preparation::wanted(app), &app.programs, || {
            // A test window has no surface, and so no card to draw on.
            target.native_lease().map(|lease| setup(lease, wake))
        });
        // In footage-recording mode (virtual clock paused), blocks for GPU pipeline setup so the
        // first frame renders on the GPU.
        if seeddesk_app_window::footage::wall().is_some() {
            card.await_answer();
        }
        let Some(mut renderer) = card.borrow(app.analysis_revision) else {
            return Ok(None);
        };
        let now = target.desk().now();
        let refresh = target.refresh();
        let on_card = renderer.plan(app, scale);
        app.backdrop.draw_on_card(on_card);
        paint::prepare_plot(app, scale, Some(deadline));
        let on_card = on_card && app.backdrop.on_card();
        if !on_card {
            renderer.defer_picture();
        }
        let magnitude = app.backdrop.magnitude();
        if renderer.works_out_whole() {
            // Footage-recording path: completes the full plot synchronously per frame instead of
            // progressive refinement.
            let mut answer = Ok(());
            let mut refining = false;
            let painted = target.paint_if(|frame| {
                let mut drawn = false;
                if on_card {
                    let stride = frame.width() as usize * 4;
                    let shared_memory = SharedMemory::new(frame.pixels(), stride);
                    match renderer.present_whole((width, height), magnitude, shared_memory) {
                        Ok(whole) => drawn = whole,
                        Err(trouble) => {
                            answer = Err(trouble);
                            return false;
                        }
                    }
                }
                if !drawn {
                    app.backdrop.draw_on_card(false);
                }
                refining = paint::frame(&mut frame.whole_canvas(), app, Some(deadline));
                true
            });
            app.dirty = refining;
            return answer.map(|()| Some(painted));
        }
        if renderer.needs_shared_memory() {
            renderer.pace(refresh, now, false);
            // Shm readback path: presenter worker finishes GPU frames asynchronously so UI never
            // blocks,
            // compositing controls over the latest ready GPU frame (or CPU-drawn plot until one is
            // ready).
            let shown = if on_card {
                renderer.bridge((width, height), magnitude)?
            } else {
                None
            };
            if shown.is_none() {
                app.backdrop.draw_on_card(false);
            }
            let mut answer = Ok(());
            let mut refining = false;
            let painted = target.paint_if(|frame| {
                if let Some(ready) = shown {
                    let stride = frame.width() as usize * 4;
                    // A picture that cannot be copied is not handed over at
                    // all rather than showing whatever that memory held.
                    if let Err(trouble) = ready.copy_to(SharedMemory::new(frame.pixels(), stride)) {
                        answer = Err(trouble);
                        return false;
                    }
                }
                refining = paint::frame(&mut frame.whole_canvas(), app, Some(deadline));
                true
            });
            app.dirty = refining;
            return answer.map(|()| Some(painted));
        }
        let wanted = width as usize * height as usize * 4;
        // Fast-path: when UI is unchanged and GPU holds the matching interface texture, skip CPU
        // repainting and re-uploading
        // (most of the frame cost at large sizes) and only advance the GPU plot.
        let steady = changed == Damage::Nothing
            && interface.len() == wanted
            && *interface_over_card == on_card
            && !seeddesk_ui::appearance::settling()
            && renderer.holds_interface(width, height);
        // Frames that only go on with the picture say, by how they keep up
        // with the display, how much of each refresh the picture may take.
        renderer.pace(refresh, now, steady);
        if steady {
            target.request_frame();
            *refining = renderer.present((width, height), magnitude, None, None)?;
            return Ok(Some(true));
        }
        *interface_over_card = on_card;
        if interface.len() != wanted {
            *interface = vec![0; wanted];
        }
        let stage = app.layout().stage;
        let mut canvas = canvas::Canvas::new(interface, width as i32, height as i32, scale);
        if on_card {
            // Transparent, so the card's picture shows through.
            canvas.fill(stage, 0);
        }
        let painting = paint::frame(&mut canvas, app, Some(deadline));
        if seeddesk_ui::appearance::settling() {
            // The shell dims what it is handed while an appearance change
            // settles, but it is not handed this frame.
            if on_card {
                gpu::wash_settling(
                    interface,
                    width as usize * 4,
                    gpu::device_area(stage, scale),
                );
            }
            seeddesk_ui::appearance::dim_settling_pixels(interface);
        }
        // Vulkan's Wayland present commits the surface itself, so the frame
        // callback that paces the next frame, and the scale this one is drawn
        // at, have to be asked for first.
        target.request_frame();
        let image = Image {
            bytes: interface.as_slice(),
            stride: width * 4,
            width,
            height,
        };
        let working = renderer.present(
            (width, height),
            magnitude,
            Some((image, Area::whole(width, height))),
            None,
        )?;
        app.dirty = painting;
        *refining = working;
        Ok(Some(true))
    }
}

/// Runs on the GPU worker (never the UI thread).
/// WindowLease keeps the native surface alive until the worker drops the card and notifies it when
/// the window closes.
fn setup(lease: WindowLease, wake: preparation::Wake) -> preparation::Setup<gpu::Renderer> {
    Box::new(
        move || match Presenter::for_leased_window(lease, gpu::options()) {
            Ok(presenter) => {
                let mut renderer = gpu::Renderer::around(presenter);
                // A frame read back through shared memory is finished by the
                // presenter's own worker, which wakes the window when it is.
                renderer.wake_with(move || wake());
                eprintln!(
                    "calculator: pictures of the plane are drawn by {}",
                    renderer.description()
                );
                Some(renderer)
            }
            Err(trouble) => {
                eprintln!(
                    "calculator: pictures of the plane are drawn by the processor: {trouble}"
                );
                None
            }
        },
    )
}

/// Read zoom shortcuts from keysym because xkb_state_key_get_utf8 returns nothing for Control+0.
fn key_of(keysym: u32, utf8: Option<&str>, modifiers: TextFieldModifiers) -> Option<Key> {
    let press = seeddesk_app_widgets::keys::KeyPress::read(keysym, utf8, modifiers);
    crate::commands::definitions()
        .matching(&press, keysym)
        .map(|c| c.action)
}

impl Application for Calculator {
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: WindowId) -> &mut App {
        &mut self.app
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        self.refining = false;
        self.app.backdrop.draw_on_card(false);
        let deadline = Instant::now() + paint::REFINING;
        self.app.dirty = paint::frame(&mut frame.canvas(), &self.app, Some(deadline));
    }

    fn present(&mut self, window: WindowId, target: &mut Target<'_, Self>) {
        match self.present_on_the_card(target) {
            Ok(Some(true)) => return,
            // No frame of shared memory is free yet; the window stays due and
            // draws once one comes back.
            Ok(Some(false)) => return,
            Ok(None) => {}
            Err(FrameError::Retry) => {
                target.retry();
                return;
            }
            Err(FrameError::Fatal(trouble)) if trouble == WINDOW_CLOSED => {
                self.card.give_up();
                return;
            }
            Err(FrameError::Fatal(trouble)) => {
                eprintln!(
                    "calculator: the graphics card stopped, so the processor draws every picture: {trouble}"
                );
                self.card.give_up();
                self.app.backdrop.draw_on_card(false);
                // Direct presentation failed without committing after requesting a frame callback;
                // target.retry() defers CPU fallback until the compositor answers it.
                target.retry();
                return;
            }
        }
        target.paint(|frame| self.paint(window, frame));
    }

    /// Closing waits, without holding the window up, for the copy of what it
    /// holds to be written; it does not happen when that copy cannot be.
    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.recovery.close_requested(&mut self.app, desk, window);
        desk.redraw(window);
    }

    /// Shared field-input edits (typing, paste, undo) bypass the window's key and pointer handlers,
    /// so pending GPU work must be withdrawn here immediately.
    fn field_changed(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.card.withdraw_unless(preparation::wanted(&self.app));
    }

    fn window_closed(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.card.close();
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        self.recovery.session_ending(&self.app);
        self.card.close();
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.set_scale(scale);
    }

    fn commands(&self, _: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        if let Some(standing) = &self.app.standing {
            return standing
                .commands()
                .map(|index| QUESTION_COMMANDS + index as u32);
        }
        seeddesk_app_widgets::commands::divider(crate::commands::table(&self.app), true)
    }
    fn command(&mut self, desk: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        if self.app.standing.is_some() {
            if let Some(index) = action.checked_sub(QUESTION_COMMANDS) {
                if let Some(answer) = self.app.standing_command(index as usize) {
                    self.answered(desk, answer);
                }
            }
            return self.changed();
        }
        if action == crate::commands::COPY_HISTORY_ANSWER {
            let enabled = self.commands(window).get(action).is_some_and(|c| c.enabled);
            if let Some(answer) = self.app.selected_history_answer().filter(|_| enabled) {
                self.copy(desk, answer);
            }
            return false;
        }
        if let Some((line, chosen)) = crate::commands::example(action) {
            // Select-all + Type makes inserting an example a single undoable edit, leaving the
            // editable span selected.
            self.app.line.select_all();
            self.app.act(keypad::Action::Type(line));
            self.app.line.place_caret(chosen.start, false);
            self.app.line.place_caret(chosen.end, true);
            self.app.dirty = true;
            return self.changed();
        }
        if action == seeddesk_app_widgets::commands::DIVIDER_COMMAND {
            if !self.commands(window).get(action).is_some_and(|c| c.enabled) {
                return false;
            }
            return {
                let layout = self.app.layout();
                split_pane::key_in_window(
                    &mut [(&mut self.app.keypad_split, &layout.split)],
                    seeddesk_app_widgets::keys::Key::F8,
                    false,
                )
            };
        }
        self.app.run_table_command(action);
        self.changed()
    }

    fn key_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        if self.app.standing.is_some() {
            if let Some((pressed, _)) = key.pressed() {
                if let Some(answer) = self.app.standing_key(pressed, key.modifiers) {
                    self.answered(desk, answer);
                }
            }
            if self.changed() {
                desk.redraw(window);
            }
            return true;
        }
        let press = key.press();
        if let Some(entry) = self
            .commands(window)
            .matching(&press, key.keysym())
            .filter(|c| c.action == seeddesk_app_widgets::commands::DIVIDER_COMMAND)
        {
            if entry.enabled {
                self.command(desk, window, entry.action);
                desk.redraw(window);
            }
            return true;
        }
        if self.app.history_focus
            && press.modifiers.control
            && !press.modifiers.alt
            && !press.modifiers.logo
            && press.letter == Some('c')
        {
            if let Some(answer) = self.app.selected_history_answer() {
                self.copy(desk, answer);
            }
            return true;
        }
        // Ctrl+C with nothing selected on the line copies the answer, and a
        // list answer is written out away from this thread.
        if !self.app.history_focus
            && press.modifiers.control
            && !press.modifiers.alt
            && !press.modifiers.logo
            && press.letter == Some('c')
        {
            if let Some(list) = self.app.listed_answer_copy() {
                self.copy(desk, list);
                return true;
            }
        }
        // The divider above the keypad takes F8 and, while it has them, the
        // keys it moves by, before the line being typed does.
        let Some((pressed, _)) = key.pressed() else {
            return false;
        };
        let taken = self.app.divider_key(pressed, key.modifiers.control);
        if taken {
            desk.redraw(window);
        }
        if taken {
            return true;
        }
        if self.app.history_key(pressed, key.modifiers.shift) {
            desk.redraw(window);
            return true;
        }
        false
    }

    /// Any field key (including caret moves or selection) cancels a held plot-mark press so
    /// releasing the mouse button won't copy it; pending marks stay queued.
    fn typed_into_field(&mut self, _: &mut Desk<Self>, _: WindowId) {
        if self.app.backdrop.drop_press() {
            self.app.dirty = true;
        }
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        for window in desk.windows().collect::<Vec<_>>() {
            desk.set_title(window, crate::locale::text(TITLE));
        }
        if layout_changed {
            self.app.appearance_changed();
        }
    }

    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &shell::Key<'_>) -> bool {
        // Every held key acts again here, Enter included: Enter only ever
        // enters one more line, so holding it answers no question twice.
        if let Some(key) = key_of(key.keysym(), key.utf8(), key.modifiers) {
            self.app.key(key);
        }
        self.changed()
    }

    fn pointer_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        if self.app.standing.is_some() {
            let at = (
                crate::geom::whole_pixel(event.position.0),
                crate::geom::whole_pixel(event.position.1),
            );
            match &event.kind {
                PointerEventKind::Leave { .. } => self.app.standing_pointer(None),
                PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                    self.app.standing_pointer(Some(at));
                    self.app.standing_press();
                }
                PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                    self.app.standing_pointer(Some(at));
                    if let Some(answer) = self.app.standing_release() {
                        self.answered(desk, answer);
                    }
                }
                _ => self.app.standing_pointer(Some(at)),
            }
            if self.changed() {
                desk.redraw(window);
            }
            return true;
        }
        let pointed = self.app.divider_pointer(event);
        if pointed.redraw {
            desk.redraw(window);
        }
        pointed.taken
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y);
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y);
                self.app.press();
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved(x, y);
                // A click on the answer copies it, under the serial of the
                // press and release the shell handed the clipboard.
                if let Some(answer) = self.app.release() {
                    self.copy(desk, answer);
                }
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                self.app.pointer_moved(x, y);
                self.app.press_box();
            }
            PointerEventKind::Release { button, .. } if *button == BTN_RIGHT => {
                self.app.pointer_moved(x, y);
                self.app.release_box();
            }
            PointerEventKind::Axis { .. } => self.app.wheel(&event.kind, desk.modifiers()),
            // The middle button takes hold of the plane anywhere on the plot.
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {
                self.app.pointer_moved(x, y);
                self.app.plot_pointer(&event.kind, desk.modifiers());
            }
        }
        self.changed()
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        self.app
            .keypad_split
            .cursor()
            .or_else(|| self.app.view.cursor())
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn pinch(&mut self, _: &mut Desk<Self>, _: WindowId, pinch: &Pinch) -> bool {
        self.app.pinch(pinch);
        self.changed()
    }

    fn wait(&self, _now: Instant) -> Option<Duration> {
        // Returns Duration::ZERO while dirty or refining so pending events are handled and the next
        // refinement slice runs immediately; playing flows advance per frame.
        seeddesk_app_widgets::animation::next_frame([
            (self.app.dirty || self.refining).then_some(Duration::ZERO),
            self.app
                .playing
                .map(|_| seeddesk_app_widgets::animation::frame()),
        ])
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        let settled = !self.app.dirty && !self.refining;
        self.app.play(now, settled);
        self.card.withdraw_unless(preparation::wanted(&self.app));
        self.app.receive_work();
        // A picture the card made ready, or found it cannot draw, is drawn
        // afresh either way, as is a frame its presenter finished.
        let finished = self
            .card
            .borrow(self.app.analysis_revision)
            .is_some_and(|mut renderer| renderer.bridge_finished());
        let card = self.card.changed() || finished;
        let kept = self.recovery.poll(&mut self.app, desk);
        if let Some(written) = self.copier.finished() {
            Self::offer(desk, written);
        }
        let refining = std::mem::take(&mut self.refining);
        if self.changed() || card || kept {
            desk.redraw_all();
        } else if refining {
            // Only the card's picture has more to it: the window goes on
            // with it, and is told nothing else changed.
            let windows: Vec<WindowId> = desk.windows().collect();
            for window in windows {
                desk.advance(window);
            }
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::payload(&self.app, x, y)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        inspect::inventory(&self.app, max_nodes)
    }
}

#[cfg(test)]
mod tests {
    use super::{key_of, Key};
    use crate::eval::{Angle, ANSWER_TERMS};
    use crate::test_support::{eval_complex_in, plain_app, test_window, test_window_with};
    use seeddesk_app_widgets::zoom_pan::Command;
    use seeddesk_app_window::shell::{test::TestWindow, Keysym, Window};
    use seeddesk_ui::TextFieldModifiers;

    #[test]
    fn queries_history_keyboard_copy_receives_stored_bytes_before_expression_recall() {
        use seeddesk_app_widgets::keys::Key as HistoryKey;
        use seeddesk_app_window::shell::test::CTRL;
        let mut app = plain_app("");
        for input in ["10", "ANS*2", "7"] {
            crate::app::type_in(&mut app, input);
            app.record();
        }
        let mut window = test_window(app);
        window
            .press_key(HistoryKey::Tab)
            .press_key(HistoryKey::Down);
        window.chord(CTRL, Keysym::c);
        assert_eq!(window.copied_text().as_deref(), Some("2e1"));
        assert_eq!(window.app_mut().app.line.text(), "7");
        window.press_key(HistoryKey::Enter);
        assert_eq!(window.app_mut().app.line.text(), "ANS*2");
        assert_eq!(
            window.app_mut().app.analysis.outcome,
            crate::analysis::Outcome::Value(14.0)
        );
        assert_eq!(window.copied_text().as_deref(), Some("2e1"));
    }

    #[test]
    fn a_picture_still_being_worked_out_moves_on_without_the_window_being_painted_again() {
        use std::time::Duration;
        let mut window = test_window_with(
            plain_app("y = sin(x)"),
            Window::new(
                "Calculator",
                super::theme::INITIAL_WIDTH,
                super::theme::INITIAL_HEIGHT,
            )
            .presented(),
            crate::session::Recovery::none(),
        );
        window.advance(Duration::from_millis(100));
        assert!(!window.is_due(), "the window settled");
        let painted = window.painted();
        window.with(|calculator, desk| {
            calculator.refining = true;
            let now = desk.now();
            super::shell::Application::poll(calculator, desk, now);
        });
        assert_eq!(window.painted(), painted + 1, "the picture is gone on with");
        assert!(
            !window.app().refining,
            "only what the card says asks for more"
        );
        window.advance(Duration::from_millis(100));
        assert_eq!(window.painted(), painted + 1, "and nothing after it");
    }

    #[test]
    fn a_caret_key_while_a_plot_mark_is_pressed_lets_go_of_its_copy() {
        use seeddesk_app_widgets::keys::Key as LineKey;
        let mut window = test_window(plain_app("z^2-0.25"));
        window.turn();
        let mark = |window: &TestWindow<super::Calculator>, at: (f64, f64)| {
            window.app().app.plot_view().to_window(at)
        };
        // Held on the zero at 0.5, the caret moves through the shared field
        // input: the line's text is as it was, yet letting go copies nothing.
        for key in [LineKey::Left, LineKey::Home] {
            let (x, y) = mark(&window, (0.5, 0.0));
            window.move_to(x, y).press(super::BTN_LEFT);
            window.press_key(key);
            window.release(super::BTN_LEFT);
            assert_eq!(window.copied_text(), None, "{key:?}");
            assert_eq!(window.app().app.line.text(), "z^2-0.25");
        }
        // The mark is there to be copied: a click on the other zero does.
        let (x, y) = mark(&window, (-0.5, 0.0));
        window
            .move_to(x, y)
            .press(super::BTN_LEFT)
            .release(super::BTN_LEFT);
        let copied = window.copied_text().expect("a click on a zero copies it");
        let value = eval_complex_in(&copied, Angle::Radians, ANSWER_TERMS);
        assert!(
            (value.re + 0.5).abs() < 1e-12 && value.im == 0.0,
            "{copied}"
        );
        // And once more held, on the zero at 0.5, with the caret moved: the
        // copy of the other is left as it was.
        let (x, y) = mark(&window, (0.5, 0.0));
        window.move_to(x, y).press(super::BTN_LEFT);
        window.press_key(LineKey::Left);
        window.release(super::BTN_LEFT);
        assert_eq!(window.copied_text().as_deref(), Some(copied.as_str()));
    }

    #[test]
    fn answer_click_and_history_keep_every_exact_list_or_complex_component() {
        use crate::complex::Complex;
        use seeddesk_app_widgets::keys::Key as HistoryKey;

        for (input, expected) in [
            (
                "family(n, n, 1, 20)",
                (1..=20)
                    .map(|n| Complex::real(f64::from(n)))
                    .collect::<Vec<_>>(),
            ),
            // Scalar answers use exact::value before rounding once, so this
            // is 0.3 rather than the native two-operation floating sum.
            ("0.1 + 0.2", vec![Complex::real(0.3)]),
            ("0.1 + 0.2 + 0i", vec![Complex::real(0.1 + 0.2)]),
            ("1/3", vec![Complex::real(1.0 / 3.0)]),
            ("1 + 1e-15i", vec![Complex::new(1.0, 1e-15)]),
        ] {
            let app = plain_app(input);
            let numeric_history = app.analysis.history_value();
            let display = app.analysis.history_display().unwrap();
            let mut window = test_window_with(
                app,
                Window::new("Calculator", 800, 620),
                crate::session::Recovery::none(),
            );
            let answer = window.app().app.layout().answer;
            window.click_in(answer);
            let copied = window.copied_text().expect("answer click copies");
            assert!(!copied.contains('\u{2026}'));
            let values: Vec<_> = copied
                .split(", ")
                .map(|member| eval_complex_in(member, Angle::Radians, ANSWER_TERMS))
                .collect();
            assert_eq!(values, expected, "{input}: {copied}");
            window.press_key(HistoryKey::Enter);
            let entry = &window.app().app.history[0];
            assert_eq!(entry.history_value, numeric_history);
            assert_eq!(entry.shown_answer(), display);
            // A list keeps its values and nothing written out: a copy of
            // it writes them out then, exactly as the answer click did.
            let listed = matches!(
                entry.history_value,
                Some(crate::analysis::HistoryValue::List(_))
            );
            assert_eq!(entry.answer.is_empty(), listed, "{input}");
            let retained = window
                .app()
                .app
                .retained_answer(crate::app::HistoryId(0))
                .unwrap();
            assert_eq!(retained.written(), copied);
        }
    }

    #[test]
    fn the_window_answers_enter_escape_and_the_zoom_keys() {
        let plain = TextFieldModifiers::default();
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        // What libxkbcommon answers for Control and 0 is nothing at all; the
        // keysym still says which key it was.
        for (sym, text, mods, expected) in [
            (Keysym::Return, Some("\r"), plain, Some(Key::Enter)),
            (Keysym::KP_Enter, Some("\r"), plain, Some(Key::Enter)),
            (Keysym::Escape, Some("\u{1b}"), plain, Some(Key::Escape)),
            (
                Keysym::_0,
                None,
                control,
                Some(Key::View(Command::ActualSize)),
            ),
            (Keysym::_9, None, control, Some(Key::View(Command::Fit))),
            (
                Keysym::plus,
                None,
                control,
                Some(Key::View(Command::ZoomIn)),
            ),
            (
                Keysym::minus,
                None,
                control,
                Some(Key::View(Command::ZoomOut)),
            ),
            // A nought without Control is typed, not a shortcut.
            (Keysym::_0, Some("0"), plain, None),
            (
                Keysym::Up,
                None,
                plain,
                Some(Key::History(seeddesk_app_widgets::keys::Key::Up)),
            ),
            (Keysym::a, Some("a"), plain, None),
        ] {
            assert_eq!(key_of(sym.raw(), text, mods), expected, "{sym:?}");
        }
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");
