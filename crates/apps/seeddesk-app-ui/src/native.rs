//! GPU surfaces and frames hold a [`WindowLease`] so the underlying `wl_surface` outlives window
//! close until GPU cleanup finishes.
//! Once close is accepted, the shell retires the window's roles (leaving the screen) and all shared
//! leases stop offering native handles.

use std::{ptr::NonNull, sync::Arc};

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle, XcbDisplayHandle,
    XcbWindowHandle,
};
use smithay_client_toolkit::shell::xdg::window::Window as XdgWindow;
#[cfg(test)]
use smithay_client_toolkit::shell::xdg::window::{ClosePhase, WindowPhase};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::{protocol::wl_surface::WlSurface, Connection, Proxy};

/// A native target. Safe construction retains the actual window owner;
/// raw Wayland integration carries explicit lifetime and close obligations.
#[derive(Clone)]
pub struct WindowTarget(Target);

#[derive(Clone)]
enum Target {
    Owned(WindowLease),
    RawWayland {
        surface: WlSurface,
        connection: Connection,
    },
}

impl WindowTarget {
    /// Describe a raw Wayland surface managed outside the shared shell.
    /// Prefer a [`WindowLease`] and [`WindowTarget::from`] for owned windows.
    ///
    /// # Safety
    ///
    /// The caller must keep the surface's actual owner alive until every
    /// target clone and every GPU resource made from it has finished cleanup.
    /// The surface must belong to the given connection.
    /// The caller must also serialize closing with native operations and
    /// stop acquiring, resizing and presenting once closing is accepted.
    /// A proxy clone alone enforces neither obligation.
    #[allow(unsafe_code)]
    pub unsafe fn from_raw_wayland(connection: &Connection, surface: &WlSurface) -> Self {
        Self(Target::RawWayland {
            surface: surface.clone(),
            connection: connection.clone(),
        })
    }

    #[must_use]
    pub fn is_x11(&self) -> bool {
        matches!(&self.0, Target::Owned(WindowLease(Custody::X11(_))))
    }

    /// Whether the window still takes new frames: false once close is accepted for a shell-owned
    /// target.
    /// Raw targets (cannot detect close) and X11 windows (closed by their shell) always answer
    /// `true`.
    #[must_use]
    pub fn is_open(&self) -> bool {
        match &self.0 {
            Target::Owned(owner) => owner.is_open(),
            Target::RawWayland { .. } => true,
        }
    }

    #[must_use]
    pub fn lease(&self) -> Option<WindowLease> {
        match &self.0 {
            Target::Owned(owner) => Some(owner.clone()),
            Target::RawWayland { .. } => None,
        }
    }
}

impl From<WindowLease> for WindowTarget {
    fn from(lease: WindowLease) -> Self {
        Self(Target::Owned(lease))
    }
}

impl HasDisplayHandle for WindowTarget {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match &self.0 {
            Target::Owned(owner) => return owner.display_handle(),
            Target::RawWayland { connection, .. } => wayland_display(connection)?,
        };
        // SAFETY: both variants own the connection throughout this borrow.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

impl HasWindowHandle for WindowTarget {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_open() {
            return Err(HandleError::Unavailable);
        }
        let raw = match &self.0 {
            Target::Owned(owner) => return owner.window_handle(),
            Target::RawWayland { surface, .. } => wayland_window(surface)?,
        };
        // SAFETY: from_raw_wayland requires the actual surface owner to
        // outlive every resource made from this target.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// Send + Sync + 'static native window lease; drop only after all GPU surfaces and resources made
/// from it.
#[derive(Clone)]
pub struct WindowLease(Custody);

#[derive(Clone)]
enum Custody {
    Wayland {
        window: XdgWindow,
        // The connection outlives the window and its surface destruction.
        connection: Connection,
    },
    X11(Arc<crate::x11::Window>),
    #[cfg(test)]
    Phase(Arc<ClosePhase>),
}

impl WindowLease {
    /// A lease on an open Wayland window and its connection. Nothing once
    /// the window's close was accepted or the connection belongs to a
    /// different client: no surface is made with mismatched native handles.
    #[must_use]
    pub fn wayland(connection: &Connection, window: &XdgWindow) -> Option<Self> {
        if window.wl_surface().backend().upgrade()? != connection.backend() {
            return None;
        }
        Self::admit(Custody::Wayland {
            connection: connection.clone(),
            window: window.clone(),
        })
    }

    #[must_use]
    pub fn x11(window: Arc<crate::x11::Window>) -> Self {
        Self(Custody::X11(window))
    }

    fn admit(custody: Custody) -> Option<Self> {
        let lease = Self(custody);
        lease.is_open().then_some(lease)
    }

    /// Whether the window still takes new frames: false for every lease of
    /// it from the moment its close was accepted. An X11 window is closed by
    /// its shell, so its lease answers true.
    #[must_use]
    pub fn is_open(&self) -> bool {
        match &self.0 {
            Custody::Wayland { window, .. } => window.is_open(),
            Custody::X11(_) => true,
            #[cfg(test)]
            Custody::Phase(phase) => phase.get() == WindowPhase::Open,
        }
    }
}

impl HasDisplayHandle for WindowLease {
    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match &self.0 {
            Custody::Wayland { connection, .. } => wayland_display(connection)?,
            Custody::X11(window) => xcb_display(window)?,
            #[cfg(test)]
            Custody::Phase(_) => return Err(HandleError::NotSupported),
        };
        // SAFETY: the lease owns the connection throughout this borrow.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

impl HasWindowHandle for WindowLease {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_open() {
            return Err(HandleError::Unavailable);
        }
        let raw = match &self.0 {
            Custody::Wayland { window, .. } => wayland_window(window.wl_surface())?,
            Custody::X11(window) => xcb_window(window)?,
            #[cfg(test)]
            Custody::Phase(_) => return Err(HandleError::NotSupported),
        };
        // SAFETY: the lease holds the window itself, whose wl_surface lives
        // until its last handle is dropped, or the X11 window's owner.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

// A worker preparing a GPU presenter holds a lease, and wgpu keeps whatever
// it makes a surface from for as long as the surface.
const _: fn() = || {
    fn shareable<T: Send + Sync + 'static>() {}
    shareable::<WindowLease>();
    shareable::<WindowTarget>();
};

fn wayland_display(connection: &Connection) -> Result<RawDisplayHandle, HandleError> {
    let pointer =
        NonNull::new(connection.backend().display_ptr().cast()).ok_or(HandleError::Unavailable)?;
    Ok(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        pointer,
    )))
}

fn xcb_display(window: &crate::x11::Window) -> Result<RawDisplayHandle, HandleError> {
    let pointer =
        NonNull::new(window.connection.get_raw_xcb_connection()).ok_or(HandleError::Unavailable)?;
    let screen = window.screen as i32;
    Ok(RawDisplayHandle::Xcb(XcbDisplayHandle::new(
        Some(pointer),
        screen,
    )))
}

/// A destroyed surface's proxy names no object, which is no handle.
fn wayland_window(surface: &WlSurface) -> Result<RawWindowHandle, HandleError> {
    let pointer = NonNull::new(surface.id().as_ptr().cast()).ok_or(HandleError::Unavailable)?;
    Ok(RawWindowHandle::Wayland(WaylandWindowHandle::new(pointer)))
}

fn xcb_window(window: &crate::x11::Window) -> Result<RawWindowHandle, HandleError> {
    let id = std::num::NonZeroU32::new(window.id).ok_or(HandleError::Unavailable)?;
    let mut handle = XcbWindowHandle::new(id);
    handle.visual_id = std::num::NonZeroU32::new(window.visual);
    Ok(RawWindowHandle::Xcb(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_s_close_phase_only_moves_forward_and_retires_its_roles_once() {
        let phase = ClosePhase::new();
        assert_eq!(phase.get(), WindowPhase::Open);
        assert!(phase.begin_close(), "the accepted close moves the window");
        assert!(!phase.begin_close(), "a second close changes nothing");
        assert_eq!(phase.get(), WindowPhase::Closing);
        assert!(phase.retire(), "the first retirement destroys the roles");
        assert!(
            !phase.retire(),
            "and no later one, the last handle's included"
        );
        assert!(!phase.begin_close(), "a retired window never opens again");
        assert_eq!(phase.get(), WindowPhase::RolesRetired);

        // A window dropped without an accepted close retires once too.
        let dropped = ClosePhase::default();
        assert!(dropped.retire());
        assert!(!dropped.retire());
        assert!(!dropped.begin_close());
        assert_eq!(dropped.get(), WindowPhase::RolesRetired);
    }

    #[test]
    fn every_lease_of_a_window_sees_its_close_and_none_is_made_after_it() {
        let phase = Arc::new(ClosePhase::new());
        let first = WindowLease::admit(Custody::Phase(phase.clone())).expect("an open window");
        let copied = first.clone();
        let second = WindowLease::admit(Custody::Phase(phase.clone())).expect("asked again");
        let target = WindowTarget::from(first.clone());
        let copied_target = target.clone();
        assert!(first.is_open() && copied.is_open() && second.is_open());
        assert!(
            matches!(first.window_handle(), Err(HandleError::NotSupported)),
            "an open test window has nothing native to offer"
        );

        assert!(phase.begin_close());
        for lease in [&first, &copied, &second] {
            assert!(!lease.is_open());
            assert!(matches!(
                lease.window_handle(),
                Err(HandleError::Unavailable)
            ));
        }
        for target in [&target, &copied_target] {
            assert!(!target.is_open());
            assert!(!target.lease().expect("the actual owner").is_open());
            assert!(matches!(
                target.window_handle(),
                Err(HandleError::Unavailable)
            ));
        }
        assert!(
            WindowLease::admit(Custody::Phase(phase.clone())).is_none(),
            "no lease is made on a closing window"
        );
        assert!(phase.retire());
        assert!(!first.is_open());
        assert!(WindowLease::admit(Custody::Phase(phase)).is_none());
    }
}
