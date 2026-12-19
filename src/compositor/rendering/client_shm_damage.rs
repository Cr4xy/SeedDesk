//! What a `wl_shm` client's commits changed, for the render daemon's copies of
//! its pixels ([`super::daemon_host::ClientShmCommit`]).

use seeddesk_core::pixel_region::PixelRect;
use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::{DamageSnapshot, RendererSurfaceState};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource as _;
use smithay::utils::{Buffer as BufferCoordinates, Transform};
use smithay::xwayland::XWaylandClientData;

/// Whether surface damage reaches every buffer pixel it means: not told apart
/// in a rotated or flipped buffer, nor in one whose size is no whole number of
/// logical pixels.
fn damage_maps_exactly(state: &RendererSurfaceState) -> bool {
    let scale = state.buffer_scale();
    state.buffer_transform() == Transform::Normal
        && state.buffer_size().is_some_and(|logical| {
            state.buffer().and_then(|buffer| buffer_dimensions(buffer))
                == Some(logical.to_buffer(scale, Transform::Normal))
        })
}

pub(in crate::compositor) struct ClientShmDamage {
    /// Smithay has scaled, cropped and clamped surface damage to the buffer;
    /// it keeps the last few commits.
    history: DamageSnapshot<i32, BufferCoordinates>,
    exact: bool,
}

impl ClientShmDamage {
    pub(in crate::compositor) fn of(surface: &WlSurface, state: &RendererSurfaceState) -> Self {
        // An X server measuring in device pixels has its damage rounded to
        // logical ones on the way in, which can leave a pixel out.
        let device_pixels = surface.client().is_some_and(|client| {
            client
                .get_data::<XWaylandClientData>()
                .is_some_and(|data| data.compositor_state.client_scale() != 1.0)
        });
        Self {
            history: state.damage(),
            exact: !device_pixels && damage_maps_exactly(state),
        }
    }

    pub(in crate::compositor) fn since(&self, commit: u64) -> Option<Vec<PixelRect>> {
        if !self.exact {
            return None;
        }
        let commit = usize::try_from(commit).ok()?;
        let damage = self.history.damage_since(Some(commit.into()))?;
        damage
            .iter()
            .map(|rect| {
                Some(PixelRect::new(
                    u32::try_from(rect.loc.x).ok()?,
                    u32::try_from(rect.loc.y).ok()?,
                    u32::try_from(rect.size.w).ok()?,
                    u32::try_from(rect.size.h).ok()?,
                ))
            })
            .collect()
    }
}
