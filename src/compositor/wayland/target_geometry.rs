//! Current-owner geometry observations. No text, control inventories or timer
//! enters this path. Placement uses the same fitted surface transform as draw
//! and hit testing, and a hidden/offscreen target is never moved onto a screen.
use super::*;
use crate::desktop_protocol::{DesktopTargetGeometry, TargetGeometry};
use smithay::wayland::text_input::TextInputSeat;

fn intersection(area: Rect, clip: Rect) -> Option<Rect> {
    let x = area.x.max(clip.x);
    let y = area.y.max(clip.y);
    let right =
        (i64::from(area.x) + i64::from(area.width)).min(i64::from(clip.x) + i64::from(clip.width));
    let bottom = (i64::from(area.y) + i64::from(area.height))
        .min(i64::from(clip.y) + i64::from(clip.height));
    (right > i64::from(x) && bottom > i64::from(y)).then(|| Rect {
        x,
        y,
        width: (right - i64::from(x)) as i32,
        height: (bottom - i64::from(y)) as i32,
    })
}

impl WaylandState {
    /// Disabling geometry leaves only the two privacy decisions. They are
    /// needed to withdraw desktop decorations on the first private frame.
    pub(super) fn observed_target_geometry(&self) -> DesktopTargetGeometry {
        if self.desktop_appearance.observe_target_geometry {
            return self.target_geometry_now();
        }
        self.input_protection()
    }

    fn input_protection(&self) -> DesktopTargetGeometry {
        let focused_window_sensitive = self
            .focused_window
            .and_then(|id| self.windows.iter().find(|window| window.id == id))
            .is_some_and(WindowRecord::shows_sensitive_input);
        let focused_caret_sensitive =
            self.sensitive_input_surface().is_some() || focused_window_sensitive;
        let caret_sensitive =
            focused_caret_sensitive || self.windows.iter().any(WindowRecord::shows_sensitive_input);
        let host_card_shown = self.presented_card_windows().next().is_some();
        // Where the protected windows stand, so the desktop pauses its own
        // decorations only on the displays they reach; too many to tell is
        // told as none, which the desktop takes as every display.
        let mut private_areas = Vec::new();
        if caret_sensitive || host_card_shown {
            private_areas = self
                .window_snapshots()
                .into_iter()
                .filter(|window| window.private_input)
                .flat_map(|window| {
                    std::iter::once(window.outer_rectangle)
                        .chain(window.popups.into_iter().map(|popup| popup.rectangle))
                })
                .collect();
            if private_areas.len() > crate::desktop_protocol::MAX_PRIVATE_AREAS {
                private_areas.clear();
            }
        }
        DesktopTargetGeometry {
            caret_sensitive,
            focused_caret_sensitive,
            host_card_shown,
            private_areas,
            ..DesktopTargetGeometry::default()
        }
    }

    /// Where the focused window's focus and text caret are on the screen,
    /// whether or not the desktop asked to follow them: what a recording
    /// says of every frame.
    pub(in crate::compositor) fn target_geometry_now(&self) -> DesktopTargetGeometry {
        let mut result = self.input_protection();
        let Some(focused) = self.keyboard.current_focus() else {
            return result;
        };
        let Some(window) = self
            .focused_window
            .and_then(|id| self.windows.iter().find(|window| window.id == id))
        else {
            return result;
        };
        if self.window_client_is_controlled(window.id) {
            return result;
        }
        let Some(surface) = window.surface() else {
            return result;
        };
        let focused_root = root_surface(focused.surface());
        let popup = window_popup_offsets(&surface)
            .into_iter()
            .find(|(popup, _)| *popup == focused_root);
        if focused_root != surface && popup.is_none() {
            return result;
        }
        result.window = Some(window.id);
        if let Some((revision, geometry)) = self.observed_focus_geometry(&surface) {
            result.revision = revision;
            result.target = (!geometry.target.is_empty()).then_some(geometry.target);
            result.focus = if geometry.offscreen {
                TargetGeometry::Offscreen
            } else if let Some(rectangle) = geometry.rectangle {
                self.place_target_geometry(window, rectangle, (0, 0).into(), true)
            } else {
                TargetGeometry::Unavailable
            };
        }
        let caret = self.seat.text_input().active_cursor_rectangle();
        // An X11 program's field is stated by its server's bridge, in desktop
        // coordinates, while the keyboard is on one of that server's windows.
        if let Some((_, rectangle)) = caret.clone().filter(|(owner, _)| {
            owner != focused.surface()
                && self.x_text_input_bridge(focused.surface()).as_ref() == Some(owner)
        }) {
            result.caret = self.place_bridge_caret(window, rectangle);
            return result;
        }
        if let Some((owner, rectangle)) = caret.filter(|(owner, _)| owner == focused.surface()) {
            let Some(subsurface) = subsurface_offset_for_geometry(&owner) else {
                return result;
            };
            let extra = popup.map_or(SmithayPoint::from((0, 0)), |(_, offset)| offset);
            let (Some(x), Some(y)) = (
                extra.x.checked_add(subsurface.x),
                extra.y.checked_add(subsurface.y),
            ) else {
                return result;
            };
            let offset = SmithayPoint::from((x, y));
            result.caret = self.place_target_geometry(
                window,
                seeddesk_ui::composition::CursorRectangle {
                    x: rectangle.loc.x,
                    y: rectangle.loc.y,
                    width: rectangle.size.w,
                    height: rectangle.size.h,
                },
                offset,
                focused_root == surface,
            );
        }
        result
    }

    /// Only the committed field of the keyboard recipient counts. XIM
    /// supplies no secrecy signal, so protect every active bridge field,
    /// on its real window rather than the invisible bridge surface.
    pub(super) fn sensitive_input_surface(&self) -> Option<WlSurface> {
        use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
            ContentHint, ContentPurpose,
        };
        let (field, hint, purpose) = self.seat.text_input().active_content_type()?;
        let focused = self.keyboard.current_focus()?;
        let surface = focused.surface();
        let private = if field == *surface {
            hint.intersects(ContentHint::SensitiveData | ContentHint::HiddenText)
                || matches!(purpose, ContentPurpose::Password | ContentPurpose::Pin)
        } else {
            self.x_text_input_bridge(surface).as_ref() == Some(&field)
        };
        private.then(|| surface.clone())
    }

    /// An X11 program's text cursor, which its bridge states in desktop
    /// coordinates: where it stands within the window's own picture and on a
    /// display, or offscreen.
    fn place_bridge_caret(
        &self,
        window: &WindowRecord,
        rectangle: SmithayRectangle<i32, Logical>,
    ) -> TargetGeometry {
        if rectangle.size.w < 0 || rectangle.size.h <= 0 {
            return TargetGeometry::Unavailable;
        }
        let width = rectangle.size.w.max(1);
        if rectangle.loc.x.checked_add(width).is_none()
            || rectangle.loc.y.checked_add(rectangle.size.h).is_none()
        {
            return TargetGeometry::Unavailable;
        }
        if !window.presented() {
            return TargetGeometry::Offscreen;
        }
        let area = Rect {
            x: rectangle.loc.x,
            y: rectangle.loc.y,
            width,
            height: rectangle.size.h,
        };
        let Some(area) = intersection(area, window.client_rectangle()) else {
            return TargetGeometry::Offscreen;
        };
        if !self
            .desktop_outputs
            .iter()
            .any(|output| intersection(area, *output).is_some())
        {
            return TargetGeometry::Offscreen;
        }
        TargetGeometry::Rectangle { rectangle: area }
    }

    fn place_target_geometry(
        &self,
        window: &WindowRecord,
        rectangle: seeddesk_ui::composition::CursorRectangle,
        offset: SmithayPoint<i32, Logical>,
        clip_client: bool,
    ) -> TargetGeometry {
        if rectangle.width < 0 || rectangle.height <= 0 {
            return TargetGeometry::Unavailable;
        }
        let Some(x) = rectangle.x.checked_add(offset.x) else {
            return TargetGeometry::Unavailable;
        };
        let Some(y) = rectangle.y.checked_add(offset.y) else {
            return TargetGeometry::Unavailable;
        };
        let width = rectangle.width.max(1);
        if x.checked_add(width).is_none() || y.checked_add(rectangle.height).is_none() {
            return TargetGeometry::Unavailable;
        }
        if !window.presented() {
            return TargetGeometry::Offscreen;
        }
        let area = window.placement().covering_rectangle(SmithayRectangle::new(
            (x, y).into(),
            (width, rectangle.height).into(),
        ));
        let area = if clip_client {
            let clip = window.content_picture().map_or_else(
                || window.client_rectangle(),
                |picture| picture.inner_rectangle(),
            );
            let Some(area) = intersection(area, clip) else {
                return TargetGeometry::Offscreen;
            };
            area
        } else {
            area
        };
        let area = if let Some(visual) = self
            .desktop_appearance
            .gpu_scene
            .windows
            .iter()
            .find(|visual| visual.window == window.id)
        {
            if visual.opacity == 0 {
                return TargetGeometry::Offscreen;
            }
            let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
            let transform = |value: f64, axis: usize| {
                let pivot = f64::from(visual.pivot[axis]) / unit;
                (value - pivot) * f64::from(visual.scale[axis]) / 1000.0
                    + pivot
                    + f64::from(visual.translation[axis]) / unit
            };
            let x = transform(f64::from(area.x), 0).floor();
            let y = transform(f64::from(area.y), 1).floor();
            let right = transform(f64::from(area.x) + f64::from(area.width), 0).ceil();
            let bottom = transform(f64::from(area.y) + f64::from(area.height), 1).ceil();
            Rect {
                x: x as i32,
                y: y as i32,
                width: (right - x) as i32,
                height: (bottom - y) as i32,
            }
        } else {
            area
        };
        if area.width <= 0
            || area.height <= 0
            || area.x.checked_add(area.width).is_none()
            || area.y.checked_add(area.height).is_none()
        {
            return TargetGeometry::Unavailable;
        }
        if !self
            .desktop_outputs
            .iter()
            .any(|output| intersection(area, *output).is_some())
        {
            return TargetGeometry::Offscreen;
        }
        TargetGeometry::Rectangle { rectangle: area }
    }
}

/// Same subsurface origin used by native popup placement; accumulated only
/// along the current owning surface's ancestor chain.
fn subsurface_offset_for_geometry(surface: &WlSurface) -> Option<SmithayPoint<i32, Logical>> {
    let mut offset: SmithayPoint<i32, Logical> = SmithayPoint::from((0, 0));
    let mut current = surface.clone();
    while let Some(parent) = compositor::get_parent(&current) {
        let local = compositor::with_states(&current, |states| {
            states
                .cached_state
                .get::<smithay::wayland::compositor::SubsurfaceCachedState>()
                .current()
                .location
        });
        offset = (
            offset.x.checked_add(local.x)?,
            offset.y.checked_add(local.y)?,
        )
            .into();
        current = parent;
    }
    Some(offset)
}

impl Runtime {
    /// Coalesce all native requests in one dispatch/loop turn. Only a changed
    /// current-owner fact buys a generation exchange; it never retires input.
    pub(super) fn forward_target_geometry_change(&mut self) {
        self.wayland.synchronize_target_geometry_observers();
        let geometry = self.wayland.observed_target_geometry();
        if self.wayland.last_target_geometry.as_ref() == Some(&geometry) {
            return;
        }
        self.wayland.last_target_geometry = Some(geometry);
        if self.desktop_restored {
            self.dispatch_desktop_event(DesktopEvent::TargetGeometryChanged);
        }
    }
}
