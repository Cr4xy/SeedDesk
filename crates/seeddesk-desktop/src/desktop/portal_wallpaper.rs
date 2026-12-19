//! Generation-owned wallpaper consent and publication. The GUI acts on the
//! retained broker request identity; no application argument can approve it.
use super::*;
use crate::portal_documents::wallpaper::CommitPermit;
use seeddesk_ui::appearance::{skin, Background, Image, Placement};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::mpsc, thread};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PortalWallpaper {
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) parent: Option<u64>,
    pub(super) target: portal::WallpaperTarget,
    pub(super) prepared_path: Vec<u8>,
    pub(super) applying: bool,
}

type ApplicationResult = std::result::Result<(), String>;

struct Job {
    request: u64,
    permit: CommitPermit,
    result: mpsc::Receiver<ApplicationResult>,
    worker: Option<Box<dyn WallpaperWorker<()>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        // Ordinary polling drops only finished workers. Shutdown cancels the
        // publication permit before waiting for any still-active file I/O.
        self.permit.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
thread_local! { static JOB: RefCell<Option<Job>> = const { RefCell::new(None) }; }

pub(super) fn valid(wallpaper: &PortalWallpaper) -> bool {
    let prefix = format!("/proc/{}/root/", wallpaper.origin.peer.pid);
    valid_portal_handle(&wallpaper.request_handle, "request")
        && wallpaper.broker_request != 0
        && wallpaper.origin.peer.pid != 0
        && wallpaper.origin.peer.start_ticks != 0
        && wallpaper.origin.is_bounded()
        && !wallpaper.application_id.is_empty()
        && wallpaper.application_id.len() <= 256
        && !wallpaper.application_id.chars().any(char::is_control)
        && wallpaper.prepared_path.starts_with(prefix.as_bytes())
        && path_from_bytes(&wallpaper.prepared_path).is_some_and(|path| {
            !path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
                && path.file_name() == Some(OsStr::new("image.rgba"))
        })
}

pub(super) fn begin(
    state: &DesktopState,
    generation: &mut GenerationState,
    wallpaper: PortalWallpaper,
) -> DesktopAction {
    if !valid(&wallpaper)
        || portal_request_handle_in_use(
            generation,
            wallpaper.application_instance,
            &wallpaper.request_handle,
        )
    {
        return portal_refusal(wallpaper.broker_request, portal::Refusal::InvalidArgument);
    }
    if generation.locked() {
        return portal_refusal(wallpaper.broker_request, portal::Refusal::Locked);
    }
    if portal_dialog_busy(generation)
        || JOB.with(|held| held.borrow().is_some())
        || state.outputs.is_empty()
    {
        return portal_refusal(wallpaper.broker_request, portal::Refusal::Limit);
    }
    generation.portal_wallpaper = Some(wallpaper);
    DesktopAction::None
}

/// Called only after a fresh GUI activation for this exact visible request.
pub(super) fn answer(state: &mut DesktopState, request: u64, approved: bool) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let locked = generation.locked();
    let Some(wallpaper) = generation
        .portal_wallpaper
        .as_mut()
        .filter(|pending| pending.broker_request == request)
    else {
        return DesktopAction::None;
    };
    if !approved || locked {
        let reason = if locked {
            portal::Refusal::Locked
        } else {
            portal::Refusal::Cancelled
        };
        cancel(request);
        generation.portal_wallpaper = None;
        write_generation_state(state, generation);
        return portal_refusal(request, reason);
    }
    if wallpaper.applying {
        return DesktopAction::None;
    }
    if JOB.with(|held| held.borrow().is_some()) {
        return DesktopAction::None;
    }
    let Some(path) = path_from_bytes(&wallpaper.prepared_path) else {
        return DesktopAction::None;
    };
    let target = wallpaper.target;
    let helper = wallpaper.origin.peer.clone();
    let permit = CommitPermit::default();
    let committing = permit.clone();
    // Only the broker's displays travel to the worker thread.
    let background_state = state.public().clone();
    let (sender, result) = mpsc::sync_channel(1);
    let worker = match start_application(sender, move || {
        appearance_policy::apply_prepared_wallpaper(
            &background_state,
            &path,
            target,
            &committing,
            &helper,
        )
    }) {
        Ok(worker) => worker,
        Err(_) => {
            generation.portal_wallpaper = None;
            write_generation_state(state, generation);
            return portal_refusal(request, portal::Refusal::Transport);
        }
    };
    wallpaper.applying = true;
    JOB.with(|held| {
        *held.borrow_mut() = Some(Job {
            request,
            permit,
            result,
            worker: Some(worker),
        })
    });
    write_generation_state(state, generation);
    request_wake(state, 100_000);
    DesktopAction::None
}

fn start_application(
    sender: mpsc::SyncSender<ApplicationResult>,
    apply: impl FnOnce() -> ApplicationResult + Send + 'static,
) -> std::io::Result<Box<dyn WallpaperWorker<()>>> {
    #[cfg(test)]
    if CARD_TEST_APPLICATIONS.with(|held| held.borrow().is_some()) {
        let worker = Rc::new(TestApplicationWorker::default());
        CARD_TEST_APPLICATIONS.with(|held| {
            held.borrow_mut().as_mut().unwrap().push(TestApplication {
                sender: Some(sender),
                worker: Rc::clone(&worker),
            })
        });
        return Ok(Box::new(worker));
    }
    thread::Builder::new()
        .name("portal-wallpaper".into())
        .spawn(move || {
            let _ = sender.send(apply());
        })
        .map(|worker| Box::new(worker) as Box<dyn WallpaperWorker<()>>)
}

pub(super) fn cancel(request: u64) {
    PREVIEW.with(|held| {
        let mut held = held.borrow_mut();
        if held
            .desired
            .as_ref()
            .is_some_and(|preview| preview.key.request == request)
        {
            held.clear();
        }
    });
    JOB.with(|held| {
        if let Some(job) = held.borrow().as_ref().filter(|job| job.request == request) {
            job.permit.cancel();
        }
    });
}

/// Called by the generation's ordinary wake. Idle wallpaper service has no
/// worker, timer, disk access or retained image. Late results cannot reply to
/// a different request, including after a cancelled request or a reload.
pub(super) fn wake(state: &mut DesktopState) {
    wake_card(state);
    if JOB.with(|held| held.borrow().is_some())
        || generation_state(state)
            .portal_wallpaper
            .as_ref()
            .is_some_and(|pending| pending.applying)
    {
        request_wake(state, 100_000);
    }
}

pub(super) fn poll(state: &mut DesktopState) -> DesktopAction {
    if !JOB.with(|held| held.borrow().is_some())
        && generation_state(state)
            .portal_wallpaper
            .as_ref()
            .is_none_or(|pending| !pending.applying)
    {
        return DesktopAction::None;
    }
    let completion = JOB.with(|held| {
        let mut held = held.borrow_mut();
        let job = held.as_ref()?;
        if job
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return None;
        }
        let outcome = match job.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                "The background operation stopped before answering.".into(),
            )),
        };
        let outcome = outcome?;
        Some((
            held.take().expect("the completed job is retained").request,
            outcome,
        ))
    });
    let mut generation = owned_generation_state(state);
    if let Some((request, outcome)) = completion {
        if generation
            .portal_wallpaper
            .as_ref()
            .is_none_or(|pending| pending.broker_request != request)
        {
            return DesktopAction::None;
        }
        generation.portal_wallpaper = None;
        write_generation_state(state, generation);
        return match outcome {
            Ok(()) => portal_reply(request, portal::PolicyReply::Accepted),
            Err(_) => portal_refusal(request, portal::Refusal::Transport),
        };
    }
    if let Some(pending) = generation
        .portal_wallpaper
        .as_ref()
        .filter(|pending| pending.applying)
    {
        let live = JOB.with(|held| {
            held.borrow()
                .as_ref()
                .is_some_and(|job| job.request == pending.broker_request)
        });
        if !live {
            let request = pending.broker_request;
            generation.portal_wallpaper = None;
            write_generation_state(state, generation);
            return portal_refusal(request, portal::Refusal::Transport);
        }
    }
    wake(state);
    DesktopAction::None
}

// Consent card for wallpaper changes: answers only via `answer` for the shown request, and only
// after a fresh press and release on its own button.

pub(super) const PORTAL_WALLPAPER_DRAW: WidgetSite = widget_site!(Draw);
const PORTAL_WALLPAPER_HIT_TEST: WidgetSite = widget_site!(HitTest);
const CARD_MAX_WIDTH: i32 = 560;
const CARD_GAP: i32 = 10;
const PREVIEW_MAX_HEIGHT: i32 = 260;
const PREVIEW_MIN_HEIGHT: i32 = 48;

/// One of the card's two buttons, for the one request it was pressed on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CardTarget {
    wallpaper: PortalWallpaper,
    approve: bool,
    connector: String,
    outputs: Vec<(String, Rect)>,
    layout: WallpaperCardLayout,
}

/// The prepared source and owner, at one device size. A reused request number
/// alone never makes an old image current.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewKey {
    request: u64,
    source: Vec<u8>,
    owner: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    size: [u32; 2],
}

impl PreviewKey {
    fn new(wallpaper: &PortalWallpaper, size: [u32; 2]) -> Self {
        Self {
            request: wallpaper.broker_request,
            source: wallpaper.prepared_path.clone(),
            owner: wallpaper.application_instance,
            origin: wallpaper.origin.clone(),
            size,
        }
    }
}

struct Preview {
    key: PreviewKey,
    state: PreviewState,
}

enum PreviewState {
    Loading,
    Ready(Arc<RasterImage>),
    Failed,
}

enum PreviewView {
    Loading,
    Ready(Arc<RasterImage>),
    Failed,
}

type PreviewResult = std::result::Result<Arc<RasterImage>, String>;

/// Both owned worker handles use the same deterministic lifecycle seam.
/// Only shutdown may join active work; ordinary turns check `is_finished`.
trait WallpaperWorker<T> {
    fn is_finished(&self) -> bool;
    fn join(self: Box<Self>) -> thread::Result<T>;
}

impl<T> WallpaperWorker<T> for thread::JoinHandle<T> {
    fn is_finished(&self) -> bool {
        thread::JoinHandle::is_finished(self)
    }
    fn join(self: Box<Self>) -> thread::Result<T> {
        (*self).join()
    }
}

struct PreviewJob {
    key: PreviewKey,
    cancelled: Arc<AtomicBool>,
    reader: Box<dyn WallpaperWorker<PreviewResult>>,
}

#[derive(Default)]
struct PreviewCache {
    desired: Option<Preview>,
    active: Option<PreviewJob>,
}

impl PreviewCache {
    fn request(&mut self, key: PreviewKey) {
        if self
            .desired
            .as_ref()
            .is_none_or(|preview| preview.key != key)
        {
            self.clear();
            self.desired = Some(Preview {
                key,
                state: PreviewState::Loading,
            });
        }
    }

    fn clear(&mut self) {
        self.desired = None;
        if let Some(active) = &self.active {
            active.cancelled.store(true, Ordering::Release);
        }
        self.reap();
    }

    fn reap(&mut self) {
        if !self
            .active
            .as_ref()
            .is_some_and(|active| active.reader.is_finished())
        {
            return;
        }
        let active = self.active.take().expect("the finished reader is retained");
        let result = active
            .reader
            .join()
            .unwrap_or_else(|_| Err("The preview reader stopped.".into()));
        if !active.cancelled.load(Ordering::Acquire) {
            if let Some(preview) = self
                .desired
                .as_mut()
                .filter(|preview| preview.key == active.key)
            {
                preview.state = result.map_or(PreviewState::Failed, PreviewState::Ready);
            }
        }
    }

    fn drive(
        &mut self,
        start: impl FnOnce(
            &PreviewKey,
            Arc<AtomicBool>,
        )
            -> std::result::Result<Box<dyn WallpaperWorker<PreviewResult>>, String>,
    ) {
        self.reap();
        if self.active.is_some() {
            return;
        }
        let Some(preview) = self
            .desired
            .as_mut()
            .filter(|preview| matches!(preview.state, PreviewState::Loading))
        else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        match start(&preview.key, Arc::clone(&cancelled)) {
            Ok(reader) => {
                self.active = Some(PreviewJob {
                    key: preview.key.clone(),
                    cancelled,
                    reader,
                })
            }
            Err(_) => preview.state = PreviewState::Failed,
        }
    }

    fn pending(&self) -> bool {
        self.active.is_some()
            || self
                .desired
                .as_ref()
                .is_some_and(|preview| matches!(preview.state, PreviewState::Loading))
    }

    fn view(&self) -> PreviewView {
        match self.desired.as_ref().map(|preview| &preview.state) {
            Some(PreviewState::Ready(image)) => PreviewView::Ready(Arc::clone(image)),
            Some(PreviewState::Loading) => PreviewView::Loading,
            Some(PreviewState::Failed) | None => PreviewView::Failed,
        }
    }

    fn shutdown(&mut self) {
        self.clear();
        if let Some(active) = self.active.take() {
            let _ = active.reader.join();
        }
    }
}

impl Drop for PreviewCache {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The serving loop has ended before this joins any remaining file I/O.
pub(super) struct WallpaperLifetime;
impl Drop for WallpaperLifetime {
    fn drop(&mut self) {
        // Revoke publication first, before either worker can delay teardown.
        let job = JOB.with(|held| held.borrow_mut().take());
        if let Some(job) = &job {
            job.permit.cancel();
        }
        PREVIEW.with(|held| held.borrow_mut().shutdown());
        drop(job);
    }
}

thread_local! {
    static CARD_BUTTONS: RefCell<ButtonInteraction<CardTarget>> =
        const { RefCell::new(ButtonInteraction::new()) };
    /// Tracks the active card (request, display, arrival) outside generation state like a held
    /// press, so a restarted generation shows it as newly arrived and an in-flight press never
    /// approves it.
    static CARD_ARRIVAL: Cell<Option<(u64, usize, u64)>> = const { Cell::new(None) };
    static CARD_ARRIVALS: Cell<u64> = const { Cell::new(0) };
    static PREVIEW: RefCell<PreviewCache> = const { RefCell::new(PreviewCache { desired: None, active: None }) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WallpaperCardLayout {
    pub(super) output: usize,
    pub(super) panel: Rect,
    pub(super) preview: Rect,
    pub(super) status: Rect,
    pub(super) cancel: Rect,
    pub(super) approve: Rect,
}

/// Whether the card is on screen at all: the lock screen, an authentication
/// prompt and a display confirmation stand in front of every consent card.
fn card_shown(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    !curtain_modal_active(state, &generation)
}

/// Forget everything the card held. Idle, the service keeps no picture.
fn reset_card() {
    CARD_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    CARD_ARRIVAL.with(|arrival| arrival.set(None));
    forget_question(SettlingPanel::WallpaperCard, |_| true);
    PREVIEW.with(|preview| preview.borrow_mut().clear());
}

/// Display and arrival for the card, chosen once per request (asking window's display, or else
/// pointer's) so it never follows the pointer; re-arrives anew if that display disappears.
fn card_arrival(state: &DesktopState, wallpaper: &PortalWallpaper) -> Option<(usize, u64)> {
    if state.outputs.is_empty() {
        return None;
    }
    CARD_ARRIVAL.with(|arrival| {
        if let Some((_, output, at)) = arrival.get().filter(|(request, output, _)| {
            *request == wallpaper.broker_request && *output < state.outputs.len()
        }) {
            return Some((output, at));
        }
        let asking = wallpaper
            .parent
            .and_then(|parent| state.windows.iter().find(|window| window.id == parent))
            .map_or(state.pointer, |window| Point {
                x: f64::from(window.rectangle.x) + f64::from(window.rectangle.width) / 2.0,
                y: f64::from(window.rectangle.y) + f64::from(window.rectangle.height) / 2.0,
            });
        let output = state
            .outputs
            .iter()
            .position(|output| output.contains(asking))
            .unwrap_or(0);
        let at = CARD_ARRIVALS.with(|arrivals| {
            let next = arrivals.get().wrapping_add(1);
            arrivals.set(next);
            next
        });
        arrival.set(Some((wallpaper.broker_request, output, at)));
        Some((output, at))
    })
}

/// The card's arrival as the shared settling knows it (`consent_settle`).
fn card_question(state: &DesktopState, wallpaper: &PortalWallpaper) -> Option<SettlingQuestion> {
    card_arrival(state, wallpaper).map(|(_, arrival)| (wallpaper.broker_request, arrival))
}

fn card_settle_wait(state: &DesktopState, wallpaper: &PortalWallpaper) -> Option<Duration> {
    settle_wait(
        SettlingPanel::WallpaperCard,
        card_question(state, wallpaper),
    )
}

fn card_inactive(state: &DesktopState, wallpaper: &PortalWallpaper) -> bool {
    card_settle_wait(state, wallpaper).is_some() || portal_question_settle_wait(state).is_some()
}

fn card_header_height() -> i32 {
    let origin_lines = i32::try_from(PORTAL_ORIGIN_LINES).expect("a few origin lines fit i32");
    heading_font().line_height
        + 7
        + detail_font().line_height
        + 3
        + origin_lines * detail_font().line_height
}

/// The card, laid out on its display. Everything in it has a place reserved
/// from the start — the preview, the status line, both buttons — so nothing
/// the request does later moves a control.
pub(super) fn card_layout(
    state: &DesktopState,
    wallpaper: &PortalWallpaper,
) -> Option<WallpaperCardLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let (output, _) = card_arrival(state, wallpaper)?;
    let bounds = *state.outputs.get(output)?;
    let inset = PORTAL_PANEL_INSET.min((bounds.width.min(bounds.height) / 8).max(2));
    let padding = PORTAL_PANEL_PADDING;
    let width = (bounds.width - 2 * inset).clamp(1, CARD_MAX_WIDTH);
    let inside = width - 2 * padding;
    let header = card_header_height();
    let footer = detail_font().line_height + CARD_GAP + PORTAL_PICKER_BUTTON_HEIGHT;
    let room = bounds.height - 2 * inset - 2 * padding - header - footer - 2 * CARD_GAP;
    if inside < 120 || room < PREVIEW_MIN_HEIGHT || bounds.width <= 0 || bounds.height <= 0 {
        return None;
    }
    // The preview has the shape of the display the card stands on, which is
    // exactly the part of the picture filling that display keeps.
    let scaled = |length: i32, numerator: i32, denominator: i32| {
        i32::try_from(i64::from(length) * i64::from(numerator) / i64::from(denominator))
            .unwrap_or(i32::MAX)
    };
    let mut preview_width = inside;
    let mut preview_height = scaled(inside, bounds.height, bounds.width);
    let cap = PREVIEW_MAX_HEIGHT.min(room);
    if preview_height > cap {
        preview_height = cap;
        preview_width = scaled(cap, bounds.width, bounds.height).min(inside);
    }
    let preview_width = preview_width.max(1);
    let preview_height = preview_height.max(1);
    let height = 2 * padding + header + CARD_GAP + preview_height + CARD_GAP + footer;
    let panel = Rect {
        x: bounds.x + (bounds.width - width) / 2,
        y: bounds.y + (bounds.height - height) / 2,
        width,
        height,
    };
    let preview = Rect {
        x: panel.x + padding + (inside - preview_width) / 2,
        y: panel.y + padding + header + CARD_GAP,
        width: preview_width,
        height: preview_height,
    };
    let status = Rect {
        x: panel.x + padding,
        y: preview.bottom() + CARD_GAP,
        width: inside,
        height: detail_font().line_height,
    };
    let button_width = ((inside - PORTAL_PICKER_GAP) / 2).max(1);
    let cancel = Rect {
        x: panel.x + padding,
        y: panel.bottom() - padding - PORTAL_PICKER_BUTTON_HEIGHT,
        width: button_width,
        height: PORTAL_PICKER_BUTTON_HEIGHT,
    };
    let approve = Rect {
        x: cancel.right() + PORTAL_PICKER_GAP,
        ..cancel
    };
    Some(WallpaperCardLayout {
        output,
        panel,
        preview,
        status,
        cancel,
        approve,
    })
}

pub(super) fn card_title(target: portal::WallpaperTarget) -> &'static str {
    match target {
        portal::WallpaperTarget::Background => ui_static("Change the desktop background?"),
        portal::WallpaperTarget::Lockscreen => ui_static("Change the lock screen background?"),
        portal::WallpaperTarget::Both => {
            ui_static("Change the desktop and lock screen backgrounds?")
        }
    }
}

pub(super) fn card_approve_label(target: portal::WallpaperTarget) -> &'static str {
    match target {
        portal::WallpaperTarget::Background => ui_static("Set background"),
        portal::WallpaperTarget::Lockscreen => ui_static("Set lock screen"),
        portal::WallpaperTarget::Both => ui_static("Set both"),
    }
}

fn card_explanation(wallpaper: &PortalWallpaper) -> String {
    let application = &wallpaper.application_id;
    match wallpaper.target {
        portal::WallpaperTarget::Background => {
            format!("{application} wants to use this picture as your desktop background.")
        }
        portal::WallpaperTarget::Lockscreen => {
            format!("{application} wants to use this picture behind your lock screen.")
        }
        portal::WallpaperTarget::Both => format!(
            "{application} wants to use this picture for your desktop and your lock screen."
        ),
    }
}

/// What the preview box says when it shows no picture. The buttons answer
/// whatever it says: a picture that cannot be previewed may still be set,
/// and setting it then fails or works exactly as it would have.
fn preview_note(view: &PreviewView) -> Option<&'static str> {
    match view {
        PreviewView::Loading => Some(ui_static("Preparing the preview…")),
        PreviewView::Failed => Some(ui_static("This picture cannot be previewed.")),
        PreviewView::Ready(_) => None,
    }
}

fn card_status(wallpaper: &PortalWallpaper) -> Option<&'static str> {
    wallpaper.applying.then(|| match wallpaper.target {
        portal::WallpaperTarget::Background => ui_static("Setting the desktop background…"),
        portal::WallpaperTarget::Lockscreen => ui_static("Setting the lock screen background…"),
        portal::WallpaperTarget::Both => ui_static("Setting both backgrounds…"),
    })
}

fn preview_size(state: &DesktopState, layout: &WallpaperCardLayout) -> Option<[u32; 2]> {
    let grid = OutputGrid::of(state, layout.output);
    let width = u32::try_from(grid.device_offset(layout.preview.width)).ok()?;
    let height = u32::try_from(grid.device_offset(layout.preview.height)).ok()?;
    (width > 0
        && height > 0
        && width <= MAX_RASTER_IMAGE_EXTENT
        && height <= MAX_RASTER_IMAGE_EXTENT)
        .then_some([width, height])
}

/// Samples the preview at `size` using native `Image::read` and the background sampler on a
/// dedicated worker, avoiding external decoders and desktop stalls.
fn sample_preview(path: PathBuf, size: [u32; 2], cancelled: &AtomicBool) -> PreviewResult {
    let check_cancelled = || {
        if cancelled.load(Ordering::Acquire) {
            Err("The preview was cancelled.".to_owned())
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    let image = Image::read(&path)?;
    check_cancelled()?;
    // The placement `appearance_policy::apply_prepared_wallpaper` publishes.
    let placement = Background::Image {
        asset: String::new(),
        placement: Placement::Fill,
        position: [500, 500],
        backing: [18, 22, 28],
    };
    let [width, height] = size;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(width as usize * height as usize * 4)
        .map_err(|_| "There is not enough memory to show the preview.".to_owned())?;
    for y in 0..height {
        check_cancelled()?;
        for x in 0..width {
            pixels.extend_from_slice(&image.sample(&placement, size, [x, y]));
        }
    }
    let pixels: Arc<[u8]> = pixels.into();
    Ok(Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels,
    }))
}

fn start_preview(
    key: &PreviewKey,
    cancelled: Arc<AtomicBool>,
) -> std::result::Result<Box<dyn WallpaperWorker<PreviewResult>>, String> {
    #[cfg(test)]
    if CARD_TEST_APPLICATIONS.with(|held| held.borrow().is_some()) {
        return Err("The card fixture does not read images.".into());
    }
    let path = path_from_bytes(&key.source).ok_or("The preview path is invalid.")?;
    let size = key.size;
    thread::Builder::new()
        .name("portal-wallpaper-preview".into())
        .spawn(move || sample_preview(path, size, &cancelled))
        .map(|reader| Box::new(reader) as Box<dyn WallpaperWorker<PreviewResult>>)
        .map_err(|_| "The preview reader could not start.".into())
}

/// A replacement coalesces into one desired preview. The cancelled reader
/// retains its slot until it has ended, even if the card closes meanwhile.
fn card_preview(wallpaper: &PortalWallpaper, size: [u32; 2]) -> PreviewView {
    PREVIEW.with(|held| {
        let mut held = held.borrow_mut();
        held.request(PreviewKey::new(wallpaper, size));
        held.drive(start_preview);
        held.view()
    })
}

fn preview_pending() -> bool {
    PREVIEW.with(|held| held.borrow().pending())
}

#[cfg(test)]
type CardTestApplications = Vec<TestApplication>;
#[cfg(test)]
struct TestApplication {
    sender: Option<mpsc::SyncSender<ApplicationResult>>,
    worker: Rc<TestApplicationWorker>,
}
#[cfg(test)]
#[derive(Default)]
struct TestApplicationWorker {
    finished: Cell<bool>,
    joined: Cell<usize>,
    claim_on_join: RefCell<Option<CommitPermit>>,
    admitted_on_join: Cell<Option<bool>>,
}
#[cfg(test)]
impl WallpaperWorker<()> for Rc<TestApplicationWorker> {
    fn is_finished(&self) -> bool {
        self.finished.get()
    }
    fn join(self: Box<Self>) -> thread::Result<()> {
        self.joined.set(self.joined.get() + 1);
        if let Some(permit) = self.claim_on_join.borrow_mut().take() {
            self.admitted_on_join.set(Some(permit.claim()));
        }
        Ok(())
    }
}
#[cfg(test)]
thread_local! {
    static CARD_TEST_APPLICATIONS: RefCell<Option<CardTestApplications>> = const { RefCell::new(None) };
}

/// Real card input and `answer` run normally; only file I/O/publication are
/// replaced with manually completed answers in the card consumer fixtures.
#[cfg(test)]
pub(super) struct CardTestWorkers;
#[cfg(test)]
impl CardTestWorkers {
    pub(super) fn new() -> Self {
        reset_card();
        CARD_TEST_APPLICATIONS.with(|held| {
            assert!(held.borrow_mut().replace(Vec::new()).is_none());
        });
        Self
    }
    pub(super) fn applications_started(&self) -> usize {
        CARD_TEST_APPLICATIONS.with(|held| held.borrow().as_ref().unwrap().len())
    }
    pub(super) fn complete(&self, outcome: ApplicationResult) {
        CARD_TEST_APPLICATIONS.with(|held| {
            let mut held = held.borrow_mut();
            let application = held.as_mut().unwrap().last_mut().unwrap();
            application.sender.take().unwrap().send(outcome).unwrap();
            application.worker.finished.set(true);
        });
    }
    pub(super) fn install_ready_preview(&self, state: &DesktopState, image: Arc<RasterImage>) {
        let generation = generation_state(state);
        let wallpaper = generation
            .portal_wallpaper
            .as_ref()
            .expect("wallpaper card");
        let layout = card_layout(state, wallpaper).expect("wallpaper layout");
        let size = preview_size(state, &layout).expect("preview size");
        let key = PreviewKey::new(wallpaper, size);
        PREVIEW.with(|held| {
            let mut cache = held.borrow_mut();
            cache.clear();
            cache.desired = Some(Preview {
                key,
                state: PreviewState::Ready(image),
            });
        });
    }
}
#[cfg(test)]
impl Drop for CardTestWorkers {
    fn drop(&mut self) {
        JOB.with(|held| {
            if let Some(job) = held.borrow_mut().take() {
                job.permit.cancel();
            }
        });
        CARD_TEST_APPLICATIONS.with(|held| held.borrow_mut().take());
        reset_card();
    }
}

/// Keeps the card's own clock running: once more when its buttons stop
/// waiting, and while its preview is being prepared or a cancelled reader
/// is ending. Once reaped, an idle card keeps no image, worker or timer.
fn wake_card(state: &mut DesktopState) {
    let Some(wallpaper) = generation_state(state).portal_wallpaper.clone() else {
        reset_card();
        if preview_pending() {
            request_wake(state, 50_000);
        }
        return;
    };
    if !card_shown(state) {
        // Hidden behind a curtain, the card arrives again once it is shown,
        // so its buttons wait again then: a press meant for the curtain
        // never lands on them.
        reset_card();
        if preview_pending() {
            request_wake(state, 50_000);
        }
        return;
    }
    PREVIEW.with(|held| held.borrow_mut().drive(start_preview));
    if let Some(wait) = card_settle_wait(state, &wallpaper) {
        let micros = u64::try_from(wait.as_micros()).unwrap_or(u64::MAX);
        request_wake(state, micros.max(MIN_DESKTOP_WAKE_MICROS));
    }
    if preview_pending() {
        request_wake(state, 50_000);
    }
}

/// Which of the card's buttons a press at the pointer starts on: none while
/// the card has just arrived, and not the approving one while the background
/// is already being set.
fn card_target(state: &DesktopState, wallpaper: &PortalWallpaper) -> Option<CardTarget> {
    // A press that began before the buttons settled, or that the broker
    // received before they were shown enabled, never reaches them.
    if !card_shown(state)
        || press_swallowed(
            SettlingPanel::WallpaperCard,
            card_question(state, wallpaper),
        )
    {
        return None;
    }
    let layout = card_layout(state, wallpaper)?;
    let approve = if layout.cancel.contains(state.pointer) {
        false
    } else if !wallpaper.applying && layout.approve.contains(state.pointer) {
        true
    } else {
        return None;
    };
    Some(CardTarget {
        wallpaper: wallpaper.clone(),
        approve,
        connector: state.displays.get(layout.output)?.name.clone(),
        outputs: prompt_output_layout(state),
        layout,
    })
}

/// Paints the card over a veil across every display, so it is the one thing
/// a press reaches. The preview picture itself is placed over these solids
/// by [`preview_raster`].
pub(super) fn push_card(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    wallpaper: &PortalWallpaper,
) {
    push_unique_output_veils(elements, state, portal_veil_rgba(), true);
    let Some(layout) = card_layout(state, wallpaper) else {
        return;
    };
    let grid = OutputGrid::of(state, layout.output);
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    let left = layout.panel.x + PORTAL_PANEL_PADDING;
    let width = (layout.panel.width - 2 * PORTAL_PANEL_PADDING).max(1);
    let mut y = layout.panel.y + PORTAL_PANEL_PADDING;
    push_text(
        elements,
        grid,
        heading_font(),
        &fitted_text(heading_font(), card_title(wallpaper.target), width),
        left,
        y,
        text_rgba(),
    );
    y += heading_font().line_height + 7;
    push_text(
        elements,
        grid,
        detail_font(),
        &fitted_text(detail_font(), &card_explanation(wallpaper), width),
        left,
        y,
        start_detail_rgba(),
    );
    y += detail_font().line_height + 3;
    // Which program is asking, in the brightest text, wrapped rather than
    // cut, exactly as the screen-sharing card says it.
    for line in portal_origin_lines(&wallpaper.origin, width) {
        push_text(elements, grid, detail_font(), &line, left, y, text_rgba());
        y += detail_font().line_height;
    }
    // The preview's frame stands one edge outside the picture, so the
    // picture placed over it covers none of it.
    let edge = edge_width();
    let frame = Rect {
        x: layout.preview.x - edge,
        y: layout.preview.y - edge,
        width: layout.preview.width + 2 * edge,
        height: layout.preview.height + 2 * edge,
    };
    push_mark_plate(elements, grid, frame, panel_inset_rgba());
    push_mark_frame(elements, grid, frame, text_rgba());
    let view = preview_size(state, &layout)
        .map_or(PreviewView::Failed, |size| card_preview(wallpaper, size));
    if let Some(note) = preview_note(&view) {
        let note = fitted_text(detail_font(), note, (layout.preview.width - 8).max(1));
        push_centered_text(
            elements,
            grid,
            detail_font(),
            &note,
            layout.preview,
            layout.preview.y + (layout.preview.height - detail_font().line_height) / 2,
            start_detail_rgba(),
        );
    }
    if let Some(status) = card_status(wallpaper) {
        push_text(
            elements,
            grid,
            detail_font(),
            &fitted_text(detail_font(), status, layout.status.width),
            layout.status.x,
            layout.status.y,
            start_detail_rgba(),
        );
    }
    let settling = card_inactive(state, wallpaper);
    for (rectangle, label, enabled) in [
        (layout.cancel, ui_static("Cancel"), true),
        (
            layout.approve,
            card_approve_label(wallpaper.target),
            !wallpaper.applying,
        ),
    ] {
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(rectangle),
            &armed_button_look(),
            skin::State::REST
                .disabled(!enabled)
                .hovered(enabled && !settling && rectangle.contains(state.pointer)),
        );
        let label = fitted_text(body_font(), label, (rectangle.width - 12).max(1));
        push_text(
            elements,
            grid,
            body_font(),
            &label,
            rectangle.x + (rectangle.width - text_width(body_font(), &label)) / 2,
            rectangle.y + (rectangle.height - body_font().line_height) / 2,
            if enabled {
                text_rgba()
            } else {
                menu_disabled_text_rgba()
            },
        );
        if settling {
            push_veil(elements, grid, rectangle, settling_veil_rgba(), true);
        }
    }
}

/// The preview picture, placed over the card once its solids are drawn, or
/// nothing while it is being prepared, could not be prepared, or the scene
/// carries no labels at all.
pub(super) fn preview_raster(
    state: &DesktopState,
    solids_behind: usize,
    detail: SceneDetail,
) -> Option<PendingRasterSceneElement> {
    if !detail.draws_controls() || !card_shown(state) {
        return None;
    }
    let generation = generation_state(state);
    let wallpaper = generation.portal_wallpaper.as_ref()?;
    let layout = card_layout(state, wallpaper)?;
    let size = preview_size(state, &layout)?;
    let rectangle = SceneRect::from_logical(layout.preview);
    if !rectangle.fits(state.outputs[layout.output]) {
        return None;
    }
    let PreviewView::Ready(image) = card_preview(wallpaper, size) else {
        return None;
    };
    Some(PendingRasterSceneElement::new(
        solids_behind,
        rectangle,
        image,
        false,
    ))
}

/// Handles pointer events while the card is up (except releases of kept portal presses in
/// `card_released`): captures every press, arming any hit primary button.
pub(super) fn pointer_button(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    let Some(wallpaper) = generation_state(state).portal_wallpaper.clone() else {
        CARD_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
        return None;
    };
    if button_state != DesktopPointerButtonState::Pressed {
        // A release whose press nobody kept arrived before the card did.
        return Some(DesktopAction::None);
    }
    update_generation_state(state, |generation| {
        if generation.portal_pointer_buttons.len() < 16
            || generation.portal_pointer_buttons.contains(&button)
        {
            generation.portal_pointer_buttons.insert(button);
        }
    });
    if button == PRIMARY_POINTER_BUTTON {
        let target = card_target(state, &wallpaper);
        CARD_BUTTONS.with(|buttons| buttons.borrow_mut().press(target));
    }
    Some(DesktopAction::None)
}

/// The release of a press the portal surfaces kept. A primary press that
/// started on one of the card's buttons answers its request when it ends on
/// that same button of that same request, and does nothing otherwise.
pub(super) fn card_released(state: &mut DesktopState, button: u32) -> DesktopAction {
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    let target = generation_state(state)
        .portal_wallpaper
        .clone()
        .and_then(|wallpaper| card_target(state, &wallpaper));
    let activated = CARD_BUTTONS.with(|buttons| buttons.borrow_mut().release(target.as_ref()));
    activated.map_or(DesktopAction::None, |target| {
        answer(state, target.wallpaper.broker_request, target.approve)
    })
}

/// A held approval belongs to the retained request, source, owner and target.
/// Applying cards cannot start or retain an approval hold.
pub(super) fn grant_identity(state: &DesktopState) -> Option<PortalWallpaper> {
    generation_state(state)
        .portal_wallpaper
        .clone()
        .filter(|pending| !pending.applying)
}

/// Whether a press arriving now is swallowed by the card on screen: it is
/// still settling, or the broker received the press before its buttons were
/// shown enabled.
pub(super) fn card_press_swallowed(state: &DesktopState) -> bool {
    generation_state(state)
        .portal_wallpaper
        .clone()
        .is_some_and(|wallpaper| {
            press_swallowed(
                SettlingPanel::WallpaperCard,
                card_question(state, &wallpaper),
            )
        })
}

/// Whether a control the keyboard ring stands on is the card's approving
/// button, which the ring presses only with Enter held for a whole second.
pub(super) fn grants_background(node: &WidgetInventoryNode) -> bool {
    node.sources.first() == Some(&PORTAL_WALLPAPER_DRAW.source())
        && node.role == "button"
        && node.label != ui_static("Cancel")
}

/// One key while the card holds the keyboard. Escape declines; approving
/// takes the button itself, which the keyboard ring reaches only with Enter
/// held for a whole second.
pub(super) fn consent_key(state: &mut DesktopState, key: &KeyPress) -> Option<DesktopAction> {
    let request = generation_state(state)
        .portal_wallpaper
        .as_ref()
        .map(|wallpaper| wallpaper.broker_request)?;
    Some(
        if key.evdev_code == ESCAPE_EVDEV_CODE && key.state == ShortcutKeyState::Pressed {
            answer(state, request, false)
        } else {
            DesktopAction::None
        },
    )
}

/// What a reader and the point provider find on the card: one level per
/// part, from the same layout that draws and hit-tests it. The picture is
/// described, never read out.
pub(super) fn card_widget_nodes(
    state: &DesktopState,
    output_rectangle: Rect,
) -> Option<Vec<WidgetNode>> {
    if !card_shown(state) {
        return None;
    }
    let generation = generation_state(state);
    let wallpaper = generation.portal_wallpaper.as_ref()?;
    let pointer = state.pointer;
    let node = |label: &str, role: &str, interactive: bool, rectangle: Rect| {
        widget_node(
            label,
            role,
            interactive,
            rectangle,
            vec![
                PORTAL_WALLPAPER_DRAW.source(),
                PORTAL_WALLPAPER_HIT_TEST.source(),
            ],
        )
    };
    let mut nodes = vec![widget_node(
        ui_static("Background change request"),
        "overlay",
        false,
        output_rectangle,
        vec![PORTAL_WALLPAPER_DRAW.source()],
    )];
    let Some(layout) = card_layout(state, wallpaper) else {
        return Some(nodes);
    };
    if !layout.panel.contains(pointer) {
        return Some(nodes);
    }
    nodes.push(widget_node(
        card_title(wallpaper.target),
        "dialog",
        false,
        layout.panel,
        vec![PORTAL_WALLPAPER_DRAW.source()],
    ));
    let settled = !card_inactive(state, wallpaper);
    if layout.cancel.contains(pointer) {
        nodes.push(node(ui_static("Cancel"), "button", settled, layout.cancel));
    } else if layout.approve.contains(pointer) {
        nodes.push(node(
            card_approve_label(wallpaper.target),
            "button",
            settled && !wallpaper.applying,
            layout.approve,
        ));
    } else if layout.preview.contains(pointer) {
        let view = preview_size(state, &layout)
            .map_or(PreviewView::Failed, |size| card_preview(wallpaper, size));
        let label = preview_note(&view).unwrap_or_else(|| ui_static("Preview of the picture"));
        nodes.push(node(label, "label", false, layout.preview));
    } else if let Some(status) = card_status(wallpaper).filter(|_| layout.status.contains(pointer))
    {
        nodes.push(node(status, "label", false, layout.status));
    }
    Some(nodes)
}

#[cfg(test)]
mod tests {
    use super::super::tests::desk_state;
    use super::*;
    use seeddesk_core::desktop_protocol::DesktopServiceProcess;

    fn pending(request: u64) -> PortalWallpaper {
        PortalWallpaper {
            broker_request: request,
            request_handle: format!(
                "/org/freedesktop/portal/desktop/request/1_7/wallpaper{request}"
            ),
            application_id: "fixture-editor".into(),
            application_instance: DesktopApplicationInstance::Launch { serial: 7 },
            origin: DesktopServiceOrigin {
                installed_program: Default::default(),
                confined_application: None,
                peer: DesktopServiceProcess {
                    pid: 41,
                    start_ticks: 9,
                    program: "fixture-helper".into(),
                },
                delegated: None,
                bus_application_id: None,
                service_context: BTreeMap::new(),
            },
            parent: None,
            target: portal::WallpaperTarget::Background,
            prepared_path: b"/proc/41/root/tmp/fixture/image.rgba".to_vec(),
            applying: false,
        }
    }
    fn install(state: &mut DesktopState, pending: PortalWallpaper) {
        update_generation_state(state, |generation| {
            generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
            generation.portal_wallpaper = Some(pending);
        });
    }

    struct ManualReader {
        finished: Rc<Cell<bool>>,
        reaped: Rc<Cell<usize>>,
        image: Arc<RasterImage>,
    }
    impl WallpaperWorker<PreviewResult> for ManualReader {
        fn is_finished(&self) -> bool {
            self.finished.get()
        }
        fn join(self: Box<Self>) -> thread::Result<PreviewResult> {
            self.reaped.set(self.reaped.get() + 1);
            Ok(Ok(Arc::clone(&self.image)))
        }
    }
    #[derive(Default)]
    struct ManualReaders {
        starts: Vec<(PreviewKey, Arc<AtomicBool>, Rc<Cell<bool>>)>,
        reaped: Rc<Cell<usize>>,
    }
    impl ManualReaders {
        fn start(
            &mut self,
            key: &PreviewKey,
            cancelled: Arc<AtomicBool>,
        ) -> std::result::Result<Box<dyn WallpaperWorker<PreviewResult>>, String> {
            let finished = Rc::new(Cell::new(false));
            self.starts
                .push((key.clone(), cancelled, Rc::clone(&finished)));
            Ok(Box::new(ManualReader {
                finished,
                reaped: Rc::clone(&self.reaped),
                image: Arc::new(RasterImage {
                    id: raster_image_identity(1, 1, &[1, 2, 3, 255]),
                    width: 1,
                    height: 1,
                    pixels: Arc::from([1, 2, 3, 255]),
                }),
            }))
        }
        fn drive(&mut self, cache: &mut PreviewCache) {
            cache.drive(|key, cancelled| self.start(key, cancelled));
        }
    }

    #[test]
    fn wallpaper_preview_coalesces_replacements_and_reaps_before_starting_the_latest_size() {
        let mut cache = PreviewCache::default();
        let mut readers = ManualReaders::default();
        let original = pending(11);
        cache.request(PreviewKey::new(&original, [80, 40]));
        readers.drive(&mut cache);
        for width in 81..200 {
            cache.request(PreviewKey::new(&original, [width, 40]));
            readers.drive(&mut cache);
        }
        assert_eq!(
            readers.starts.len(),
            1,
            "a stalled read retains the only worker slot"
        );
        assert!(readers.starts[0].1.load(Ordering::Acquire));
        assert!(matches!(cache.view(), PreviewView::Loading));
        readers.starts[0].2.set(true);
        readers.drive(&mut cache);
        assert_eq!(readers.reaped.get(), 1);
        assert_eq!(readers.starts.len(), 2);
        assert_eq!(readers.starts[1].0.size, [199, 40]);
        assert!(
            matches!(cache.view(), PreviewView::Loading),
            "the old size is never displayed"
        );
        readers.starts[1].2.set(true);
        readers.drive(&mut cache);
        let PreviewView::Ready(image) = cache.view() else {
            panic!("the latest size completes");
        };
        let weak = Arc::downgrade(&image);
        drop(image);
        assert_eq!(readers.reaped.get(), 2);
        assert!(!cache.pending());
        cache.clear();
        assert!(weak.upgrade().is_none(), "idle cleanup releases the raster");
        assert!(cache.active.is_none() && cache.desired.is_none());
    }

    #[test]
    fn wallpaper_preview_rejects_old_source_owner_and_request_results_even_at_the_same_size() {
        for changed in 0..4 {
            let mut cache = PreviewCache::default();
            let mut readers = ManualReaders::default();
            let original = pending(11);
            cache.request(PreviewKey::new(&original, [80, 40]));
            readers.drive(&mut cache);
            let mut replacement = original;
            match changed {
                0 => replacement.broker_request += 1,
                1 => {
                    replacement.prepared_path = b"/proc/41/root/tmp/replacement/image.rgba".to_vec()
                }
                2 => {
                    replacement.application_instance =
                        DesktopApplicationInstance::Launch { serial: 8 }
                }
                _ => replacement.origin.peer.start_ticks += 1,
            }
            let latest = PreviewKey::new(&replacement, [80, 40]);
            cache.request(latest.clone());
            readers.starts[0].2.set(true);
            readers.drive(&mut cache);
            assert!(matches!(cache.view(), PreviewView::Loading));
            assert_eq!(readers.starts[1].0, latest);
            assert!(readers.starts[0].1.load(Ordering::Acquire));
            readers.starts[1].2.set(true);
            readers.drive(&mut cache);
            assert!(matches!(cache.view(), PreviewView::Ready(_)));
        }
    }

    #[test]
    fn wallpaper_preview_cancel_idle_failure_and_shutdown_keep_reader_ownership() {
        let mut cache = PreviewCache::default();
        let mut readers = ManualReaders::default();
        cache.request(PreviewKey::new(&pending(11), [80, 40]));
        readers.drive(&mut cache);
        cache.clear();
        assert!(readers.starts[0].1.load(Ordering::Acquire));
        assert!(
            cache.pending(),
            "cancel returns while the owned reader is still in I/O"
        );
        assert_eq!(readers.reaped.get(), 0);
        readers.starts[0].2.set(true);
        readers.drive(&mut cache);
        assert_eq!(readers.reaped.get(), 1);
        assert_eq!(
            readers.starts.len(),
            1,
            "idle completion never starts a replacement"
        );
        assert!(!cache.pending());
        cache.request(PreviewKey::new(&pending(12), [80, 40]));
        cache.drive(|_, _| Err("injected spawn failure".into()));
        assert!(matches!(cache.view(), PreviewView::Failed));
        assert!(!cache.pending());
        cache.request(PreviewKey::new(&pending(13), [80, 40]));
        readers.drive(&mut cache);
        cache.shutdown();
        assert!(readers.starts[1].1.load(Ordering::Acquire));
        assert_eq!(
            readers.reaped.get(),
            2,
            "shutdown finishes the retained reader even without another UI wake"
        );
        assert!(!cache.pending());
    }

    #[test]
    fn wallpaper_card_reset_wakes_only_until_the_cancelled_preview_is_reaped() {
        let _workers = CardTestWorkers::new();
        let mut cache = PreviewCache::default();
        let mut readers = ManualReaders::default();
        cache.request(PreviewKey::new(&pending(11), [80, 40]));
        readers.drive(&mut cache);
        PREVIEW.with(|held| *held.borrow_mut() = cache);
        let mut state = desk_state();
        state.wake_after_micros = None;
        wake(&mut state);
        assert_eq!(state.wake_after_micros, Some(50_000));
        assert!(readers.starts[0].1.load(Ordering::Acquire));
        assert_eq!(
            readers.reaped.get(),
            0,
            "card reset never joins active file I/O"
        );
        readers.starts[0].2.set(true);
        state.wake_after_micros = None;
        wake(&mut state);
        assert_eq!(readers.reaped.get(), 1);
        assert_eq!(
            state.wake_after_micros, None,
            "idle wallpaper owns no timer"
        );
        PREVIEW.with(|held| {
            assert!(held.borrow().desired.is_none() && held.borrow().active.is_none())
        });
        let result = sample_preview(PathBuf::from("/not-opened"), [1, 1], &AtomicBool::new(true));
        assert!(matches!(result, Err(error) if error == "The preview was cancelled."));
    }

    fn injected_application() -> (
        Rc<TestApplicationWorker>,
        mpsc::SyncSender<ApplicationResult>,
    ) {
        CARD_TEST_APPLICATIONS.with(|held| {
            let mut held = held.borrow_mut();
            let application = held.as_mut().unwrap().last_mut().unwrap();
            (
                Rc::clone(&application.worker),
                application.sender.take().unwrap(),
            )
        })
    }

    #[test]
    fn wallpaper_apply_receipt_does_not_release_a_cancelled_worker_slot_before_thread_exit() {
        let _workers = CardTestWorkers::new();
        let mut state = desk_state();
        install(&mut state, pending(11));
        assert_eq!(answer(&mut state, 11, true), DesktopAction::None);
        let (worker, sender) = injected_application();
        sender.send(Ok(())).unwrap();
        assert_eq!(poll(&mut state), DesktopAction::None);
        assert!(
            generation_state(&state)
                .portal_wallpaper
                .as_ref()
                .unwrap()
                .applying
        );
        assert_eq!(worker.joined.get(), 0, "a receipt can precede thread exit");
        assert_eq!(
            answer(&mut state, 11, false),
            portal_refusal(11, portal::Refusal::Cancelled)
        );
        assert_eq!(poll(&mut state), DesktopAction::None);
        let mut generation = owned_generation_state(&state);
        assert_eq!(
            begin(&state, &mut generation, pending(12)),
            portal_refusal(12, portal::Refusal::Limit)
        );
        assert!(
            JOB.with(|held| held.borrow().is_some()),
            "cancellation keeps the bounded slot"
        );
        worker.finished.set(true);
        assert_eq!(
            poll(&mut state),
            DesktopAction::None,
            "a cancelled receipt never replies again"
        );
        assert_eq!(worker.joined.get(), 1);
        assert!(!JOB.with(|held| held.borrow().is_some()));
        assert_eq!(
            begin(&state, &mut generation, pending(12)),
            DesktopAction::None
        );
        write_generation_state(&mut state, generation);
        assert_eq!(poll(&mut state), DesktopAction::None);
        assert_eq!(
            generation_state(&state)
                .portal_wallpaper
                .as_ref()
                .unwrap()
                .broker_request,
            12
        );
    }

    #[test]
    fn wallpaper_shutdown_revokes_apply_before_join_and_discards_its_late_receipt() {
        let _workers = CardTestWorkers::new();
        let mut state = desk_state();
        install(&mut state, pending(11));
        answer(&mut state, 11, true);
        let (worker, sender) = injected_application();
        worker
            .claim_on_join
            .replace(JOB.with(|held| Some(held.borrow().as_ref().unwrap().permit.clone())));
        assert!(!worker.finished.get());
        drop(WallpaperLifetime);
        assert_eq!(
            worker.joined.get(),
            1,
            "teardown joins the retained active handle"
        );
        assert_eq!(
            worker.admitted_on_join.get(),
            Some(false),
            "permit cancellation precedes the join"
        );
        assert!(!JOB.with(|held| held.borrow().is_some()));
        assert!(
            sender.send(Ok(())).is_err(),
            "the old result cannot reach a later serving loop"
        );
        install(&mut state, pending(12));
        assert_eq!(poll(&mut state), DesktopAction::None);
        assert_eq!(
            generation_state(&state)
                .portal_wallpaper
                .as_ref()
                .unwrap()
                .broker_request,
            12
        );
    }

    #[test]
    fn wallpaper_finished_apply_is_joined_and_replied_once_after_publication_won() {
        let workers = CardTestWorkers::new();
        let mut state = desk_state();
        install(&mut state, pending(11));
        answer(&mut state, 11, true);
        let worker = CARD_TEST_APPLICATIONS
            .with(|held| Rc::clone(&held.borrow().as_ref().unwrap()[0].worker));
        let permit = JOB.with(|held| held.borrow().as_ref().unwrap().permit.clone());
        assert!(
            permit.claim(),
            "the existing atomic publication boundary wins first"
        );
        workers.complete(Ok(()));
        assert_eq!(
            poll(&mut state),
            portal_reply(11, portal::PolicyReply::Accepted)
        );
        assert_eq!(worker.joined.get(), 1);
        assert_eq!(poll(&mut state), DesktopAction::None);
        drop(WallpaperLifetime);
        assert_eq!(
            worker.joined.get(),
            1,
            "teardown cannot join or reply twice"
        );
    }

    #[test]
    fn wallpaper_answers_and_cancellation_keep_the_exact_request_and_owner() {
        let mut state = desk_state();
        let original = pending(11);
        install(&mut state, original.clone());
        assert_eq!(answer(&mut state, 12, false), DesktopAction::None);
        assert_eq!(
            generation_state(&state)
                .portal_wallpaper
                .as_ref()
                .unwrap()
                .broker_request,
            11
        );
        let mut generation = owned_generation_state(&state);
        remove_portal_application(&mut generation, "other", original.application_instance);
        assert!(generation.portal_wallpaper.is_some());
        let retired = remove_portal_application(
            &mut generation,
            &original.application_id,
            original.application_instance,
        );
        assert!(generation.portal_wallpaper.is_none());
        assert!(retired.iter().any(|action| matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { request: 11, .. }
        )));
        let cancelled = answer(&mut state, 11, false);
        assert!(matches!(
            cancelled,
            DesktopAction::AnswerDesktopServiceRequest { request: 11, .. }
        ));
        assert!(generation_state(&state).portal_wallpaper.is_none());
    }

    #[test]
    fn wallpaper_lock_and_request_close_revoke_uncommitted_publication() {
        for boundary in 0..3 {
            let mut state = desk_state();
            let mut applying = pending(11);
            applying.applying = true;
            install(&mut state, applying);
            let permit = CommitPermit::default();
            let (_sender, result) = mpsc::sync_channel(1);
            JOB.with(|held| {
                *held.borrow_mut() = Some(Job {
                    request: 11,
                    permit: permit.clone(),
                    result,
                    worker: None,
                })
            });
            if boundary == 0 {
                portal_service_request_closed(&mut state, 11);
            } else if boundary == 1 {
                stop_all_portal_work(&mut state, portal::Refusal::Locked);
            } else {
                answer(&mut state, 11, false);
            }
            assert!(generation_state(&state).portal_wallpaper.is_none());
            assert!(!permit.claim());
            JOB.with(|held| held.borrow_mut().take());
        }
    }

    #[test]
    fn wallpaper_late_results_and_reload_do_not_restore_old_approval() {
        let mut state = desk_state();
        let permit = CommitPermit::default();
        let (sender, result) = mpsc::sync_channel(1);
        JOB.with(|held| {
            *held.borrow_mut() = Some(Job {
                request: 11,
                permit,
                result,
                worker: None,
            })
        });
        install(&mut state, pending(12));
        sender.send(Ok(())).unwrap();
        assert_eq!(poll(&mut state), DesktopAction::None);
        assert_eq!(
            generation_state(&state)
                .portal_wallpaper
                .as_ref()
                .unwrap()
                .broker_request,
            12
        );
        let mut interrupted = pending(13);
        interrupted.applying = true;
        let restored: PortalWallpaper =
            serde_json::from_slice(&serde_json::to_vec(&interrupted).unwrap()).unwrap();
        install(&mut state, restored);
        assert!(matches!(
            poll(&mut state),
            DesktopAction::AnswerDesktopServiceRequest { request: 13, .. }
        ));
        assert!(generation_state(&state).portal_wallpaper.is_none());
    }

    #[test]
    fn wallpaper_prepared_image_belongs_to_the_actual_helper_namespace() {
        let mut model = pending(11);
        assert!(valid(&model));
        model.prepared_path = b"/proc/42/root/tmp/fixture/image.rgba".to_vec();
        assert!(!valid(&model));
        model.prepared_path = b"/proc/41/root/tmp/../fixture/image.rgba".to_vec();
        assert!(!valid(&model));
    }
}
