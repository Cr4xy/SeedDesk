//! Optional hardware rendering backed by `seeddesk-mutator-paint`.
//! Adds the Wayland surface handle bridge while keeping `seeddesk-mutator-paint`
//! free of Wayland/SCTK dependencies.

pub(crate) use seeddesk_mutator_paint::gpu::*;

use anyhow::Result;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle,
};
use std::ptr::NonNull;
use wayland_client::{protocol::wl_surface::WlSurface, Connection, Proxy};

#[derive(Clone)]
struct WindowTarget {
    surface: WlSurface,
    connection: Connection,
}

impl HasDisplayHandle for WindowTarget {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.connection.backend().display_ptr().cast())
            .ok_or(HandleError::Unavailable)?;
        // SAFETY: the connection owns this display for the returned borrow.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(ptr)))
        })
    }
}

impl HasWindowHandle for WindowTarget {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let ptr =
            NonNull::new(self.surface.id().as_ptr().cast()).ok_or(HandleError::Unavailable)?;
        // SAFETY: the surface proxy and connection outlive the returned borrow.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr)))
        })
    }
}

pub(crate) fn new_renderer(connection: &Connection, surface: &WlSurface) -> Result<Renderer> {
    Renderer::new_with_target(WindowTarget {
        surface: surface.clone(),
        connection: connection.clone(),
    })
}

#[cfg(test)]
pub(crate) fn test_connect_renderer(
    connection: &Connection,
    surface: &WlSurface,
) -> Result<Renderer> {
    Renderer::test_connect_with_target(WindowTarget {
        surface: surface.clone(),
        connection: connection.clone(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) use seeddesk_mutator_paint::gpu::oracle;
}
