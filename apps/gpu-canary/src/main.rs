//! Probe for SeedDesk GPU checks launched via SeedTerm (unlisted, no controls). Tries GPU direct,
//! shared-memory bridge, and software fallback in order, logging the active renderer and filling
//! the window with the fixed canary color so checks can detect it regardless of path.

#![deny(unsafe_code)]

use std::time::Instant;

use seeddesk_app_gpu::{
    wgpu, FrameError, InitError, Options, PresentationPath, Presenter, ReadyFrame, SharedMemory,
};
use seeddesk_app_window::shell::{self, Application, Desk, Frame, NoFields, Target, WindowId};

/// The catalog identifier, which every line this probe writes begins with:
/// SeedDesk's GPU check reads which renderer drew from those lines.
const NAME: &str = seeddesk_app_ui::this_application_id!();
const TITLE: &str = "GPU Canary";
const CANARY: [u8; 3] = [255, 192, 74];
const INITIAL_WIDTH: i32 = 480;
const INITIAL_HEIGHT: i32 = 320;

fn main() {
    let _ = shell::Arguments::new(NAME).start();
    shell::finish(NAME, run());
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // The canary colour is what a check counts on the screen, so it is
    // content rather than interface and is never dimmed while an appearance
    // change settles.
    let window = shell::Window::new(TITLE, INITIAL_WIDTH, INITIAL_HEIGHT)
        .presented()
        .undimmed();
    shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| {
            let Some(target) = desk.target(window) else {
                return Err("the window has no surface to present to".into());
            };
            let bridge = if target.is_x11() {
                "X11 image uploads"
            } else {
                "Wayland shared memory"
            };
            // The worker that finishes a frame copied through shared memory
            // rings this bell, and the loop then shows the frame.
            let (bell, rung) = shell::calloop::ping::make_ping()?;
            desk.handle()
                .insert_source(rung, |(), (), _| {})
                .map_err(|error| error.error)?;
            let opened = Presenter::for_window(target, Options::new(TITLE).prefer_srgb(false));
            let mut gpu = say_which_renderer(opened, bridge);
            if let Some(presenter) = gpu.as_mut() {
                presenter.wake_with(move || bell.ping());
            }
            Ok(Canary { gpu })
        },
    )
}

/// Say which renderer draws, in the words SeedDesk's GPU check looks for,
/// and keep the presenter when there is one.
fn say_which_renderer(opened: Result<Presenter, InitError>, bridge: &str) -> Option<Presenter> {
    match opened {
        Ok(presenter) => {
            let info = presenter.adapter_info();
            match presenter.path() {
                PresentationPath::Direct => shell::diagnostic_line(format_args!(
                    "{NAME}: GPU rendering on {} ({:?}, {:?}); presenting directly",
                    info.name, info.device_type, info.backend
                )),
                PresentationPath::SharedMemory => shell::diagnostic_line(format_args!(
                    "{NAME}: GPU rendering on {} ({:?}, {:?}); copying completed frames through {bridge} because direct presentation is unavailable: {}",
                    info.name,
                    info.device_type,
                    info.backend,
                    presenter
                        .direct_unavailable_reason()
                        .unwrap_or("the native window exposes no Vulkan surface")
                )),
            }
            Some(presenter)
        }
        Err(error) => {
            shell::diagnostic_line(format_args!(
                "{NAME}: GPU rendering is unavailable; using software rendering: {error}"
            ));
            None
        }
    }
}

struct Canary {
    gpu: Option<Presenter>,
}

impl Application for Canary {
    type Fields<'a> = NoFields;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        fill_with_the_canary(frame.pixels());
    }

    fn present(&mut self, window: WindowId, target: &mut Target<'_, Self>) {
        if let Some(presenter) = self.gpu.as_mut() {
            match draw_on_the_gpu(presenter, target) {
                Ok(()) => return,
                Err(FrameError::Retry) => {
                    // The shell tries again: after the frame callback it
                    // commits, or, before any frame was shown, after a delay.
                    target.retry();
                    return;
                }
                Err(FrameError::Fatal(trouble)) => {
                    shell::diagnostic_line(format_args!(
                        "{NAME}: the GPU renderer stopped; continuing with software rendering: {trouble}"
                    ));
                    self.gpu = None;
                }
            }
        }
        target.paint(|frame| self.paint(window, frame));
    }

    /// A frame the card finished copying, or failed to, is shown on the
    /// next turn: the bell its worker rang woke the loop for it.
    fn poll(&mut self, desk: &mut Desk<Self>, _: Instant) {
        if self.gpu.as_mut().is_some_and(Presenter::bridge_finished) {
            desk.redraw_all();
        }
    }
}

/// Paints every pixel of an `Xrgb8888` buffer, which is blue, green, red and
/// an unused byte in memory, the canary colour.
fn fill_with_the_canary(bytes: &mut [u8]) {
    let [red, green, blue] = CANARY;
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[blue, green, red, 0xff]);
    }
}

/// Clears one GPU frame to canary and submits it via direct swapchain or async worker readback into
/// shell shared memory on a later turn, keeping the event loop unblocked so the window can close
/// meanwhile.
fn draw_on_the_gpu(
    presenter: &mut Presenter,
    target: &mut Target<'_, Canary>,
) -> Result<(), FrameError> {
    let (width, height) = target.pixels();
    if presenter.needs_shared_memory() {
        if let Some(ready) = presenter.take_ready()? {
            // A frame of a size the window has left is not shown; one of
            // the new size is drawn instead.
            if ready.fits(width, height) {
                return show(presenter, target, ready);
            }
        }
        if presenter.bridge_pending() {
            // The worker rings once the frame is done, and it is shown then.
            return Ok(());
        }
    }
    let Some(frame) = presenter.acquire(width, height)? else {
        return Err(FrameError::Retry);
    };
    let mut encoder = presenter
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(TITLE) });
    {
        let [red, green, blue] = CANARY.map(|channel| f64::from(channel) / 255.0);
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(TITLE),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: frame.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: red,
                        g: green,
                        b: blue,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    if !presenter.needs_shared_memory() {
        // Vulkan present commits the surface itself, so request the frame callback before submit.
        target.request_frame();
        return presenter.submit(frame, encoder, None);
    }
    presenter.submit_bridge(frame, encoder)
}

/// Copies a finished GPU frame into shell shared memory; declines copy failures rather than
/// displaying stale shm contents, and retains the finished frame to redraw once a shm buffer is
/// freed.
fn show(
    presenter: &mut Presenter,
    target: &mut Target<'_, Canary>,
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
mod tests {
    include!("style_gallery.rs");
    use super::{fill_with_the_canary, CANARY};

    #[test]
    fn the_software_frame_is_the_colour_a_check_looks_for() {
        let mut bytes = vec![0; 4 * 3];
        fill_with_the_canary(&mut bytes);
        let [red, green, blue] = CANARY;
        assert_eq!(bytes, [blue, green, red, 0xff].repeat(3));
        assert_eq!(
            CANARY,
            [255, 192, 74],
            "the VM layer's GPU check counts exactly this colour"
        );
    }
}
