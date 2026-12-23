//! What the host tells a module about the frame, the output and the windows.
//! Every number is finite.

use crate::{ffi, HostError, SANDBOX_WINDOW_RECT_BYTES};

/// The world's clock, in milliseconds.
#[must_use]
pub fn time_ms() -> f64 {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_time_ms() }
}

/// Milliseconds since the last step or frame; always 0 under Reduce motion.
/// Frames follow each display's own refresh rate, so motion must scale with
/// this rather than count frames.
#[must_use]
pub fn dt_ms() -> f32 {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_dt_ms() }
}

#[must_use]
pub fn frame_seq() -> u64 {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_frame_seq() as u64 }
}

/// The pointer, in logical pixels.
#[must_use]
pub fn pointer_pos() -> [f32; 2] {
    // SAFETY: takes no pointer.
    unsafe { [ffi::host_pointer_x(), ffi::host_pointer_y()] }
}

#[must_use]
pub fn pointer_vel() -> [f32; 2] {
    // SAFETY: takes no pointer.
    unsafe { [ffi::host_pointer_vx(), ffi::host_pointer_vy()] }
}

/// The output's size in logical pixels.
#[must_use]
pub fn viewport_size() -> [f32; 2] {
    // SAFETY: takes no pointer.
    unsafe { [ffi::host_viewport_w(), ffi::host_viewport_h()] }
}

/// Where the output's top left corner lies in the session: subtract it from a
/// session position, such as a window's, to draw there. World modules only,
/// and zero outside `world_render_output`.
#[must_use]
pub fn viewport_origin() -> [f32; 2] {
    // SAFETY: takes no pointer.
    unsafe { [ffi::host_viewport_x(), ffi::host_viewport_y()] }
}

/// Device pixels per logical pixel; always above 0.
#[must_use]
pub fn scale_factor() -> f32 {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_scale_factor() }
}

/// The person's accessibility settings. The host enforces them whatever a
/// module draws; reading them lets a theme choose a good still picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accessibility {
    pub reduce_motion: bool,
    pub high_contrast: bool,
    pub screen_effects_off: bool,
}

#[must_use]
pub fn accessibility() -> Accessibility {
    // SAFETY: takes no pointer.
    unsafe {
        Accessibility {
            reduce_motion: ffi::host_reduce_motion() != 0,
            high_contrast: ffi::host_high_contrast() != 0,
            screen_effects_off: ffi::host_screen_effects_off() != 0,
        }
    }
}

/// One open window: where it is, and nothing about what it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnonymizedWindowRect {
    /// A number the host made up, stable while the window is open.
    pub id: u64,
    /// `[x, y, width, height]` in the session's logical coordinates.
    pub rect: [f32; 4],
    pub focused: bool,
}

impl AnonymizedWindowRect {
    /// Reads the little-endian record `host_window_rect` writes.
    #[must_use]
    pub fn from_wire_bytes(bytes: &[u8; SANDBOX_WINDOW_RECT_BYTES]) -> Self {
        let word = |at: usize| [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        let low = u64::from(u32::from_le_bytes(word(0)));
        let high = u64::from(u32::from_le_bytes(word(4)));
        Self {
            id: high << 32 | low,
            rect: core::array::from_fn(|slot| f32::from_le_bytes(word(8 + slot * 4))),
            focused: u32::from_le_bytes(word(24)) != 0,
        }
    }

    #[must_use]
    pub fn to_wire_bytes(&self) -> [u8; SANDBOX_WINDOW_RECT_BYTES] {
        let mut bytes = [0; SANDBOX_WINDOW_RECT_BYTES];
        bytes[0..8].copy_from_slice(&self.id.to_le_bytes());
        for (slot, value) in self.rect.iter().enumerate() {
            let at = 8 + slot * 4;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[24..28].copy_from_slice(&u32::from(self.focused).to_le_bytes());
        bytes
    }
}

/// How many windows a world may see: 0 unless the person allows it.
#[must_use]
pub fn window_count() -> usize {
    // SAFETY: takes no pointer.
    unsafe { ffi::host_window_count() as usize }
}

/// The window at `index`, at most [`window_count`].
pub fn window_rect(index: usize) -> Result<AnonymizedWindowRect, HostError> {
    let index = u32::try_from(index).map_err(|_| HostError::OutOfRange)?;
    let mut bytes = [0; SANDBOX_WINDOW_RECT_BYTES];
    // SAFETY: the host writes `SANDBOX_WINDOW_RECT_BYTES` bytes, the array's size.
    HostError::check(unsafe { ffi::host_window_rect(index, bytes.as_mut_ptr()) })?;
    Ok(AnonymizedWindowRect::from_wire_bytes(&bytes))
}

/// Every window a world may see.
pub fn windows() -> impl Iterator<Item = AnonymizedWindowRect> {
    (0..window_count()).map_while(|index| window_rect(index).ok())
}
