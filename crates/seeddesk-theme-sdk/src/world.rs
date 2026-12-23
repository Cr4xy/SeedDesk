//! When a world runs next, and the exports the host calls.

use crate::{ffi, MAX_NEXT_WAKE_MS};

/// Asks for the next step in `delay_ms`, at most [`MAX_NEXT_WAKE_MS`], or
/// sooner if an event comes; 0 means with the next frame of any display. Only
/// `world_step` may ask, and a step that does not ask leaves the world idle.
pub fn set_next_wake_ms(delay_ms: u32) {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_set_next_wake_ms(delay_ms.min(MAX_NEXT_WAKE_MS) as i32) }
}

/// Sleeps until the next event, taking back what this step asked for.
pub fn set_idle() {
    // SAFETY: takes no pointer. `u32::MAX` is the interface's word for idle.
    unsafe { ffi::host_set_next_wake_ms(u32::MAX as i32) }
}

/// Declares a world module's exports.
///
/// `step` is a `fn()`, `render` a `fn(output_id: u32)` and `bend`, which may
/// be left out, a `fn(&WindowLatticeRequest) -> LatticeAnswer`. The exports
/// carry their names only in WebAssembly; natively they are ordinary functions
/// a test hands to [`mock::MockHost`](crate::mock::MockHost).
///
/// ```
/// use seeddesk_theme_sdk::{emit_rect, viewport_size, DecorationLayer, Rect};
///
/// fn step() {}
///
/// fn render(_output_id: u32) {
///     let [width, height] = viewport_size();
///     let sky = [0.1, 0.2, 0.4, 1.0];
///     emit_rect(DecorationLayer::Background, Rect::new(0.0, 0.0, width, height), sky);
/// }
///
/// seeddesk_theme_sdk::export_world!(step: step, render: render);
/// # fn main() { world_step(); world_render_output(0); }
/// ```
#[macro_export]
macro_rules! export_world {
    (step: $step:path, render: $render:path $(, bend: $bend:path)? $(,)?) => {
        #[cfg_attr(target_arch = "wasm32", unsafe(no_mangle))]
        pub extern "C" fn world_step() {
            $step();
        }

        #[cfg_attr(target_arch = "wasm32", unsafe(no_mangle))]
        pub extern "C" fn world_render_output(output_id: u32) {
            $render(output_id);
        }

        $(
            #[cfg_attr(target_arch = "wasm32", unsafe(no_mangle))]
            pub extern "C" fn eval_window_lattice(
                window_id_hash: u32,
                mode: u32,
                progress: f32,
                width: f32,
                height: f32,
                cols: u32,
                rows: u32,
            ) -> i32 {
                let request = $crate::WindowLatticeRequest::from_wire(
                    window_id_hash, mode, progress, width, height, cols, rows,
                );
                let answer = match request {
                    Some(request) => $bend(&request),
                    None => $crate::LatticeAnswer::FLAT,
                };
                answer.into_raw()
            }
        )?
    };
}

/// Declares what a panic does in a `#![no_std]` module, which has to say so:
/// the module stops, as it does when it runs out of fuel. Its message goes
/// nowhere, so nothing of it is compiled in. Outside WebAssembly this declares
/// nothing.
#[macro_export]
macro_rules! trap_on_panic {
    () => {
        #[cfg(target_arch = "wasm32")]
        #[panic_handler]
        fn trap_on_panic(_: &::core::panic::PanicInfo) -> ! {
            ::core::arch::wasm32::unreachable()
        }
    };
}
