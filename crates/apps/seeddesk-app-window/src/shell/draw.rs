//! How a window's frame reaches the compositor.
//!
//! Each frame is painted into shared memory of its own. The compositor may
//! still be reading the previous one, and a buffer that is let go while it is
//! being read outlives the frame and frees its slot back to the pool on
//! release — so a window being clicked while it is resized never paints over
//! the frame on the screen and never waits for it either. What it does wait
//! for is a frame to come back: how many it may hold is bounded
//! ([`crate::frames::LIMIT`]), so a frame there is no memory free for is
//! drawn when there is, rather than being one more screenful held.
//!
//! A test window's frame goes nowhere but into memory of its own: the one
//! frame it keeps is painted over in place with exactly what changed since
//! it was last painted, and handed to [`crate::frame_png::keep`].

use seeddesk_app_ui::stall::{FrameGuard, FrameSite, FrameStage, FrameStageGuard};
use seeddesk_ui::appearance;
use smithay_client_toolkit::compositor::FrameCallbackData;
use smithay_client_toolkit::reexports::client::protocol::wl_shm;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::client::Connection;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::{Buffer, Slot, SlotPool};
use smithay_client_toolkit::shm::Shm;
use std::time::Instant;

use super::{Application, Desk, FrameLayout, Shell, Shown, WindowState};
use crate::canvas::Canvas;
use crate::frames::{Damage, Frames, Painting};
use crate::geom::Rect;
use crate::shown_text::InputFrame;

pub struct Frame<'a> {
    pixels: &'a mut [u8],
    width: i32,
    height: i32,
    scale: i32,
    repaint: Damage,
    timing: Option<&'a FrameGuard>,
}

impl<'a> Frame<'a> {
    pub(super) fn new(
        pixels: &'a mut [u8],
        (width, height): (i32, i32),
        scale: i32,
        repaint: Damage,
        timing: Option<&'a FrameGuard>,
    ) -> Self {
        Self {
            pixels,
            width,
            height,
            scale: scale.max(1),
            repaint,
            timing,
        }
    }

    pub fn canvas(&mut self) -> Canvas<'_> {
        match self.repaint {
            Damage::Area(area) => {
                Canvas::damaged(self.pixels, self.width, self.height, self.scale, area)
            }
            Damage::Nothing | Damage::Everything => {
                Canvas::new(self.pixels, self.width, self.height, self.scale)
            }
        }
    }

    pub fn whole_canvas(&mut self) -> Canvas<'_> {
        Canvas::new(self.pixels, self.width, self.height, self.scale)
    }

    /// The frame's bytes, four to a pixel, row after row.
    pub fn pixels(&mut self) -> &mut [u8] {
        self.pixels
    }

    #[must_use]
    pub const fn width(&self) -> i32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> i32 {
        self.height
    }

    #[must_use]
    pub const fn scale(&self) -> i32 {
        self.scale
    }

    #[must_use]
    pub const fn logical(&self) -> (i32, i32) {
        (self.width / self.scale, self.height / self.scale)
    }

    /// What has to be painted, in logical pixels.
    #[must_use]
    pub const fn repaint(&self) -> Damage {
        self.repaint
    }

    #[must_use]
    pub const fn is_whole(&self) -> bool {
        !matches!(self.repaint, Damage::Area(_))
    }

    /// Time one stage of this frame for its stall record, when the shell is
    /// not already timing one around the painter.
    #[must_use]
    pub fn stage(&self, stage: FrameStage) -> Option<FrameStageGuard<'a>> {
        self.timing.map(|timing| timing.stage(stage))
    }
}

enum Unready {
    /// Every frame it may hold is still with the compositor; it stays due
    /// and draws once one comes back.
    Held,
    /// Allocation or geometry failed; keep damage and retry later.
    Refused,
    Lost,
}

fn next_frame<'a>(
    pool: &'a mut Option<SlotPool>,
    frames: &mut Frames<Slot>,
    (width, height): (i32, i32),
    shm: &Shm,
    name: &str,
    format: wl_shm::Format,
) -> Result<(Painting, Buffer, &'a mut [u8]), Unready> {
    let layout = FrameLayout::new((width, height)).ok_or(Unready::Refused)?;
    if pool.is_none() {
        let bytes = layout.bytes;
        match SlotPool::new(bytes.max(4), shm) {
            Ok(made) => *pool = Some(made),
            Err(error) => {
                eprintln!("{name}: cannot make shared memory for this window: {error}");
                return Err(Unready::Refused);
            }
        }
    }
    let Some(pool) = pool.as_mut() else {
        return Err(Unready::Refused);
    };
    let mut refused = None;
    let painting = frames.next(width, height, |bytes| match pool.new_slot(bytes) {
        Ok(slot) => Some(slot),
        Err(error) => {
            refused = Some(error);
            None
        }
    });
    if let Some(error) = refused {
        eprintln!("{name}: cannot allocate a {width}x{height} frame: {error}");
        return Err(Unready::Refused);
    }
    let painting = painting.ok_or(Unready::Held)?;
    let slot = frames.slot(painting.index()).ok_or(Unready::Held)?;
    match pool.create_buffer_in(slot, width, height, layout.stride, format) {
        Ok(buffer) => Ok((painting, buffer, pool.raw_data_mut(slot))),
        Err(error) => {
            eprintln!("{name}: cannot allocate a {width}x{height} frame: {error}");
            Err(Unready::Refused)
        }
    }
}

pub(super) fn paint<A: Application>(shell: &mut Shell<A>, index: usize) {
    let Shell { app, desk } = shell;
    let now = desk.now();
    let state = &mut desk.windows[index];
    // Include the shared menus and text selection in the same appearance
    // as the decision. A change of scope needs a complete replacement.
    let _trusted = state
        .requested_card
        .is_some()
        .then(appearance::TrustedSurface::enter);
    let card_changed = state.requested_card != state.submitted_card;
    // A frame drawn while an appearance change settles is dimmed whole, and
    // so is the first one after, which takes the dimming away again.
    let settling = state.dims && appearance::settling();
    if settling || state.dimmed || card_changed {
        state.changed(Damage::Everything);
    }
    if matches!(state.shown, Shown::Kept(_) | Shown::X11(_)) {
        let timing = match &state.shown {
            Shown::X11(surface) => Some(surface.monitor.frame(
                FrameSite::WindowFrame,
                state.size.0,
                state.size.1,
                state.scale,
            )),
            _ => None,
        };
        if paint_kept(app, state, settling, timing.as_ref(), now) {
            finish_x11(state, now, true);
        }
        return;
    }
    let Some(wire) = desk.wire.as_deref() else {
        return;
    };
    let name = desk.component.id();
    let state = &mut desk.windows[index];
    let window = state.id;
    let logical = Rect::new(0, 0, state.size.0, state.size.1);
    let (size, scale) = (state.size, state.scale);
    let pixels_wide = state.pixels();
    let Shown::Surface(on_screen) = &mut state.shown else {
        return;
    };
    let surface = on_screen.surface().clone();
    // While a text selection's press is held the window holds still on the
    // frame it showed when the press began.
    if state
        .text
        .hold
        .as_ref()
        .is_some_and(|hold| hold.snapshot.is_none() && !hold.given_up)
    {
        let snapshot = on_screen.frames.newest().and_then(|index| {
            let slot = on_screen.frames.slot(index)?;
            Some(on_screen.pool.as_mut()?.raw_data_mut(slot).to_vec())
        });
        if let Some(hold) = state.text.hold.as_mut() {
            hold.given_up = snapshot.is_none();
            hold.snapshot = snapshot;
        }
    }
    let held = held_overlay(&mut state.text);
    if held.as_ref().is_some_and(Option::is_none) {
        state.due.settle_frame();
        return;
    }
    // Which shared memory this frame goes in is settled before the frame is
    // timed: making one happens a few times per window size rather than per
    // frame, and a frame this window is not drawing yet is not a frame that
    // missed a deadline.
    let (painting, buffer, pixels) = match next_frame(
        &mut on_screen.pool,
        &mut on_screen.frames,
        pixels_wide,
        &wire.shm,
        name,
        wl_shm::Format::Argb8888,
    ) {
        Ok(frame) => frame,
        Err(Unready::Held) => {
            state.starved = true;
            return;
        }
        Err(Unready::Refused) => {
            state.drawing_refused(now);
            return;
        }
        Err(Unready::Lost) => {
            // For good, and seen at once by every lease of the window.
            on_screen.window.begin_close();
            state.closing = true;
            return;
        }
    };
    state.starved = false;
    state.refused = None;
    let overlay = held.flatten();
    let held = overlay.as_ref().is_some_and(|overlay| {
        lay_held(
            &mut state.text,
            pixels,
            pixels_wide,
            scale,
            overlay,
            state.submitted_card.is_some(),
        )
    });
    let Some(area) = (if held {
        Some(logical)
    } else {
        painting.repaint().box_in(logical)
    }) else {
        on_screen.frames.painted(painting);
        state.due.settle_frame();
        return;
    };
    let repaint = if area == logical {
        Damage::Everything
    } else {
        Damage::Area(area)
    };
    let timing = on_screen
        .monitor
        .frame(FrameSite::WindowFrame, size.0, size.1, scale);
    let highlights = state.text.highlights();
    let input = InputFrame::enter();
    timing.measure(FrameStage::Raster, || {
        if !held {
            let mut frame = Frame::new(&mut *pixels, pixels_wide, scale, repaint, None);
            let ((), drawn) =
                crate::shown_text::recording(highlights, (scale, pixels_wide), || {
                    crate::motion::painting(window, || {
                        app.paint(window, &mut frame);
                        let table = crate::commands::for_window(app, window);
                        if let Some(area) = app.command_toolbar(window) {
                            state
                                .commands
                                .paint_toolbar(&mut frame.canvas(), &table, area, None);
                        }
                        app.paint_foreground(window, &mut frame);
                        state.commands.paint(&mut frame.canvas(), logical, &table);
                        state
                            .text
                            .paint_menu(&mut frame.canvas(), state.commands.text());
                    });
                });
            state.text.painted(repaint, scale, drawn);
        }
        if settling {
            appearance::dim_settling_pixels(pixels);
        }
    });
    on_screen.frames.painted(painting);

    let _stage = timing.stage(FrameStage::Submit);
    state.dimmed = settling;
    on_screen.announce_scale(scale);
    surface.damage_buffer(
        area.x * scale,
        area.y * scale,
        area.width * scale,
        area.height * scale,
    );
    if state.paced {
        surface.frame(&wire.queue, FrameCallbackData(surface.clone()));
        state.frame_pending = true;
    }
    if let Err(error) = buffer.attach_to(&surface) {
        eprintln!("{name}: cannot attach the finished frame: {error}");
        unready(state, Unready::Lost, now);
        return;
    }
    on_screen.buffer_scale.attached();
    let sensitive =
        input.sensitive() || (state.sensitive_input && (held || repaint != Damage::Everything));
    set_sensitive_input(on_screen, &mut state.sensitive_input, sensitive);
    if !held && repaint == Damage::Everything && card_changed {
        let shown = state.requested_card.is_some();
        if shown != state.submitted_card.is_some() {
            if let Some(manager) = &wire.host_card {
                let card = on_screen.host_card.get_or_insert_with(|| {
                    manager.get_host_card(&surface, &wire.queue, super::wayland::HostCardData)
                });
                card.set_shown(u32::from(shown));
            }
        }
        state.submitted_card = state.requested_card;
    }
    on_screen.window.commit();
    state.due.settle_frame();
}

/// Change protection with the buffer it describes. A client connected to an
/// older compositor still draws the trusted control.
fn set_sensitive_input(surface: &super::Surface, previous: &mut bool, sensitive: bool) {
    if *previous != sensitive {
        if let Some(notify) = &surface.input_marker {
            notify(sensitive);
        }
        *previous = sensitive;
    }
}

/// Paint a test window's one kept frame over with what changed since it
/// was last painted, and keep it as a picture when pictures were asked for.
fn paint_kept<A: Application>(
    app: &mut A,
    state: &mut WindowState,
    settling: bool,
    timing: Option<&FrameGuard>,
    now: Instant,
) -> bool {
    let window = state.id;
    let logical = Rect::new(0, 0, state.size.0, state.size.1);
    let scale = state.scale;
    let (width, height) = state.pixels();
    let native = matches!(state.shown, Shown::X11(_));
    let _raster = timing.map(|timing| timing.stage(FrameStage::Raster));
    if FrameLayout::new((width, height)).is_none() {
        state.drawing_refused(now);
        return false;
    }
    let kept = match &mut state.shown {
        Shown::Kept(kept) => kept,
        Shown::X11(surface) => &mut surface.kept,
        _ => return false,
    };
    #[cfg(any(test, feature = "test-support"))]
    let kept_refuse = kept.refuse_allocations;
    #[cfg(not(any(test, feature = "test-support")))]
    let kept_refuse = false;
    #[cfg(any(test, feature = "test-support"))]
    let attempts = Some(&mut kept.allocation_attempts);
    #[cfg(not(any(test, feature = "test-support")))]
    let attempts = None;
    let frames = &mut kept.frames;
    if state
        .text
        .hold
        .as_ref()
        .is_some_and(|hold| hold.snapshot.is_none() && !hold.given_up)
    {
        let snapshot = frames
            .newest()
            .and_then(|index| frames.slot(index))
            .cloned();
        if let Some(hold) = state.text.hold.as_mut() {
            hold.given_up = snapshot.is_none();
            hold.snapshot = snapshot;
        }
    }
    let held = held_overlay(&mut state.text);
    if held.as_ref().is_some_and(Option::is_none) {
        state.due.settle_frame();
        return true;
    }
    let Some(painting) = frames.next(width, height, |bytes| {
        allocate_kept(kept_refuse, bytes, attempts)
    }) else {
        state.drawing_refused(now);
        return false;
    };
    let overlay = held.flatten();
    let held = match (&overlay, frames.slot_mut(painting.index())) {
        (Some(overlay), Some(pixels)) => lay_held(
            &mut state.text,
            pixels,
            (width, height),
            scale,
            overlay,
            state.submitted_card.is_some(),
        ),
        _ => false,
    };
    let Some(area) = (if held {
        Some(logical)
    } else {
        painting.repaint().box_in(logical)
    }) else {
        frames.painted(painting);
        state.due.settle_frame();
        state.drawing_succeeded();
        return true;
    };
    let repaint = if area == logical {
        Damage::Everything
    } else {
        Damage::Area(area)
    };
    let Some(pixels) = frames.slot_mut(painting.index()) else {
        return false;
    };
    if !held {
        let input = InputFrame::enter();
        let mut frame = Frame::new(pixels, (width, height), scale, repaint, timing);
        let highlights = state.text.highlights();
        let ((), drawn) =
            crate::shown_text::recording(highlights, (scale, (width, height)), || {
                crate::motion::painting(window, || {
                    app.paint(window, &mut frame);
                    let table = crate::commands::for_window(app, window);
                    if let Some(area) = app.command_toolbar(window) {
                        state
                            .commands
                            .paint_toolbar(&mut frame.canvas(), &table, area, None);
                    }
                    app.paint_foreground(window, &mut frame);
                    state.commands.paint(&mut frame.canvas(), logical, &table);
                    state
                        .text
                        .paint_menu(&mut frame.canvas(), state.commands.text());
                });
            });
        state.text.painted(repaint, scale, drawn);
        state.sensitive_input =
            input.sensitive() || (state.sensitive_input && repaint != Damage::Everything);
        if repaint == Damage::Everything {
            state.submitted_card = state.requested_card;
        }
    }
    if settling {
        appearance::dim_settling_pixels(pixels);
    }
    if !native {
        crate::frame_png::keep(pixels, width, height, scale);
    }
    frames.painted(painting);
    #[cfg(any(test, feature = "test-support"))]
    {
        kept.painted += 1;
        kept.repainted = repaint;
    }
    state.dimmed = settling;
    // Nothing shows a test window's frame later than now: a paced window
    // hears it was shown on the next turn ([`super::test::TestWindow`]).
    state.frame_pending = state.paced;
    state.due.settle_frame();
    state.drawing_succeeded();
    true
}

/// Returns `Some(Some(overlay))` to lay over the held selection snapshot, `Some(None)` if the
/// snapshot already shows it, or `None` to paint normally.
fn held_overlay(text: &mut super::text_selection::WindowText) -> Option<Option<Vec<Rect>>> {
    let overlay = text.overlay();
    let hold = text.hold.as_ref()?;
    hold.snapshot.as_ref()?;
    Some((hold.laid != overlay || !hold.painted).then_some(overlay))
}

/// Lay the frame a window holds still on into `pixels`, with `overlay`, the
/// selection, over it. Answers whether it could: a window whose frame has
/// changed size since the press paints itself again instead.
fn lay_held(
    text: &mut super::text_selection::WindowText,
    pixels: &mut [u8],
    (width, height): (i32, i32),
    scale: i32,
    overlay: &[Rect],
    protected: bool,
) -> bool {
    let Some(hold) = text.hold.as_mut() else {
        return false;
    };
    let Some(snapshot) = hold
        .snapshot
        .as_ref()
        .filter(|kept| kept.len() == pixels.len())
    else {
        hold.snapshot = None;
        hold.given_up = true;
        return false;
    };
    pixels.copy_from_slice(snapshot);
    // The snapshot belongs to the submitted page, even if the next page
    // has already asked to release its protection.
    let _appearance = protected.then(appearance::TrustedSurface::enter);
    let mut canvas = Canvas::new(pixels, width, height, scale);
    for area in overlay {
        canvas.fill_device_blended(
            *area,
            crate::theme::field_selection(),
            super::text_selection::HELD_HIGHLIGHT,
        );
    }
    hold.laid = overlay.to_vec();
    hold.painted = true;
    true
}

pub(super) fn present<A: Application>(shell: &mut Shell<A>, index: usize) {
    // The shell must own the buffer and the commit on both edges of a card.
    let state = &shell.desk.windows[index];
    if state.commands.is_visible()
        || state.requested_card.is_some()
        || state.submitted_card.is_some()
    {
        paint(shell, index);
        return;
    }
    let Shell { app, desk } = shell;
    let state = &mut desk.windows[index];
    let window = state.id;
    // A window the app presents itself cannot be held on a kept frame, so
    // while a selection's press is held it presents again only for a
    // selection that changed, and what it wanted to show meanwhile waits
    // for the release.
    let overlay = state.text.hold.as_ref().map(|_| state.text.overlay());
    if let (Some(hold), Some(overlay)) = (state.text.hold.as_mut(), overlay) {
        if hold.laid == overlay {
            state.due.settle_frame();
            return;
        }
        hold.laid = overlay;
        hold.painted = true;
    }
    let monitor = match &state.shown {
        Shown::Surface(surface) => Some(&surface.monitor),
        Shown::X11(surface) => Some(&surface.monitor),
        _ => None,
    };
    let timing = monitor.map(|monitor| {
        monitor.frame(
            FrameSite::WindowFrame,
            state.size.0,
            state.size.1,
            state.scale,
        )
    });
    state.due.settle_frame();
    let now = desk.now();
    desk.windows[index].attempting(now);
    let mut target = Target {
        desk,
        index,
        input: InputFrame::enter(),
        timing: timing.as_ref(),
        requested: false,
        retried: false,
        painted: false,
    };
    // Whatever the app draws with the shared text while it presents — an
    // interface laid over a picture from the card, or a whole frame read
    // back — is shown text like any painted window's.
    let highlights = target.state().text.highlights();
    let size = (target.state().scale, target.state().pixels());
    let ((), drawn, painted_area) =
        crate::shown_text::presenting(highlights, size, || app.present(window, &mut target));
    let Target {
        desk,
        input,
        requested,
        retried,
        painted,
        ..
    } = target;
    if requested && !retried {
        let state = &mut desk.windows[index];
        if input.sensitive() {
            // The field or request_frame already sent the declaration.
            state.sensitive_input = true;
        } else if input.whole_interface() && state.sensitive_input {
            // The presenter commits its own buffer. Only a successful full
            // redraw lets us clear the old flag. A retry keeps the old image.
            state.sensitive_input = false;
            if let Some(on_screen) = state.on_screen() {
                if let Some(notify) = &on_screen.input_marker {
                    notify(false);
                    on_screen.window.commit();
                }
            }
        }
    }
    drop(input);
    // Only what the canvases over the window painted is drawn anew: a window
    // laying a part of its interface over a new picture from the card keeps
    // the rest of what it shows.
    let painted_area = painted_area.filter(|_| painted || (requested && !retried));
    if let Some(area) = painted_area {
        let state = &mut desk.windows[index];
        let scale = state.scale.max(1);
        let logical = Rect::new(
            area.x.div_euclid(scale),
            area.y.div_euclid(scale),
            (area.right() + scale - 1).div_euclid(scale) - area.x.div_euclid(scale),
            (area.bottom() + scale - 1).div_euclid(scale) - area.y.div_euclid(scale),
        );
        let repaint = if logical == Rect::new(0, 0, state.size.0, state.size.1) {
            Damage::Everything
        } else {
            Damage::Area(logical)
        };
        state.text.painted(repaint, scale, drawn);
    }
    let now = desk.now();
    finish_x11(&mut desk.windows[index], now, false);
    if requested && !retried {
        desk.windows[index].drawing_succeeded();
    }
    if requested && !retried {
        // The frame callback asked for went out with a frame the app
        // presented directly, at the scale announced with it.
        if let Some(on_screen) = desk.windows[index].on_screen_mut() {
            on_screen.buffer_scale.attached();
        }
    }
}

/// Presentation target for an app-drawn window: provides the surface/connection for GPU presenters
/// or shared memory via [`Target::paint`]; test windows have no surface and keep painted frames.
pub struct Target<'a, A: Application> {
    desk: &'a mut Desk<A>,
    input: InputFrame,
    /// Safe across present() opening new windows because windows are only removed between loop
    /// turns.
    index: usize,
    timing: Option<&'a FrameGuard>,
    requested: bool,
    retried: bool,
    /// A frame went out through shared memory.
    painted: bool,
}

impl<'a, A: Application> Target<'a, A> {
    fn state(&self) -> &WindowState {
        &self.desk.windows[self.index]
    }

    fn state_mut(&mut self) -> &mut WindowState {
        &mut self.desk.windows[self.index]
    }

    /// The desk, for whatever presenting asks of the window back: closing it
    /// when the card it needs stopped, pacing it once its renderer changed.
    pub fn desk(&mut self) -> &mut Desk<A> {
        self.desk
    }

    #[must_use]
    pub fn connection(&self) -> Option<&Connection> {
        self.desk.connection()
    }

    #[must_use]
    pub fn surface(&self) -> Option<&WlSurface> {
        self.state().surface()
    }

    pub fn native(&self) -> Option<super::WindowTarget> {
        self.desk.target(self.state().id)
    }

    /// Native window lease ([`super::WindowLease`]) held by a worker-thread presenter while
    /// drawing; returns `None` once closing or in a test window.
    #[must_use]
    pub fn native_lease(&self) -> Option<super::WindowLease> {
        self.desk.native_lease(self.state().id)
    }

    /// Damage since the last requested frame (whole window on the first frame); returns
    /// [`crate::frames::Damage::Nothing`] for [`Desk::advance`] frames where the last painted frame
    /// remains valid.
    pub fn take_changed(&mut self) -> crate::frames::Damage {
        self.state_mut().take_presented()
    }

    /// Refresh period of the fastest display the window is on when its mode is known; `None` before
    /// entering a display or in a test window.
    #[must_use]
    pub fn refresh(&self) -> Option<std::time::Duration> {
        self.state().refresh()
    }

    #[must_use]
    pub fn logical(&self) -> (i32, i32) {
        self.state().size
    }

    #[must_use]
    pub fn pixels(&self) -> (u32, u32) {
        let (width, height) = self.state().pixels();
        (
            u32::try_from(width).unwrap_or(1),
            u32::try_from(height).unwrap_or(1),
        )
    }

    #[must_use]
    pub fn scale(&self) -> i32 {
        self.state().scale
    }

    #[must_use]
    pub const fn timing(&self) -> Option<&'a FrameGuard> {
        self.timing
    }

    /// Call before a direct presentation commits to request a frame callback, announce the buffer
    /// scale, and gate the next frame on [`Application::frame_done`].
    pub fn request_frame(&mut self) {
        if !self.requested && !self.state().sensitive_input {
            if let Some(marker) = self
                .state()
                .on_screen()
                .and_then(|s| s.input_marker.clone())
            {
                self.input.before_present(marker);
            }
        }
        let queue = self.desk.queue().cloned();
        let state = self.state_mut();
        let scale = state.scale;
        if let (Some(queue), Some(on_screen)) = (queue, state.on_screen_mut()) {
            on_screen.announce_scale(scale);
            let surface = on_screen.surface().clone();
            surface.frame(&queue, FrameCallbackData(surface.clone()));
        }
        state.frame_pending = true;
        self.requested = true;
    }

    /// Requests and commits a frame callback to retry presentation; before the first image is on an
    /// output a compositor may never answer callbacks, so the shell falls back to a growing timer.
    pub fn retry(&mut self) {
        if self.requested && !self.state().sensitive_input && self.input.sensitive() {
            if let Some(marker) = self
                .state()
                .on_screen()
                .and_then(|s| s.input_marker.as_ref())
            {
                marker(false);
            }
        }
        self.retried = true;
        let queue = self.desk.queue().cloned();
        let now = self.desk.now();
        let state = self.state_mut();
        state.due.retry_frame();
        if !state.imaged && !state.frame_pending && !matches!(state.shown, Shown::X11(_)) {
            state.startup_failed(now);
            if let Some(on_screen) = state.on_screen_mut() {
                on_screen.withdraw_scale();
            }
            return;
        }
        let pending = state.frame_pending;
        state.frame_pending = true;
        let (Some(queue), Some(on_screen)) = (queue, state.on_screen_mut()) else {
            return;
        };
        // Nothing new was attached, so the buffer that stays is read at the
        // scale it was drawn at.
        on_screen.withdraw_scale();
        if !pending {
            let surface = on_screen.surface().clone();
            surface.frame(&queue, FrameCallbackData(surface.clone()));
        }
        on_screen.window.commit();
    }

    /// Presents a whole XRGB frame of buffer size through shared memory; returns `false` (keeping
    /// the window due) when no frame slot is free.
    pub fn paint(&mut self, painter: impl FnOnce(&mut Frame<'_>)) -> bool {
        self.paint_if(|frame| {
            painter(frame);
            true
        })
    }

    /// Like [`Target::paint`], except returning `false` from `painter` neither attaches nor counts
    /// the frame as painted and keeps the window due.
    pub fn paint_if(&mut self, painter: impl FnOnce(&mut Frame<'_>) -> bool) -> bool {
        let timing = self.timing;
        let now = self.desk.now();
        let Desk {
            wire,
            windows,
            component,
            ..
        } = &mut *self.desk;
        let state = &mut windows[self.index];
        let painted = match wire.as_deref() {
            Some(wire) => paint_on_screen(
                state,
                wire,
                component.id(),
                timing,
                now,
                &self.input,
                painter,
            ),
            None => paint_kept_whole(state, timing, now, painter),
        };
        if painted {
            state.sensitive_input = self.input.sensitive();
            state.drawing_succeeded();
            finish_x11(state, now, true);
        }
        if painted {
            // The frame went out through shared memory, not by a direct
            // presentation the caller asked a callback for.
            self.requested = false;
            self.painted = true;
        }
        painted
    }

    pub fn redraw(&mut self) {
        self.state_mut().due.change();
    }
}

fn paint_on_screen<A: Application>(
    state: &mut WindowState,
    wire: &super::Wire<A>,
    name: &str,
    timing: Option<&FrameGuard>,
    now: Instant,
    input: &InputFrame,
    painter: impl FnOnce(&mut Frame<'_>) -> bool,
) -> bool {
    let pixels_wide = state.pixels();
    let (width, height) = pixels_wide;
    let scale = state.scale;
    let Shown::Surface(on_screen) = &mut state.shown else {
        return false;
    };
    let surface = on_screen.surface().clone();
    on_screen.frames.changed(Damage::Everything);
    let (painting, buffer, pixels) = match next_frame(
        &mut on_screen.pool,
        &mut on_screen.frames,
        pixels_wide,
        &wire.shm,
        name,
        wl_shm::Format::Xrgb8888,
    ) {
        Ok(frame) => frame,
        Err(Unready::Held) => {
            state.due.retry_frame();
            state.starved = true;
            return false;
        }
        Err(Unready::Refused) => {
            state.drawing_refused(now);
            return false;
        }
        Err(Unready::Lost) => {
            // For good, and seen at once by every lease of the window.
            on_screen.window.begin_close();
            state.closing = true;
            return false;
        }
    };
    state.starved = false;
    {
        let mut frame = Frame::new(&mut *pixels, pixels_wide, scale, Damage::Everything, timing);
        if !painter(&mut frame) {
            state.due.retry_frame();
            return false;
        }
    }
    if state.dims && appearance::settling() {
        appearance::dim_settling_pixels(pixels);
    }
    on_screen.frames.painted(painting);
    on_screen.announce_scale(scale);
    surface.damage_buffer(0, 0, width, height);
    if state.paced && !state.frame_pending {
        surface.frame(&wire.queue, FrameCallbackData(surface.clone()));
        state.frame_pending = true;
    }
    if let Err(error) = buffer.attach_to(&surface) {
        eprintln!("{name}: cannot attach the finished frame: {error}");
        unready(state, Unready::Lost, now);
        return false;
    }
    on_screen.buffer_scale.attached();
    set_sensitive_input(on_screen, &mut state.sensitive_input, input.sensitive());
    on_screen.window.commit();
    true
}

fn paint_kept_whole(
    state: &mut WindowState,
    timing: Option<&FrameGuard>,
    now: Instant,
    painter: impl FnOnce(&mut Frame<'_>) -> bool,
) -> bool {
    let (width, height) = state.pixels();
    let scale = state.scale;
    if FrameLayout::new((width, height)).is_none() {
        state.drawing_refused(now);
        return false;
    }
    let (dims, paced) = (state.dims, state.paced);
    let native = matches!(state.shown, Shown::X11(_));
    let _raster = timing.map(|timing| timing.stage(FrameStage::Raster));
    let kept = match &mut state.shown {
        Shown::Kept(kept) => kept,
        Shown::X11(surface) => &mut surface.kept,
        _ => return false,
    };
    #[cfg(any(test, feature = "test-support"))]
    let kept_refuse = kept.refuse_allocations;
    #[cfg(not(any(test, feature = "test-support")))]
    let kept_refuse = false;
    #[cfg(any(test, feature = "test-support"))]
    let attempts = Some(&mut kept.allocation_attempts);
    #[cfg(not(any(test, feature = "test-support")))]
    let attempts = None;
    let frames = &mut kept.frames;
    frames.changed(Damage::Everything);
    let Some(painting) = frames.next(width, height, |bytes| {
        allocate_kept(kept_refuse, bytes, attempts)
    }) else {
        state.drawing_refused(now);
        return false;
    };
    let Some(pixels) = frames.slot_mut(painting.index()) else {
        return false;
    };
    {
        let mut frame = Frame::new(pixels, (width, height), scale, Damage::Everything, timing);
        if !painter(&mut frame) {
            state.due.retry_frame();
            return false;
        }
    }
    if dims && appearance::settling() {
        appearance::dim_settling_pixels(pixels);
    }
    if !native {
        crate::frame_png::keep(pixels, width, height, scale);
    }
    frames.painted(painting);
    #[cfg(any(test, feature = "test-support"))]
    {
        kept.painted += 1;
        kept.repainted = Damage::Everything;
    }
    state.frame_pending |= paced;
    true
}

/// Finish a CPU upload or schedule a direct GPU frame after its submission.
fn finish_x11(state: &mut WindowState, now: Instant, upload: bool) {
    let (width, height) = state.pixels();
    let Shown::X11(surface) = &mut state.shown else {
        return;
    };
    let result = (|| {
        if upload {
            if let Some(pixels) = surface.kept.frames.slot(0) {
                surface.window.present(pixels, width, height)?;
            }
        }
        if state.frame_pending {
            surface.request_frame(now)?;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    if let Err(error) = result {
        eprintln!("X11: cannot present this window: {error}");
        state.closing = true;
    }
}

pub(super) fn allocate_kept(
    refuse: bool,
    bytes: usize,
    attempts: Option<&mut Vec<usize>>,
) -> Option<Vec<u8>> {
    if let Some(attempts) = attempts {
        attempts.push(bytes);
    }
    if refuse {
        return None;
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(bytes).ok()?;
    pixels.resize(bytes, 0);
    Some(pixels)
}

fn unready(state: &mut WindowState, reason: Unready, now: Instant) {
    match reason {
        Unready::Held => state.starved = true,
        Unready::Refused => state.drawing_refused(now),
        Unready::Lost => state.begin_close(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sensitive_input_notifies_a_direct_presenter_once() {
        use crate::shown_text::{mark_sensitive_input, InputFrame};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        for early in [true, false] {
            let frame = InputFrame::enter();
            let calls = Arc::new(AtomicUsize::new(0));
            let sent = calls.clone();
            if early {
                mark_sensitive_input();
            }
            frame.before_present(Arc::new(move |shown| {
                assert!(shown);
                sent.fetch_add(1, Ordering::Relaxed);
            }));
            if !early {
                let nested = InputFrame::enter();
                mark_sensitive_input();
                assert!(nested.sensitive());
                assert_eq!(calls.load(Ordering::Relaxed), 0);
            }
            mark_sensitive_input();
            mark_sensitive_input();
            assert!(frame.sensitive());
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        }
        assert!(!InputFrame::enter().sensitive());
    }
}
