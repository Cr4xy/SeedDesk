//! X11 native resources. The application shell owns event dispatch.

use std::{
    error::Error,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub use crate::x11_selection::{DragSource, Selections};
pub use x11rb;
pub use x11rb::xcb_ffi::XCBConnection;
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::xfixes::ConnectionExt as _,
    protocol::xproto::*,
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, WM_TAKE_FOCUS,
        _NET_WM_NAME, _NET_WM_PID, _NET_WM_USER_TIME, UTF8_STRING,
        _NET_WM_STATE, _NET_WM_STATE_MAXIMIZED_VERT, _NET_WM_STATE_MAXIMIZED_HORZ,
        CLIPBOARD, TARGETS, TIMESTAMP, INCR, MULTIPLE, ATOM_PAIR,
        _SEEDDESK_SELECTION,
        XdndAware, XdndEnter, XdndPosition, XdndStatus, XdndLeave,
        XdndDrop, XdndFinished, XdndSelection, XdndTypeList,
        XdndActionCopy, XdndActionMove, XdndActionAsk, XdndProxy,
    }
}

/// Native window resources kept alive by the shell and any GPU surface.
pub struct Window {
    pub connection: Arc<XCBConnection>,
    pub screen: usize,
    pub id: u32,
    pub visual: u32,
    gc: u32,
    alive: AtomicBool,
    depth: u8,
    colormap: Option<u32>,
    alpha: u32,
    bits: u8,
    pad: u8,
    masks: [u32; 3],
    little_endian: bool,
    name_atom: u32,
    utf8_atom: u32,
    wm_state_atom: u32,
    maximized_vert_atom: u32,
    maximized_horz_atom: u32,
}

struct Spec<'a> {
    app_id: &'a str,
    title: &'a str,
    size: (i32, i32),
    minimum: Option<(u32, u32)>,
    maximized: bool,
    icon: bool,
}

impl Window {
    pub fn new(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: &Atoms,
        app_id: &str,
        title: &str,
        size: (i32, i32),
        minimum: Option<(u32, u32)>,
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        Self::create(
            connection,
            screen,
            atoms,
            Spec {
                app_id,
                title,
                size,
                minimum,
                maximized: false,
                icon: false,
            },
        )
    }

    pub fn new_maximized(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: &Atoms,
        app_id: &str,
        title: &str,
        size: (i32, i32),
        minimum: Option<(u32, u32)>,
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        Self::create(
            connection,
            screen,
            atoms,
            Spec {
                app_id,
                title,
                size,
                minimum,
                maximized: true,
                icon: false,
            },
        )
    }

    /// An input-transparent drag image. Without XFixes, omit the image so it
    /// never hides the actual drop target from pointer queries.
    pub fn drag_icon(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: &Atoms,
        size: (i32, i32),
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        if connection
            .extension_information(x11rb::protocol::xfixes::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Err("drag images need XFixes input shapes".into());
        }
        connection.xfixes_query_version(5, 0)?.reply()?;
        Self::create(
            connection,
            screen,
            atoms,
            Spec {
                app_id: "seeddesk-drag",
                title: "",
                size,
                minimum: None,
                maximized: false,
                icon: true,
            },
        )
    }

    fn create(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: &Atoms,
        spec: Spec<'_>,
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        let Spec {
            app_id,
            title,
            size,
            minimum,
            maximized,
            icon,
        } = spec;
        let root = &connection.setup().roots[screen];
        let argb = icon
            .then(|| {
                root.allowed_depths
                    .iter()
                    .filter(|depth| depth.depth == 32)
                    .flat_map(|depth| &depth.visuals)
                    .find(|visual| {
                        visual.class == VisualClass::TRUE_COLOR
                            && visual.red_mask == 0xff0000
                            && visual.green_mask == 0xff00
                            && visual.blue_mask == 0xff
                    })
            })
            .flatten();
        let depth = if argb.is_some() { 32 } else { root.root_depth };
        let visual = argb.map_or(root.root_visual, |visual| visual.visual_id);
        let colormap = if visual != root.root_visual {
            let map = connection.generate_id()?;
            connection
                .create_colormap(ColormapAlloc::NONE, map, root.root, visual)?
                .check()?;
            Some(map)
        } else {
            None
        };
        let format = connection
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or("the X11 screen has no pixel format")?;
        let visual_info = root
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == visual && v.class == VisualClass::TRUE_COLOR)
            .ok_or("the X11 screen must use a TrueColor visual")?;
        if !matches!(format.bits_per_pixel, 16 | 24 | 32) {
            return Err("the X11 screen has an unsupported TrueColor pixel size".into());
        }
        let id = connection.generate_id()?;
        let gc = connection.generate_id()?;
        connection
            .create_window(
                depth,
                id,
                root.root,
                0,
                0,
                size.0.clamp(1, 32767) as u16,
                size.1.clamp(1, 32767) as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &CreateWindowAux::new()
                    .background_pixel(if icon { 0 } else { root.black_pixel })
                    .border_pixel(0)
                    .colormap(colormap.unwrap_or(root.default_colormap))
                    .override_redirect(u32::from(icon))
                    .event_mask(
                        EventMask::EXPOSURE
                            | EventMask::STRUCTURE_NOTIFY
                            | EventMask::KEY_PRESS
                            | EventMask::KEY_RELEASE
                            | EventMask::FOCUS_CHANGE
                            | EventMask::BUTTON_PRESS
                            | EventMask::BUTTON_RELEASE
                            | EventMask::POINTER_MOTION
                            | EventMask::ENTER_WINDOW
                            | EventMask::LEAVE_WINDOW
                            | EventMask::PROPERTY_CHANGE,
                    ),
            )?
            .check()?;
        let window = Arc::new(Self {
            connection: Arc::clone(&connection),
            screen,
            id,
            visual,
            gc,
            depth,
            colormap,
            alpha: if depth == 32
                && (visual_info.red_mask | visual_info.green_mask | visual_info.blue_mask)
                    == 0xffffff
            {
                0xff000000 // theme-ratchet: content
            } else {
                0
            },
            alive: AtomicBool::new(true),
            bits: format.bits_per_pixel,
            pad: format.scanline_pad,
            masks: [
                visual_info.red_mask,
                visual_info.green_mask,
                visual_info.blue_mask,
            ],
            little_endian: connection.setup().image_byte_order == ImageOrder::LSB_FIRST,
            name_atom: atoms._NET_WM_NAME,
            utf8_atom: atoms.UTF8_STRING,
            wm_state_atom: atoms._NET_WM_STATE,
            maximized_vert_atom: atoms._NET_WM_STATE_MAXIMIZED_VERT,
            maximized_horz_atom: atoms._NET_WM_STATE_MAXIMIZED_HORZ,
        });
        connection
            .create_gc(gc, id, &CreateGCAux::new().graphics_exposures(0))?
            .check()?;
        connection.change_property32(
            PropMode::REPLACE,
            id,
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW, atoms.WM_TAKE_FOCUS],
        )?;
        connection.change_property32(
            PropMode::REPLACE,
            id,
            atoms._NET_WM_PID,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )?;
        let class = format!("{app_id}\0{app_id}\0");
        connection.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class.as_bytes(),
        )?;
        connection.change_property32(
            PropMode::REPLACE,
            id,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[5],
        )?;
        window.set_title(title)?;
        if let Some(minimum) = minimum {
            window.set_minimum(minimum)?;
        }
        // Input hint and initial state (ICCCM WM_HINTS). The window manager
        // owns placement, decorations and focus policy.
        connection.change_property32(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_HINTS,
            AtomEnum::WM_HINTS,
            &[3, 1, 1, 0, 0, 0, 0, 0, 0],
        )?;
        if maximized {
            connection.change_property32(
                PropMode::REPLACE,
                id,
                atoms._NET_WM_STATE,
                AtomEnum::ATOM,
                &[
                    atoms._NET_WM_STATE_MAXIMIZED_VERT,
                    atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                ],
            )?;
        }
        if icon {
            let region = connection.generate_id()?;
            connection.xfixes_create_region(region, &[])?.check()?;
            connection
                .xfixes_set_window_shape_region(
                    id,
                    x11rb::protocol::shape::SK::INPUT,
                    0,
                    0,
                    region,
                )?
                .check()?;
            connection.xfixes_destroy_region(region)?;
        }
        connection.map_window(id)?;
        connection.flush()?;
        Ok(window)
    }

    pub fn move_to(&self, x: i32, y: i32) {
        let _ = self.connection.configure_window(
            self.id,
            &ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .stack_mode(StackMode::ABOVE),
        );
        let _ = self.connection.flush();
    }

    pub fn destroyed(&self) {
        self.alive.store(false, Ordering::Relaxed);
    }

    pub fn set_title(&self, title: &str) -> Result<(), Box<dyn Error>> {
        self.connection
            .change_property8(
                PropMode::REPLACE,
                self.id,
                self.name_atom,
                self.utf8_atom,
                title.as_bytes(),
            )?
            .check()?;
        self.connection
            .change_property8(
                PropMode::REPLACE,
                self.id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )?
            .check()?;
        self.connection.flush()?;
        Ok(())
    }

    pub fn set_minimum(&self, size: (u32, u32)) -> Result<(), Box<dyn Error>> {
        let mut hints = [0u32; 18];
        hints[0] = 1 << 4; // PMinSize
        hints[5] = size.0.min(32767);
        hints[6] = size.1.min(32767);
        self.connection
            .change_property32(
                PropMode::REPLACE,
                self.id,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &hints,
            )?
            .check()?;
        self.connection.flush()?;
        Ok(())
    }

    pub fn set_maximized(&self, maximized: bool) -> Result<(), Box<dyn Error>> {
        let root = self.connection.setup().roots[self.screen].root;
        let event = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: self.id,
            type_: self.wm_state_atom,
            data: ClientMessageData::from([
                u32::from(maximized),
                self.maximized_vert_atom,
                self.maximized_horz_atom,
                1,
                0,
            ]),
        };
        self.connection
            .send_event(
                false,
                root,
                EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                event,
            )?
            .check()?;
        self.connection.flush()?;
        Ok(())
    }

    pub fn is_maximized(&self) -> Result<bool, Box<dyn Error>> {
        let reply = self
            .connection
            .get_property(false, self.id, self.wm_state_atom, AtomEnum::ATOM, 0, 64)?
            .reply()?;
        let Some(mut values) = reply.value32() else {
            return Ok(false);
        };
        let mut vert = false;
        let mut horz = false;
        for atom in &mut values {
            if atom == self.maximized_vert_atom {
                vert = true;
            } else if atom == self.maximized_horz_atom {
                horz = true;
            }
        }
        Ok(vert && horz)
    }

    /// Upload canonical BGRA pixels in bounded protocol requests. Row padding,
    /// visual channel masks and the server's byte order are all honoured.
    pub fn present(&self, pixels: &[u8], width: i32, height: i32) -> Result<(), Box<dyn Error>> {
        let width = u16::try_from(width)?;
        let height = u16::try_from(height)?;
        if width > 32767 || height > 32767 || width == 0 || height == 0 {
            return Err("unsupported X11 frame size".into());
        }
        let pixel_bytes = usize::from(self.bits / 8);
        let pad = usize::from(self.pad / 8).max(1);
        // Core X11's minimum request budget is 64 KiB. One row of a wide
        // window may need horizontal tiles rather than just vertical strips.
        let maximum = self
            .connection
            .maximum_request_bytes()
            .min(256 * 1024)
            .saturating_sub(64);
        let tile_width = (maximum / pixel_bytes).min(usize::from(width)).max(1);
        for x in (0..usize::from(width)).step_by(tile_width) {
            let wide = tile_width.min(usize::from(width) - x);
            let tile_stride = (wide * pixel_bytes).div_ceil(pad) * pad;
            let rows = (maximum / tile_stride).max(1);
            for y in (0..usize::from(height)).step_by(rows) {
                let high = rows.min(usize::from(height) - y);
                let mut bytes = vec![0; tile_stride * high];
                for row in 0..high {
                    for col in 0..wide {
                        let offset = ((y + row) * usize::from(width) + x + col) * 4;
                        let source = pixels.get(offset..offset + 4).ok_or("short X11 frame")?;
                        let pixel = encode_pixel(source, self.masks, self.alpha);
                        let encoded = if self.little_endian {
                            pixel.to_le_bytes()
                        } else {
                            pixel.to_be_bytes()
                        };
                        let encoded = if self.little_endian {
                            &encoded[..pixel_bytes]
                        } else {
                            &encoded[4 - pixel_bytes..]
                        };
                        let start = row * tile_stride + col * pixel_bytes;
                        bytes[start..start + pixel_bytes].copy_from_slice(encoded);
                    }
                }
                self.connection.put_image(
                    ImageFormat::Z_PIXMAP,
                    self.id,
                    self.gc,
                    wide as u16,
                    high as u16,
                    x as i16,
                    y as i16,
                    0,
                    self.depth,
                    &bytes,
                )?;
            }
        }
        self.connection.flush()?;
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self
            .connection
            .free_gc(self.gc)
            .ok()
            .and_then(|cookie| cookie.check().ok());
        if self.alive.load(Ordering::Relaxed) {
            let _ = self
                .connection
                .destroy_window(self.id)
                .ok()
                .and_then(|cookie| cookie.check().ok());
        }
        if let Some(colormap) = self.colormap {
            let _ = self.connection.free_colormap(colormap);
        }
        let _ = self.connection.flush();
    }
}

fn encode_pixel(source: &[u8], masks: [u32; 3], alpha: u32) -> u32 {
    let channels = [source[2], source[1], source[0]];
    let mut pixel = if alpha != 0 {
        u32::from(source[3]) << 24
    } else {
        0
    };
    for (channel, mask) in channels.into_iter().zip(masks) {
        let shift = mask.trailing_zeros();
        if shift < 32 {
            pixel |= ((u32::from(channel) * (mask >> shift) + 127) / 255) << shift;
        }
    }
    pixel
}
#[cfg(test)]
#[path = "x11_tests.rs"]
mod tests;
