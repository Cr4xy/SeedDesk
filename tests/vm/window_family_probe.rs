//! X11 renderer VM probe: serves the portal prompt, an unnamed cursor for scanout checks, and an
//! unparented popup for capture-exclusion pixels (grant/input policy run in headless session).
use std::{fs, os::fd::AsFd, path::PathBuf, time::Duration};

use anyhow::{ensure, Context, Result};
use smithay::reexports::x11rb::{
    connection::Connection as _,
    protocol::{
        xfixes::ConnectionExt as _,
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, CreateWindowAux,
            EventMask, PropMode, Rectangle, Window, WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT,
};

/// The safety net for a harness that never tells the window-family probe to stop.
const WINDOW_FAMILY_LIFETIME: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.window_family_lifetime");

fn surface_cursor(
    connection: &RustConnection,
    root: Window,
    window: Window,
    name: Option<&[u8]>,
) -> Result<()> {
    let bitmap = connection.generate_id()?;
    connection.create_pixmap(1, bitmap, root, 16, 16)?.check()?;
    let gc = connection.generate_id()?;
    connection.create_gc(gc, bitmap, &CreateGCAux::new().foreground(1))?;
    connection.poly_fill_rectangle(
        bitmap,
        gc,
        &[Rectangle {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        }],
    )?;
    connection.free_gc(gc)?;
    let cursor = connection.generate_id()?;
    // A solid green 16x16 bitmap, hotspot (7, 7). Without an XFixes name
    // only the ordinary wl_pointer cursor surface can carry this picture.
    connection
        .create_cursor(cursor, bitmap, bitmap, 0, 65535, 0, 0, 0, 0, 7, 7)?
        .check()?;
    connection.free_pixmap(bitmap)?;
    if let Some(name) = name {
        connection.xfixes_query_version(5, 0)?.reply()?;
        connection.xfixes_set_cursor_name(cursor, name)?.check()?;
    }
    connection
        .change_window_attributes(window, &ChangeWindowAttributesAux::new().cursor(cursor))?
        .check()?;
    connection.free_cursor(cursor)?.check()?;
    Ok(())
}

pub fn run() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    ensure!(
        args.len() == 3 && args[0] == "--window-family-x11" && args[1] == "--state-directory",
        "usage: --window-family-x11 --state-directory PATH"
    );
    let directory = PathBuf::from(&args[2]);
    fs::create_dir_all(&directory)?;
    let (connection, screen) = RustConnection::connect(None).context("connect X11 family probe")?;
    let root = connection.setup().roots[screen].root;
    let name_atom = connection
        .intern_atom(false, b"_NET_WM_NAME")?
        .reply()?
        .atom;
    let utf8 = connection.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let make = |title: &str, popup: bool, x: i16, y: i16| -> Result<Window> {
        let window = connection.generate_id()?;
        let (width, height) = if popup { (120, 80) } else { (260, 180) };
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                root,
                x,
                y,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new()
                    .override_redirect(u32::from(popup))
                    .background_pixel(if popup { 0xa040b0 } else { 0x2060d0 })
                    .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY),
            )?
            .check()?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            name_atom,
            utf8,
            title.as_bytes(),
        )?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"windowfamily\0WindowFamilyProbe\0",
        )?;
        connection.map_window(window)?.check()?;
        connection.flush()?;
        Ok(window)
    };
    let main = make("Window control X11 probe", false, 140, 120)?;
    // Set a known left_ptr first instead of inheriting an unnamed X root crosshair before the
    // unnamed cursor check.
    surface_cursor(&connection, root, main, Some(b"left_ptr"))?;
    seeddesk_atomic_file::write(directory.join("main-id"), main.to_string())?;
    let mut popup = None;
    let mut cursor_set = false;
    let deadline = WINDOW_FAMILY_LIFETIME.deadline(Duration::from_secs(600));
    let lifetime = WINDOW_FAMILY_LIFETIME.until(deadline);
    // The harness asks for everything but X events as files beside the probe.
    let requests = seeddesk_wait::Changes::of(&directory)?;
    while !WINDOW_FAMILY_LIFETIME.expired(deadline) && !directory.join("stop").exists() {
        // Drain poll_for_event first: synchronous X11 replies can buffer events while leaving the
        // fd non-readable.
        let mut asked = false;
        while let Some(event) = connection.poll_for_event()? {
            match event {
                Event::MapNotify(event) if event.window == main => {
                    seeddesk_atomic_file::write(directory.join("main-ready"), b"mapped")?;
                }
                Event::Expose(event) => {
                    let is_popup = popup == Some(event.window);
                    let gc = connection.generate_id()?;
                    connection.create_gc(
                        gc,
                        event.window,
                        &CreateGCAux::new().foreground(if is_popup { 0xa040b0 } else { 0x2060d0 }),
                    )?;
                    connection.poly_fill_rectangle(
                        event.window,
                        gc,
                        &[Rectangle {
                            x: 0,
                            y: 0,
                            width: 260,
                            height: 180,
                        }],
                    )?;
                    connection.free_gc(gc)?;
                    if is_popup {
                        // Fence painting before the harness compares captures.
                        connection.get_input_focus()?.reply()?;
                        seeddesk_atomic_file::write(directory.join("popup-painted"), b"painted")?;
                    }
                }
                _ => {}
            }
        }
        if !cursor_set && directory.join("surface-the-cursor").exists() {
            surface_cursor(&connection, root, main, None)?;
            connection.get_input_focus()?.reply()?;
            seeddesk_atomic_file::write(directory.join("cursor-surfaced"), b"surface")?;
            cursor_set = true;
            asked = true;
        }
        if popup.is_none() && directory.join("show-popup").exists() {
            let origin = connection
                .translate_coordinates(main, root, 0, 0)?
                .reply()?;
            popup = Some(make(
                "Window control uncertain popup",
                true,
                origin.dst_x.saturating_add(20),
                origin.dst_y.saturating_add(20),
            )?);
            asked = true;
        }
        connection.flush()?;
        if !asked {
            seeddesk_wait::first_ready(
                &[
                    (
                        connection.stream().as_fd(),
                        seeddesk_wait::Interest::Readable,
                    ),
                    (requests.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &lifetime,
            )?;
            requests.forget()?;
        }
    }
    ensure!(
        directory.join("stop").exists(),
        "X11 family probe exceeded its deadline"
    );
    Ok(())
}
