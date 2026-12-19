//! Standard X11 XDND drop target with no SeedDesk-specific assumptions, proving Wayland drags
//! genuinely cross Xwayland rather than relying on broker coupling.

use std::{fs, path::PathBuf};

use anyhow::{bail, ensure, Context, Result};
use smithay::reexports::x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateGCAux, CreateWindowAux,
            EventMask, PropMode, Rectangle, Window, WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, NONE,
};

const MIME_TYPE: &str = "text/uri-list";
/// The size the window asks for, in this server's own pixels. The desktop
/// decides where it goes and may resize it; what it is painted in is what the
/// check looks for on screen.
const WINDOW_WIDTH: u16 = 360;
const WINDOW_HEIGHT: u16 = 280;
/// The colour the window is filled with, as a screendump reads it. Nothing
/// else in the VM's session is painted in it.
const WINDOW_RED: u32 = 0;
const WINDOW_GREEN: u32 = 96;
const WINDOW_BLUE: u32 = 208;
/// The XDND revision this target declares. A source meets it at its own
/// version, so this is also what the check reads back off the wire.
const XDND_VERSION: u32 = 5;
const MAX_TRANSFER_BYTES: u32 = 1024 * 1024;

smithay::reexports::x11rb::atom_manager! {
    XdndAtoms: XdndAtomsCookie {
        XdndAware,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndTypeList,
        XdndActionCopy,
        WM_CLASS,
        _NET_WM_NAME,
        UTF8_STRING,
        SEEDDESK_DROP,
    }
}

/// Runs the probe until it is killed. The check that started it reads what it
/// wrote rather than waiting for it to end: a drop target that exits after one
/// drop is a window that vanishes out of the frame being examined.
pub fn run() -> Result<()> {
    let state_directory = arguments()?;
    fs::create_dir_all(&state_directory).with_context(|| {
        format!(
            "create X drop probe state directory {}",
            state_directory.display()
        )
    })?;
    let mut probe = XDropProbe::open(state_directory)?;
    probe.serve()
}

fn arguments() -> Result<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    let mut state_directory = None;
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--x-drop-target") => {}
            Some("--state-directory") => {
                ensure!(state_directory.is_none(), "duplicate --state-directory");
                state_directory = Some(PathBuf::from(
                    arguments
                        .next()
                        .context("missing --state-directory value")?,
                ));
            }
            _ => bail!(
                "unexpected probe argument {argument:?}; usage: \
                 seeddesk-wayland-probe --x-drop-target --state-directory PATH"
            ),
        }
    }
    state_directory.context("missing --state-directory")
}

struct XDropProbe {
    connection: RustConnection,
    window: Window,
    atoms: XdndAtoms,
    mime: Atom,
    state_directory: PathBuf,
    size: (u16, u16),
    source: Option<Window>,
    wanted: bool,
}

impl XDropProbe {
    fn open(state_directory: PathBuf) -> Result<Self> {
        let display = std::env::var("DISPLAY").unwrap_or_default();
        ensure!(
            !display.is_empty(),
            "the X drop probe was started without a DISPLAY"
        );
        let (connection, screen) =
            RustConnection::connect(None).context("connect the X drop probe to its display")?;
        let screen = connection
            .setup()
            .roots
            .get(screen)
            .context("the server named a screen it does not have")?
            .clone();
        let atoms = XdndAtoms::new(&connection)?.reply()?;
        let mime = connection
            .intern_atom(false, MIME_TYPE.as_bytes())?
            .reply()?
            .atom;
        let window = connection.generate_id()?;
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                screen.root,
                0,
                0,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(
                    EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE,
                ),
            )?
            .check()
            .context("create the X drop probe window")?;
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                atoms.XdndAware,
                AtomEnum::ATOM,
                &[XDND_VERSION],
            )?
            .check()
            .context("declare the X drop probe drag-aware")?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            atoms.WM_CLASS,
            AtomEnum::STRING,
            b"seeddeskxdrop\0SeedDeskXDrop\0",
        )?;
        connection.change_property8(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_NAME,
            atoms.UTF8_STRING,
            b"SeedDesk X drop probe",
        )?;
        connection.map_window(window)?.check().context("map it")?;
        Ok(Self {
            connection,
            window,
            atoms,
            mime,
            state_directory,
            size: (WINDOW_WIDTH, WINDOW_HEIGHT),
            source: None,
            wanted: false,
        })
    }

    fn marker(&self, name: &str, contents: impl AsRef<[u8]>) -> Result<()> {
        seeddesk_atomic_file::write(self.state_directory.join(name), contents)
            .with_context(|| format!("write X drop probe marker {name}"))
    }

    /// Fills the window for screendump targeting; packs RGB at 16/8/0 bit offsets because SeedDesk
    /// X servers always present a true-color visual with conventional RGB layout.
    fn paint(&self) -> Result<()> {
        let pixel = (WINDOW_RED << 16) | (WINDOW_GREEN << 8) | WINDOW_BLUE;
        let context = self.connection.generate_id()?;
        self.connection
            .create_gc(context, self.window, &CreateGCAux::new().foreground(pixel))?;
        self.connection.poly_fill_rectangle(
            self.window,
            context,
            &[Rectangle {
                x: 0,
                y: 0,
                width: self.size.0,
                height: self.size.1,
            }],
        )?;
        self.connection.free_gc(context)?;
        self.connection.flush()?;
        Ok(())
    }

    fn serve(&mut self) -> Result<()> {
        self.connection.flush()?;
        let mut announced = false;
        loop {
            let event = self
                .connection
                .wait_for_event()
                .context("read the X drop probe's events")?;
            match event {
                Event::Expose(_) => {
                    self.paint()?;
                    if !announced {
                        announced = true;
                        self.marker("mapped", b"")?;
                    }
                }
                Event::ConfigureNotify(configure) if configure.window == self.window => {
                    self.size = (configure.width, configure.height);
                    self.paint()?;
                }
                Event::MapNotify(map) if map.window == self.window => {
                    self.paint()?;
                    if !announced {
                        announced = true;
                        self.marker("mapped", b"")?;
                    }
                }
                Event::ClientMessage(message) => self.drag_message(&message)?,
                Event::SelectionNotify(notify) if notify.property != NONE => {
                    self.take_transfer(notify.property)?;
                }
                _ => {}
            }
        }
    }

    fn drag_message(&mut self, message: &ClientMessageEvent) -> Result<()> {
        let data = message.data.as_data32();
        if message.type_ == self.atoms.XdndEnter {
            self.source = Some(data[0]);
            self.wanted = self.offers_what_this_target_takes(data)?;
            // Records entered (protocol version) and wanted markers separately because refusing an
            // unrecognized drag looks identical to never having received XdndEnter.
            self.marker("wanted", if self.wanted { "1" } else { "0" })?;
            self.marker("entered", format!("{}", data[1] >> 24))?;
        } else if message.type_ == self.atoms.XdndPosition {
            self.answer_position(data[0])?;
        } else if message.type_ == self.atoms.XdndLeave {
            self.source = None;
            self.wanted = false;
        } else if message.type_ == self.atoms.XdndDrop {
            self.marker("dropped", b"")?;
            if self.wanted {
                self.connection.convert_selection(
                    self.window,
                    self.atoms.XdndSelection,
                    self.mime,
                    self.atoms.SEEDDESK_DROP,
                    data[2],
                )?;
                self.connection.flush()?;
            } else {
                self.finish(false)?;
            }
        }
        Ok(())
    }

    /// Whether the drag standing over this window carries the one type this
    /// target takes. Three types travel in the message itself and a longer
    /// list in a property on the window doing the dragging.
    fn offers_what_this_target_takes(&self, data: [u32; 5]) -> Result<bool> {
        if data[2..].contains(&self.mime) {
            return Ok(true);
        }
        if data[1] & 1 == 0 {
            return Ok(false);
        }
        let reply = self
            .connection
            .get_property(
                false,
                data[0],
                self.atoms.XdndTypeList,
                AtomEnum::ATOM,
                0,
                1024,
            )?
            .reply()?;
        Ok(reply
            .value32()
            .is_some_and(|mut types| types.any(|atom| atom == self.mime)))
    }

    fn answer_position(&self, source: Window) -> Result<()> {
        let accepted = u32::from(self.wanted);
        let action = if self.wanted {
            self.atoms.XdndActionCopy
        } else {
            NONE
        };
        // Empty suppression rect (0, 0) requests XdndPosition updates for every pointer move.
        let status = ClientMessageEvent::new(
            32,
            source,
            self.atoms.XdndStatus,
            [self.window, accepted, 0, 0, action],
        );
        self.connection
            .send_event(false, source, EventMask::NO_EVENT, status)?;
        self.connection.flush()?;
        Ok(())
    }

    fn take_transfer(&mut self, property: Atom) -> Result<()> {
        let reply = self
            .connection
            .get_property(
                true,
                self.window,
                property,
                AtomEnum::ANY,
                0,
                MAX_TRANSFER_BYTES / 4,
            )?
            .reply()?;
        self.marker("received", &reply.value)?;
        self.finish(true)
    }

    fn finish(&mut self, accepted: bool) -> Result<()> {
        let Some(source) = self.source.take() else {
            return Ok(());
        };
        let action = if accepted {
            self.atoms.XdndActionCopy
        } else {
            NONE
        };
        let finished = ClientMessageEvent::new(
            32,
            source,
            self.atoms.XdndFinished,
            [self.window, u32::from(accepted), action, 0, 0],
        );
        self.connection
            .send_event(false, source, EventMask::NO_EVENT, finished)?;
        self.connection.flush()?;
        self.wanted = false;
        self.marker("finished", b"")
    }
}
