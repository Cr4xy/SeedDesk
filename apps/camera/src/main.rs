//! Camera: the live picture of this computer's camera in one small window.
//!
//! It is a mirror before a call, and the inset a screen recording shows the
//! person in: the desktop opens it in a corner of what is being recorded,
//! keeps it above other windows on every desktop, never gives it the
//! keyboard, and moves it itself, so this window answers no key and no press.
//! The picture comes through SeedDesk's Camera portal, so the desktop's own
//! consent question decides whether it may be shown ([`portal`]); it is
//! converted on PipeWire's thread by the shared consumer and drawn here on the
//! GPU, or in software where there is none ([`view`]).

#![deny(unsafe_code)]

mod inspect;
mod portal;
mod view;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use seeddesk_app_drawing::text::Text;
use seeddesk_app_gpu::layer::{Area, Image, Layers, Painted};
use seeddesk_app_gpu::{wgpu, FrameError, Options, Presenter, ReadyFrame, SharedMemory};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_window::shell::{self, Application, Desk, Frame, NoFields, Target, WindowId};
use seeddesk_pipewire::camera::{Frame as Picture, Status};

use crate::portal::{Event, Pictures};
use crate::view::State;

const NAME: &str = seeddesk_app_ui::this_application_id!();
const TITLE: &str = "Camera";
/// The size the window opens at on its own: the 8:9 portrait the desktop's
/// recording inset uses.
const INITIAL_WIDTH: i32 = 240;
const INITIAL_HEIGHT: i32 = 270;
/// The smallest the desktop makes the inset, with room to spare.
const MINIMUM_WIDTH: u32 = 120;
const MINIMUM_HEIGHT: u32 = 135;

fn main() {
    let _ = shell::Arguments::new(NAME).start();
    if let Err(reason) = seeddesk_app_services::private_bus::enter(TITLE) {
        eprintln!("{NAME}: {reason}");
    }
    shell::finish(NAME, run());
}

fn window() -> shell::Window {
    shell::Window::new(TITLE, INITIAL_WIDTH, INITIAL_HEIGHT)
        .minimum(MINIMUM_WIDTH, MINIMUM_HEIGHT)
        .presented()
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    shell::run(
        seeddesk_app_ui::this_application!(),
        window(),
        |desk, window| {
            // The portal's worker, the camera's thread and the presenter's
            // bridge all ring this one bell, and the loop then looks.
            let (bell, rung) = shell::calloop::ping::make_ping()?;
            desk.handle()
                .insert_source(rung, |(), (), _| {})
                .map_err(|error| error.error)?;
            let gpu = desk.target(window).and_then(|target| {
                match Presenter::for_window(target, Options::new(TITLE).prefer_srgb(false)) {
                    Ok(mut presenter) => {
                        let bridge = bell.clone();
                        presenter.wake_with(move || bridge.ping());
                        Some(Gpu::new(presenter))
                    }
                    Err(error) => {
                        shell::diagnostic_line(format_args!(
                            "{NAME}: GPU rendering is unavailable; drawing in software: {error}"
                        ));
                        None
                    }
                }
            });
            let (events, stop) = portal::start(move || bell.ping());
            Ok(CameraWindow::new(window, Text::new()?, events, stop, gpu))
        },
    )
}

struct Gpu {
    presenter: Presenter,
    layers: Layers,
    painted: Painted,
}

impl Gpu {
    fn new(presenter: Presenter) -> Self {
        let layers = Layers::new(presenter.device(), presenter.format());
        Self {
            presenter,
            layers,
            painted: Painted::new(),
        }
    }
}

struct CameraWindow {
    window: WindowId,
    text: Text,
    events: mpsc::Receiver<Event>,
    /// Set when the window closes, which ends the portal worker's hold.
    stop: Arc<AtomicBool>,
    pictures: Option<Box<dyn Pictures>>,
    state: State,
    /// The newest picture, kept for every frame until another replaces it.
    picture: Option<Picture>,
    fresh: bool,
    gpu: Option<Gpu>,
}

impl CameraWindow {
    fn new(
        window: WindowId,
        text: Text,
        events: mpsc::Receiver<Event>,
        stop: Arc<AtomicBool>,
        gpu: Option<Gpu>,
    ) -> Self {
        Self {
            window,
            text,
            events,
            stop,
            pictures: None,
            state: State::Asking,
            picture: None,
            fresh: false,
            gpu,
        }
    }

    /// Takes whatever the portal worker and the camera have said since the
    /// last look; answers whether the window has to be drawn again.
    fn look(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Opened(pictures) => {
                    self.pictures = Some(pictures);
                    self.state = State::Starting;
                }
                Event::Ended(state) => {
                    self.pictures = None;
                    self.state = state;
                }
            }
            changed = true;
        }
        let Some(pictures) = &self.pictures else {
            return changed;
        };
        let (status, picture) = pictures.take();
        let state = match status {
            Status::Starting => State::Starting,
            Status::Showing => State::Showing,
            Status::NoCamera => State::NoCamera,
            Status::Stopped(reason) => {
                if self.state != State::Stopped {
                    eprintln!("{NAME}: {reason}");
                }
                State::Stopped
            }
        };
        if let Some(picture) = picture {
            if let Some(old) = self.picture.replace(picture) {
                pictures.recycle(old);
            }
            self.fresh = true;
            changed = true;
        }
        if state != self.state {
            self.state = state;
            changed = true;
        }
        changed
    }

    fn showing(&self) -> Option<&Picture> {
        self.picture
            .as_ref()
            .filter(|_| self.state == State::Showing)
    }
}

impl Application for CameraWindow {
    type Fields<'a> = NoFields;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        view::paint(frame, self.showing(), self.state, &self.text);
    }

    fn present(&mut self, window: WindowId, target: &mut Target<'_, Self>) {
        if self.showing().is_some() {
            if let Some(mut gpu) = self.gpu.take() {
                match draw_on_the_gpu(&mut gpu, self, target) {
                    Ok(()) => {
                        self.gpu = Some(gpu);
                        return;
                    }
                    Err(FrameError::Retry) => {
                        self.gpu = Some(gpu);
                        target.retry();
                        return;
                    }
                    Err(FrameError::Fatal(trouble)) => shell::diagnostic_line(format_args!(
                        "{NAME}: the GPU renderer stopped; continuing in software: {trouble}"
                    )),
                }
            }
        }
        target.paint(|frame| self.paint(window, frame));
    }

    fn poll(&mut self, desk: &mut Desk<Self>, _: Instant) {
        let bridged = self
            .gpu
            .as_mut()
            .is_some_and(|gpu| gpu.presenter.bridge_finished());
        if self.look() || bridged {
            desk.redraw(self.window);
        }
    }

    // The last window's close is answered here: the shell runs neither
    // `window_closed` nor, until the process really ends, `closing` for it.
    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.stop.store(true, Ordering::Release);
        desk.close(window);
    }

    fn window_closed(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.stop.store(true, Ordering::Release);
    }

    fn closing(&mut self, _: &mut Desk<Self>) {
        self.stop.store(true, Ordering::Release);
    }

    fn inspect(
        &mut self,
        desk: &Desk<Self>,
        window: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::payload(self, desk.size(window), x, y)
    }

    fn inventory(
        &mut self,
        desk: &Desk<Self>,
        window: WindowId,
        max_nodes: u32,
    ) -> impl InventoryAnswer {
        inspect::inventory(self, desk.size(window), max_nodes)
    }
}

/// Draws the newest picture cropped and scaled to fill the window on the GPU: presents straight
/// from the swapchain,
/// or reads back via the presenter's worker into the shell's shared memory when direct presentation
/// is unavailable.
fn draw_on_the_gpu(
    gpu: &mut Gpu,
    camera: &mut CameraWindow,
    target: &mut Target<'_, CameraWindow>,
) -> Result<(), FrameError> {
    let (width, height) = target.pixels();
    if gpu.presenter.needs_shared_memory() {
        if let Some(ready) = gpu.presenter.take_ready()? {
            if ready.fits(width, height) {
                return show(&mut gpu.presenter, target, ready);
            }
        }
        if gpu.presenter.bridge_pending() {
            return Ok(());
        }
    }
    let Some(picture) = camera.picture.as_ref() else {
        return Err(FrameError::Retry);
    };
    let crop = view::cover((picture.width, picture.height), (width, height));
    let (crop_width, crop_height) = (crop.width as u32, crop.height as u32);
    if camera.fresh || gpu.painted.needs_whole(crop_width, crop_height) {
        let stride = picture.width as usize * 4;
        let start = crop.y as usize * stride + crop.x as usize * 4;
        gpu.painted.upload(
            &gpu.layers,
            gpu.presenter.device(),
            gpu.presenter.queue(),
            Image {
                bytes: picture.pixels.get(start..).unwrap_or_default(),
                stride: stride as u32,
                width: crop_width,
                height: crop_height,
            },
            Area::whole(crop_width, crop_height),
        )?;
        camera.fresh = false;
    }
    let Some(frame) = gpu.presenter.acquire(width, height)? else {
        return Err(FrameError::Retry);
    };
    let mut encoder = gpu
        .presenter
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(TITLE) });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(TITLE),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: frame.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(layer) = gpu.painted.layer() {
            gpu.layers.lay(&mut pass, layer, Area::whole(width, height));
        }
    }
    if !gpu.presenter.needs_shared_memory() {
        // Vulkan's present commits the surface itself, so the frame callback
        // and the scale the frame is drawn at go into that commit first.
        target.request_frame();
        return gpu.presenter.submit(frame, encoder, None);
    }
    gpu.presenter.submit_bridge(frame, encoder)
}

/// Copies a frame the card finished into the shell's shared memory; one that
/// finds no free shared memory is kept and shown on a later turn.
fn show(
    presenter: &mut Presenter,
    target: &mut Target<'_, CameraWindow>,
    ready: ReadyFrame,
) -> Result<(), FrameError> {
    let mut copied = Ok(());
    let painted = target.paint_if(|canvas| {
        let stride = canvas.width() as usize * 4;
        copied = ready.copy_to(SharedMemory::new(canvas.pixels(), stride));
        copied.is_ok()
    });
    copied?;
    if !painted {
        presenter.keep_ready(ready);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
