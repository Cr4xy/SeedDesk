//! Typing through the desktop's input method into X11 programs.
//!
//! An X11 program asks for an input method by name, through `XMODIFIERS`, and
//! finds it on its own X server: the server is the window owning the selection
//! `@server=<name>`, listed in the root window's `XIM_SERVERS`. Each launch has
//! an X server of its own that the desktop's input-method engine never
//! connects to, so this bridge is that server's input method. It speaks XIM to
//! the programs ([`super::xim`]) and states their focused field to the
//! compositor as an ordinary Wayland text field of its own, which the
//! compositor hands to the engine like any other. Composed and committed text
//! comes back the same way and goes to the program as XIM.
//!
//! The compositor gives this bridge's text field the focus only while the
//! keyboard is on one of this server's windows, and says so with
//! `zwp_text_input_v3.enter`. The field's text cursor is stated in desktop
//! coordinates: the compositor treats this bridge's surface as standing at the
//! desktop's origin, as it does for drags.
//!
//! Keys never travel through XIM. The engine reads them in the compositor
//! before the X server does, and the keys it hands back reach the program as
//! ordinary key events, so every forwarding mask stays empty.

use super::{xim, *};
use smithay::reexports::x11rb::protocol::xproto::{
    ConfigureNotifyEvent, DestroyNotifyEvent, GetPropertyReply,
};
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use std::collections::BTreeMap;

pub(super) type TextInputManager = ZwpTextInputManagerV3;

/// The name programs ask for this input method by: `XMODIFIERS=@im=SeedDesk`.
pub const X_INPUT_METHOD_NAME: &str = "SeedDesk";

/// The locales this server says it serves. Xlib connects only when the
/// program's locale or its language alone is listed; every language is
/// served alike, because what is composed is the engine's business.
const LOCALES: &str = "@locale=C,POSIX,aa,af,am,an,ar,as,ast,az,be,bem,ber,bg,bho,bn,bo,br,\
brx,bs,byn,ca,ce,cmn,crh,cs,csb,cv,cy,da,de,doi,dv,dz,el,en,eo,es,et,eu,fa,ff,fi,fil,fo,fr,\
fur,fy,ga,gd,gez,gl,gu,gv,ha,hak,he,hi,hif,hne,hr,hsb,ht,hu,hy,ia,id,ig,ik,is,it,iu,iw,ja,ka,\
kab,kk,kl,km,kn,ko,kok,ks,ku,kw,ky,lb,lg,li,lij,ln,lo,lt,lv,lzh,mag,mai,mfe,mg,mhr,mi,miq,\
mjw,mk,ml,mn,mni,mr,ms,mt,my,nan,nb,nds,ne,nhn,niu,nl,nn,no,nr,nso,oc,om,or,os,pa,pap,pl,ps,\
pt,quz,raj,ro,ru,rw,sa,sah,sat,sc,sd,se,sgs,shn,shs,si,sid,sk,sl,sm,so,sq,sr,ss,st,sv,sw,\
szl,ta,tcy,te,tg,th,the,ti,tig,tk,tl,tn,to,tpi,tr,ts,tt,ug,uk,unm,ur,uz,ve,vi,wa,wae,wal,wo,\
xh,yi,yo,yue,yuw,zh,zu";

/// The only transport this server offers: messages carried over the X
/// server itself.
const TRANSPORT: &[u8] = b"@transport=X/";

/// How many bytes one client message carries. A message this size or
/// smaller travels in one; anything larger travels in a property.
const MESSAGE_BYTES: usize = 20;

/// The most a client may leave in one property for this server to read, in
/// four-byte units: a megabyte, far beyond any real message.
const PROPERTY_UNITS: u32 = 1 << 18;

/// The height of a line of text when a program did not state one, in
/// logical desktop pixels. The candidate list stands below the line the text
/// cursor is on, so this only decides how far above that line it may flip.
const DEFAULT_LINE_HEIGHT: f64 = 16.0;

smithay::reexports::x11rb::atom_manager! {
    XimAtoms: XimAtomsCookie {
        XIM_SERVERS,
        LOCALES,
        TRANSPORT,
        _XIM_XCONNECT,
        _XIM_PROTOCOL,
        _XIM_MOREDATA,
        _SEEDDESK_XIM_DATA,
    }
}

/// A text cursor in logical desktop pixels: x, y, width, height.
type Rectangle = (i32, i32, i32, i32);

struct Client {
    /// The program's own window, which every message to it is sent to.
    window: Window,
    protocol: xim::Connection,
    /// The pieces of a message that has not finished arriving.
    pieces: Vec<u8>,
    /// Unread trailing bytes per XIM property when a read spans beyond one message's declared
    /// length.
    properties: BTreeMap<Atom, Vec<u8>>,
}

/// The bridge's Wayland text field, standing for whichever X field has the
/// focus.
struct TextField {
    object: ZwpTextInputV3,
    entered: bool,
    /// The field it was enabled for and the cursor it was last told, while
    /// it is enabled.
    shown: Option<((Window, xim::ContextId), Rectangle)>,
    commit: Option<String>,
    preedit: Option<(String, i32)>,
}

pub(super) struct InputMethod {
    atoms: XimAtoms,
    server: Atom,
    /// The window owning the server selection, which programs connect to.
    window: Window,
    /// Every connection, by the window of this server's it talks to.
    clients: BTreeMap<Window, Client>,
    /// The context holding the focus, by its connection's window.
    focus: Option<(Window, xim::ContextId)>,
    field: Option<TextField>,
}

impl InputMethod {
    /// Becomes the server's input method: owns its selection and lists it
    /// where programs look, so a program already waiting for one learns it
    /// arrived.
    pub(super) fn start(x: &XSide, text_input: Option<ZwpTextInputV3>) -> Result<Self> {
        let atoms = XimAtoms::new(&x.connection)?.reply()?;
        let server = x
            .connection
            .intern_atom(false, format!("@server={X_INPUT_METHOD_NAME}").as_bytes())?
            .reply()?
            .atom;
        let window = x.connection.generate_id()?;
        x.connection
            .create_window(
                smithay::reexports::x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                x.root,
                -1,
                -1,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                smithay::reexports::x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )?
            .check()
            .context("create the window this input method is reached at")?;
        x.connection
            .set_selection_owner(window, server, CURRENT_TIME)?
            .check()
            .context("take the input method's selection")?;
        let owner = x.connection.get_selection_owner(server)?.reply()?.owner;
        if owner != window {
            bail!("another input method already serves this X server");
        }
        let listed = x
            .connection
            .get_property(false, x.root, atoms.XIM_SERVERS, AtomEnum::ATOM, 0, 1024)?
            .reply()?;
        let present = listed
            .value32()
            .is_some_and(|mut servers| servers.any(|atom| atom == server));
        // Appending, even nothing, is what tells a program watching the list.
        let listing = [server];
        x.connection
            .change_property32(
                PropMode::APPEND,
                x.root,
                atoms.XIM_SERVERS,
                AtomEnum::ATOM,
                if present { &[] } else { &listing },
            )?
            .check()
            .context("list the input method on the X server")?;
        Ok(Self {
            atoms,
            server,
            window,
            clients: BTreeMap::new(),
            focus: None,
            field: text_input.map(|object| TextField {
                object,
                entered: false,
                shown: None,
                commit: None,
                preedit: None,
            }),
        })
    }

    /// Answers one X event if it belongs to the input method, and says
    /// whether it did. Structure changes are read here and still passed on.
    pub(super) fn event(&mut self, x: &XSide, scale: f64, event: &Event) -> Result<bool> {
        match event {
            Event::SelectionRequest(request)
                if request.owner == self.window && request.selection == self.server =>
            {
                self.answer_discovery(x, request)?;
                Ok(true)
            }
            Event::ClientMessage(message)
                if message.window == self.window && message.type_ == self.atoms._XIM_XCONNECT =>
            {
                self.connect(x, message)?;
                Ok(true)
            }
            Event::ClientMessage(message)
                if self.clients.contains_key(&message.window)
                    && (message.type_ == self.atoms._XIM_PROTOCOL
                        || message.type_ == self.atoms._XIM_MOREDATA) =>
            {
                self.receive(x, scale, message)?;
                Ok(true)
            }
            Event::DestroyNotify(DestroyNotifyEvent { window, .. }) => {
                if let Some(ours) = self
                    .clients
                    .iter()
                    .find_map(|(ours, client)| (client.window == *window).then_some(*ours))
                {
                    self.disconnect(x, scale, ours)?;
                }
                Ok(false)
            }
            Event::ConfigureNotify(ConfigureNotifyEvent { .. }) => {
                // A window moved, perhaps the one being typed into.
                if self.focus.is_some() {
                    self.show(x, scale)?;
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Answers a program asking which locales and transport this server
    /// speaks, which is how Xlib decides whether to connect.
    fn answer_discovery(&self, x: &XSide, request: &SelectionRequestEvent) -> Result<()> {
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let answer = if request.target == self.atoms.LOCALES {
            Some(LOCALES.as_bytes())
        } else if request.target == self.atoms.TRANSPORT {
            Some(TRANSPORT)
        } else {
            None
        };
        if let Some(answer) = answer {
            x.connection.change_property8(
                PropMode::REPLACE,
                request.requestor,
                property,
                request.target,
                answer,
            )?;
        }
        x.connection.send_event(
            false,
            request.requestor,
            EventMask::NO_EVENT,
            SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if answer.is_some() { property } else { NONE },
            },
        )?;
        Ok(())
    }

    /// Accepts a program's connection: a window of this server's for it to
    /// talk to, and the transport version that lets a short message travel
    /// in one event and a long one in a property.
    fn connect(&mut self, x: &XSide, message: &ClientMessageEvent) -> Result<()> {
        let theirs = message.data.as_data32()[0];
        let ours = x.connection.generate_id()?;
        x.connection.create_window(
            smithay::reexports::x11rb::COPY_DEPTH_FROM_PARENT,
            ours,
            x.root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            smithay::reexports::x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        // A program that exits without disconnecting takes its window along,
        // and that is how its connection ends.
        x.connection.change_window_attributes(
            theirs,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        x.connection.send_event(
            false,
            theirs,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(
                32,
                theirs,
                self.atoms._XIM_XCONNECT,
                [ours, 0, 2, MESSAGE_BYTES as u32, 0],
            ),
        )?;
        self.clients.insert(
            ours,
            Client {
                window: theirs,
                protocol: xim::Connection::default(),
                pieces: Vec::new(),
                properties: BTreeMap::new(),
            },
        );
        info!(event = "x_input_method_connected");
        Ok(())
    }

    fn receive(&mut self, x: &XSide, scale: f64, message: &ClientMessageEvent) -> Result<()> {
        let ours = message.window;
        let Some(client) = self.clients.get_mut(&ours) else {
            return Ok(());
        };
        let received = if message.format == 8 {
            client.pieces.extend_from_slice(&message.data.as_data8());
            if message.type_ != self.atoms._XIM_PROTOCOL {
                return Ok(());
            }
            let bytes = std::mem::take(&mut client.pieces);
            client.protocol.receive(&bytes, true)
        } else {
            let [length, property, ..] = message.data.as_data32();
            let reply: GetPropertyReply = x
                .connection
                .get_property(true, ours, property, AtomEnum::ANY, 0, PROPERTY_UNITS)?
                .reply()?;
            let held = client.properties.entry(property).or_default();
            held.extend_from_slice(&reply.value);
            let length = usize::try_from(length)
                .unwrap_or(usize::MAX)
                .min(held.len());
            let bytes = held.drain(..length).collect::<Vec<_>>();
            if held.is_empty() {
                client.properties.remove(&property);
            }
            client.protocol.receive(&bytes, false)
        };
        match received {
            Ok(outcomes) => self.follow(x, scale, ours, outcomes),
            Err(error) => {
                warn!(
                    event = "x_input_method_client_refused",
                    %error,
                    "an X11 program's input-method connection was ended"
                );
                self.disconnect(x, scale, ours)
            }
        }
    }

    fn follow(
        &mut self,
        x: &XSide,
        scale: f64,
        ours: Window,
        outcomes: Vec<xim::Outcome>,
    ) -> Result<()> {
        let mut refocused = false;
        for outcome in outcomes {
            match outcome {
                xim::Outcome::Send(message) => self.send(x, ours, &message)?,
                xim::Outcome::Focus(id) => {
                    if self.focus != Some((ours, id)) {
                        self.clear_preedit(x)?;
                        self.focus = Some((ours, id));
                    }
                    refocused = true;
                }
                xim::Outcome::Unfocus(id) | xim::Outcome::Gone(id) => {
                    if self.focus == Some((ours, id)) {
                        if matches!(outcome, xim::Outcome::Unfocus(_)) {
                            self.clear_preedit(x)?;
                        }
                        self.focus = None;
                        refocused = true;
                    }
                }
                xim::Outcome::Moved(id) => refocused |= self.focus == Some((ours, id)),
            }
        }
        if refocused {
            self.show(x, scale)?;
        }
        Ok(())
    }

    fn disconnect(&mut self, x: &XSide, scale: f64, ours: Window) -> Result<()> {
        let Some(client) = self.clients.remove(&ours) else {
            return Ok(());
        };
        drop(client);
        x.connection.destroy_window(ours)?;
        if self.focus.is_some_and(|(window, _)| window == ours) {
            self.focus = None;
            self.show(x, scale)?;
        }
        info!(event = "x_input_method_disconnected");
        Ok(())
    }

    /// Sends one message to a program: in one event when it fits, otherwise
    /// appended to a property the program reads it from.
    fn send(&self, x: &XSide, ours: Window, message: &[u8]) -> Result<()> {
        let Some(client) = self.clients.get(&ours) else {
            return Ok(());
        };
        let event = if message.len() <= MESSAGE_BYTES {
            let mut data = [0; MESSAGE_BYTES];
            data[..message.len()].copy_from_slice(message);
            ClientMessageEvent::new(8, client.window, self.atoms._XIM_PROTOCOL, data)
        } else {
            x.connection.change_property8(
                PropMode::APPEND,
                client.window,
                self.atoms._SEEDDESK_XIM_DATA,
                AtomEnum::STRING,
                message,
            )?;
            ClientMessageEvent::new(
                32,
                client.window,
                self.atoms._XIM_PROTOCOL,
                [
                    u32::try_from(message.len()).unwrap_or(u32::MAX),
                    self.atoms._SEEDDESK_XIM_DATA,
                    0,
                    0,
                    0,
                ],
            )
        };
        x.connection
            .send_event(false, client.window, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    fn clear_preedit(&mut self, x: &XSide) -> Result<()> {
        let Some((ours, id)) = self.focus else {
            return Ok(());
        };
        let Some(client) = self.clients.get_mut(&ours) else {
            return Ok(());
        };
        for message in client.protocol.preedit(id, None) {
            self.send(x, ours, &message)?;
        }
        Ok(())
    }

    /// Brings the compositor's account of the bridge's field in line with
    /// the focused context: enabled with its text cursor while there is one
    /// and the bridge holds the text-input focus, disabled otherwise.
    fn show(&mut self, x: &XSide, scale: f64) -> Result<()> {
        let wanted = match self.focus {
            Some((ours, id)) if self.field.as_ref().is_some_and(|field| field.entered) => self
                .clients
                .get(&ours)
                .and_then(|client| client.protocol.context(id))
                .and_then(|context| cursor_rectangle(x, scale, context))
                .map(|rectangle| ((ours, id), rectangle)),
            _ => None,
        };
        let Some(field) = self.field.as_mut() else {
            return Ok(());
        };
        match (field.shown, wanted) {
            (shown, Some((key, rectangle))) if shown.map(|(key, _)| key) != Some(key) => {
                // Re-sending enable() resets the engine's composition state for the new field.
                field.object.enable();
                field
                    .object
                    .set_content_type(ContentHint::None, ContentPurpose::Normal);
                let (cursor_x, cursor_y, width, height) = rectangle;
                field
                    .object
                    .set_cursor_rectangle(cursor_x, cursor_y, width, height);
                field.object.commit();
                field.shown = Some((key, rectangle));
                info!(event = "x_input_method_field_focused");
            }
            (Some((key, shown)), Some((_, rectangle))) if shown != rectangle => {
                let (cursor_x, cursor_y, width, height) = rectangle;
                field
                    .object
                    .set_cursor_rectangle(cursor_x, cursor_y, width, height);
                field.object.commit();
                field.shown = Some((key, rectangle));
            }
            (Some(_), None) => {
                field.object.disable();
                field.object.commit();
                field.shown = None;
                info!(event = "x_input_method_field_unfocused");
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn text_input_event(
        &mut self,
        x: &XSide,
        scale: f64,
        event: zwp_text_input_v3::Event,
    ) -> Result<()> {
        let Some(field) = self.field.as_mut() else {
            return Ok(());
        };
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                field.entered = true;
                field.shown = None;
                self.show(x, scale)?;
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                // Leaving disables the field; the engine is gone from it, and
                // whatever it was composing goes with it.
                field.entered = false;
                field.shown = None;
                field.commit = None;
                field.preedit = None;
                self.clear_preedit(x)?;
            }
            zwp_text_input_v3::Event::PreeditString {
                text, cursor_begin, ..
            } => field.preedit = text.map(|text| (text, cursor_begin)),
            zwp_text_input_v3::Event::CommitString { text } => field.commit = text,
            zwp_text_input_v3::Event::Done { .. } => {
                let commit = field.commit.take().filter(|text| !text.is_empty());
                let preedit = field.preedit.take().filter(|(text, _)| !text.is_empty());
                self.apply(x, commit, preedit)?;
            }
            // There is no surrounding text to delete from: XIM offers the
            // server none.
            _ => {}
        }
        Ok(())
    }

    /// Hands a finished batch of the engine's text to the focused program:
    /// the composition shown so far gives way to what was committed, and the
    /// new composition follows it.
    fn apply(
        &mut self,
        x: &XSide,
        commit: Option<String>,
        preedit: Option<(String, i32)>,
    ) -> Result<()> {
        let Some((ours, id)) = self.focus else {
            return Ok(());
        };
        let Some(client) = self.clients.get_mut(&ours) else {
            return Ok(());
        };
        let mut messages = Vec::new();
        if let Some(text) = &commit {
            messages.extend(client.protocol.preedit(id, None));
            messages.extend(client.protocol.commit(id, text));
            info!(event = "x_input_method_committed");
        }
        messages.extend(client.protocol.preedit(
            id,
            preedit.as_ref().map(|(text, cursor)| {
                (
                    text.as_str(),
                    usize::try_from(*cursor).unwrap_or(text.len()),
                )
            }),
        ));
        for message in messages {
            self.send(x, ours, &message)?;
        }
        Ok(())
    }
}

/// Spot location is in window pixels at the text baseline (cursor sits above it).
/// Without a spot, candidates anchor at top-left with no cursor height so the desktop does not
/// treat the corner as a typing cursor.
fn cursor_rectangle(x: &XSide, scale: f64, context: &xim::Context) -> Option<Rectangle> {
    let window = context.window();
    if window == 0 {
        return None;
    }
    let line = context
        .line_space
        .map_or(DEFAULT_LINE_HEIGHT * scale, f64::from);
    let spot = context
        .spot
        .unwrap_or((0, line.min(f64::from(i16::MAX)) as i16));
    let translated = x
        .connection
        .translate_coordinates(window, x.root, spot.0, spot.1)
        .ok()?
        .reply()
        .ok()?;
    Some(spot_rectangle(
        (translated.dst_x, translated.dst_y),
        line,
        scale,
        context.spot.is_some(),
    ))
}

/// Unstated spot sets cursor height to 0 so the compositor places candidates without showing a
/// cursor.
fn spot_rectangle(spot: (i16, i16), line: f64, scale: f64, stated: bool) -> Rectangle {
    let left = f64::from(spot.0) / scale;
    let bottom = f64::from(spot.1) / scale;
    let height = (line / scale).max(1.0);
    (
        left.floor() as i32,
        (bottom - height).floor() as i32,
        1,
        if stated { height.ceil() as i32 } else { 0 },
    )
}

impl Dispatch<ZwpTextInputManagerV3, ()> for Bridge {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: zwp_text_input_manager_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for Bridge {
    fn event(
        bridge: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(input_method) = bridge.input_method.as_mut() else {
            return;
        };
        if let Err(error) = input_method.text_input_event(&bridge.x, bridge.scale, event) {
            warn!(
                event = "x_input_method_text_unsent",
                error = %format_args!("{error:#}"),
                "composed text did not reach the X11 program"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stated_spot_is_the_line_above_it_in_desktop_pixels() {
        assert_eq!(
            spot_rectangle((300, 240), 32.0, 2.0, true),
            (150, 104, 1, 16)
        );
        assert_eq!(
            spot_rectangle((300, 240), 16.0, 1.0, true),
            (300, 224, 1, 16)
        );
    }

    #[test]
    fn a_program_that_states_no_spot_has_no_cursor_only_a_place_for_candidates() {
        let (x, y, width, height) = spot_rectangle((40, 72), 32.0, 2.0, false);
        assert_eq!((x, y, width), (20, 20, 1));
        assert_eq!(
            height, 0,
            "a zero-height cursor is no cursor to the compositor"
        );
    }
}
