//! The production binder and Dispatch over an owned Wayland socket. The peer
//! advances only through requests or explicit commands; no sleeps or deadlines.
use super::super::*;
use seeddesk_text::composition::{CursorRectangle, SurroundingText, Target};
use std::{os::unix::net::UnixStream, sync::Arc};
use wayland_client::{
    globals::Global,
    protocol::{wl_compositor, wl_registry, wl_seat, wl_surface},
    EventQueue,
};
use wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3 as sm, zwp_text_input_v3 as si,
};
use wayland_server::protocol::{
    wl_compositor as sc, wl_region as sr, wl_seat as ss, wl_surface as sf,
};
use wayland_server::{
    Client as ServerClient, DataInit, Display, DisplayHandle, GlobalDispatch, New,
};

#[derive(Default)]
struct App {
    input: TextInput,
    received: Vec<Transaction>,
    enters: usize,
    leaves: usize,
    model: Option<(String, usize, usize)>,
    globals: Vec<Global>,
}
impl Handler for App {
    fn text_input(&mut self) -> &mut TextInput {
        &mut self.input
    }
    fn text_input_enter(&mut self, _: &wl_surface::WlSurface) {
        self.enters += 1;
    }
    fn text_input_leave(&mut self, _: &wl_surface::WlSurface) {
        self.leaves += 1;
    }
    fn text_input_transaction(&mut self, surface: &wl_surface::WlSurface, tx: Transaction) {
        if let Some((source, cursor, anchor)) = &mut self.model {
            let mut context = self.input.requested.as_ref().unwrap().1.clone();
            let plan =
                seeddesk_text::composition::apply(source, *cursor, *anchor, &context, &tx).unwrap();
            if !plan.replacements.is_empty() {
                plan.apply_to(source);
                context.target.revision += 1;
            }
            *cursor = plan.cursor;
            *anchor = plan.anchor;
            context.surrounding = seeddesk_text::composition::Window::new(source, *cursor, *anchor)
                .ok()
                .map(|w| w.surrounding);
            // The production client publishes the newly applied source, then
            // consumes the matching done acknowledgement exactly once.
            self.input.set_context(surface, Some(context));
        }
        self.received.push(tx);
    }
}
crate::delegate_text_input!(App);
impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => state.globals.push(Global {
                name,
                interface,
                version,
            }),
            wl_registry::Event::GlobalRemove { name } => state.globals.retain(|g| g.name != name),
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(App: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(App: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(App: ignore wl_surface::WlSurface);

#[derive(Clone, Debug, Default)]
struct Observed {
    commits: u32,
    enabled: bool,
    surrounding: Option<(String, i32, i32)>,
    rectangle: Option<(i32, i32, i32, i32)>,
}
#[derive(Default)]
struct Server {
    input: Option<si::ZwpTextInputV3>,
    surface: Option<sf::WlSurface>,
    observed: Observed,
}
struct Data;
impl wayland_server::backend::ClientData for Data {}
macro_rules! global {
    ($resource:ty) => {
        impl GlobalDispatch<$resource, ()> for Server {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &ServerClient,
                new: New<$resource>,
                _: &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(new, ());
            }
        }
    };
}
global!(sc::WlCompositor);
global!(ss::WlSeat);
global!(sm::ZwpTextInputManagerV3);
macro_rules! server_noop {
    ($resource:ty) => {
        impl wayland_server::Dispatch<$resource, ()> for Server {
            fn request(
                _: &mut Self,
                _: &ServerClient,
                _: &$resource,
                _: <$resource as wayland_server::Resource>::Request,
                _: &(),
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
            }
        }
    };
}
server_noop!(ss::WlSeat);
server_noop!(sf::WlSurface);
server_noop!(sr::WlRegion);
impl wayland_server::Dispatch<sc::WlCompositor, ()> for Server {
    fn request(
        state: &mut Self,
        _: &ServerClient,
        _: &sc::WlCompositor,
        request: sc::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            sc::Request::CreateSurface { id } => state.surface = Some(init.init(id, ())),
            sc::Request::CreateRegion { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}
impl wayland_server::Dispatch<sm::ZwpTextInputManagerV3, ()> for Server {
    fn request(
        state: &mut Self,
        _: &ServerClient,
        _: &sm::ZwpTextInputManagerV3,
        request: sm::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let sm::Request::GetTextInput { id, .. } = request {
            let input = init.init(id, ());
            if let Some(surface) = &state.surface {
                input.enter(surface);
            }
            state.input = Some(input);
        }
    }
}
impl wayland_server::Dispatch<si::ZwpTextInputV3, ()> for Server {
    fn request(
        state: &mut Self,
        _: &ServerClient,
        _: &si::ZwpTextInputV3,
        request: si::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let observed = &mut state.observed;
        match request {
            si::Request::Enable => observed.enabled = true,
            si::Request::Disable => observed.enabled = false,
            si::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => observed.surrounding = Some((text, cursor, anchor)),
            si::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => observed.rectangle = Some((x, y, width, height)),
            si::Request::Commit => observed.commits = observed.commits.wrapping_add(1),
            _ => {}
        }
    }
}
enum Command {
    Preedit(String, i32, i32),
    Commit(String),
    Delete(u32, u32),
    Done(u32),
    Leave,
}
struct Peer {
    display: Display<Server>,
    state: Server,
}
impl Peer {
    fn start() -> (Self, Connection) {
        Self::start_with_text_input(true)
    }
    fn start_with_text_input(advertise: bool) -> (Self, Connection) {
        let (client, server) = UnixStream::pair().unwrap();
        let display = Display::<Server>::new().unwrap();
        let mut handle = display.handle();
        handle.create_global::<Server, sc::WlCompositor, _>(1, ());
        handle.create_global::<Server, ss::WlSeat, _>(1, ());
        if advertise {
            handle.create_global::<Server, sm::ZwpTextInputManagerV3, _>(1, ());
        }
        handle.insert_client(server, Arc::new(Data)).unwrap();
        (
            Self {
                display,
                state: Server::default(),
            },
            Connection::from_socket(client).unwrap(),
        )
    }
    // Each phase completes synchronously on our owned socket. There is no
    // background schedule or sleep, and no blocking Wayland roundtrip.
    fn turn(&mut self, connection: &Connection, queue: &mut EventQueue<App>, app: &mut App) {
        connection.flush().unwrap();
        self.display.dispatch_clients(&mut self.state).unwrap();
        self.display.flush_clients().unwrap();
        if let Some(read) = queue.prepare_read() {
            if rustix::io::ioctl_fionread(read.connection_fd()).unwrap() > 0 {
                // The Rust backend can consume only display housekeeping and
                // then report no dispatched application events. This remains
                // a successful nonblocking pump, with pending events below.
                match read.read() {
                    Err(wayland_client::backend::WaylandError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    result => {
                        result.unwrap();
                    }
                }
            }
        }
        queue.dispatch_pending(app).unwrap();
    }
    fn initialize(
        &mut self,
        connection: &Connection,
    ) -> (wl_registry::WlRegistry, EventQueue<App>, App) {
        let mut queue = connection.new_event_queue();
        let mut app = App::default();
        let registry = connection.display().get_registry(&queue.handle(), ());
        self.turn(connection, &mut queue, &mut app);
        (registry, queue, app)
    }
    fn send(&mut self, command: Command) {
        let input = self.state.input.as_ref().unwrap();
        match command {
            Command::Preedit(text, begin, end) => input.preedit_string(Some(text), begin, end),
            Command::Commit(text) => input.commit_string(Some(text)),
            Command::Delete(before, after) => input.delete_surrounding_text(before, after),
            Command::Done(serial) => input.done(serial),
            Command::Leave => input.leave(self.state.surface.as_ref().unwrap()),
        }
    }
    fn observed(&self) -> Observed {
        self.state.observed.clone()
    }
}
fn bind<I: Proxy + 'static>(
    registry: &wl_registry::WlRegistry,
    app: &App,
    qh: &QueueHandle<App>,
) -> I
where
    App: Dispatch<I, ()>,
{
    let global = app
        .globals
        .iter()
        .find(|g| g.interface == I::interface().name)
        .unwrap();
    registry.bind(global.name, 1, qh, ())
}
fn context() -> Context {
    Context {
        target: Target {
            identity: 7,
            revision: 1,
        },
        purpose: Purpose::Search,
        sensitive: false,
        cursor_rectangle: CursorRectangle {
            x: 20,
            y: 40,
            width: 1,
            height: 18,
        },
        surrounding: Some(SurroundingText {
            text: "aé界".into(),
            cursor: 3,
            anchor: 3,
        }),
    }
}
#[test]
fn binder_requests_dispatch_and_full_batches_cross_the_real_wire() {
    let (mut peer, connection) = Peer::start();
    let (registry, mut queue, mut app) = peer.initialize(&connection);
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = bind(&registry, &app, &qh);
    let seat: wl_seat::WlSeat = bind(&registry, &app, &qh);
    let surface = compositor.create_surface(&qh, ());
    app.input = TextInput::bind_registry(&registry, &app.globals, &qh);
    assert!(app.input.available());
    assert_eq!(app.input.manager.as_ref().unwrap().version(), 1);
    assert!(app
        .globals
        .iter()
        .any(|g| g.interface == Manager::interface().name && g.version == 1));
    app.input.add_seat(&qh, &seat);
    app.input.add_seat(&qh, &seat);
    app.input.set_context(&surface, Some(context()));
    peer.turn(&connection, &mut queue, &mut app);
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.enters, 1);
    let sent = peer.observed();
    assert!(sent.enabled);
    assert_eq!(sent.surrounding, Some(("aé界".into(), 3, 3)));
    assert_eq!(sent.rectangle, Some((20, 40, 1, 18)));
    assert!(!app.input.set_context(&surface, Some(context())));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(peer.observed().commits, sent.commits);
    for text in ["n", "ni", "你"] {
        peer.send(Command::Preedit(text.into(), 0, text.len() as i32));
        peer.send(Command::Done(sent.commits));
        peer.turn(&connection, &mut queue, &mut app);
        assert_eq!(
            app.received
                .last()
                .unwrap()
                .update
                .preedit
                .as_ref()
                .unwrap()
                .text,
            text
        );
    }
    peer.send(Command::Delete(2, 3));
    peer.send(Command::Commit("é".into()));
    peer.send(Command::Done(sent.commits));
    peer.turn(&connection, &mut queue, &mut app);
    let tx = app.received.last().unwrap();
    assert_eq!((tx.update.delete_before, tx.update.delete_after), (2, 3));
    assert_eq!(tx.update.commit.as_deref(), Some("é"));
    assert!(tx.update.preedit.is_none());
    peer.send(Command::Preedit("geometry race".into(), 0, 13));
    peer.turn(&connection, &mut queue, &mut app);
    let mut scrolled = context();
    scrolled.cursor_rectangle.y += 20;
    app.input.set_context(&surface, Some(scrolled));
    peer.turn(&connection, &mut queue, &mut app);
    peer.send(Command::Done(sent.commits));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(
        app.received
            .last()
            .unwrap()
            .update
            .preedit
            .as_ref()
            .unwrap()
            .text,
        "geometry race"
    );
    // A same-surface field change cannot carry a partial old commit into the new field.
    peer.send(Command::Commit("old partial".into()));
    peer.turn(&connection, &mut queue, &mut app);
    let mut next = context();
    next.target.identity += 1;
    app.input.set_context(&surface, Some(next.clone()));
    peer.turn(&connection, &mut queue, &mut app);
    let new_serial = peer.observed().commits;
    peer.send(Command::Preedit("new".into(), 0, 3));
    peer.send(Command::Done(new_serial));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.received.last().unwrap().target, next.target);
    assert!(app.received.last().unwrap().update.commit.is_none());
    assert_eq!(
        app.received
            .last()
            .unwrap()
            .update
            .preedit
            .as_ref()
            .unwrap()
            .text,
        "new"
    );
    // Withdrawal resets even a partial batch already dispatched from the socket.
    peer.send(Command::Commit("withdrawn".into()));
    peer.turn(&connection, &mut queue, &mut app);
    app.input.clear();
    app.input.set_context(&surface, Some(context()));
    peer.turn(&connection, &mut queue, &mut app);
    peer.send(Command::Done(peer.observed().commits));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.received.last().unwrap().update, Update::default());
    let before = app.received.len();
    let mut newer = context();
    newer.target.revision += 1;
    app.input.set_context(&surface, Some(newer));
    peer.turn(&connection, &mut queue, &mut app);
    peer.send(Command::Commit("stale".into()));
    peer.send(Command::Done(sent.commits));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.received.len(), before);
    let old = peer.observed();
    let mut secret = context();
    secret.sensitive = true;
    secret.surrounding = Some(SurroundingText {
        text: "password sentinel".into(),
        cursor: 0,
        anchor: 0,
    });
    app.input.set_context(&surface, Some(secret));
    peer.turn(&connection, &mut queue, &mut app);
    assert!(!peer.observed().enabled);
    assert_eq!(
        peer.observed().surrounding,
        old.surrounding,
        "sensitive context sends no surrounding bytes"
    );
    peer.send(Command::Commit("late sensitive".into()));
    peer.send(Command::Done(old.commits));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.received.len(), before);
    peer.send(Command::Leave);
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.leaves, 1);
    app.input.remove_seat(&seat);
    peer.turn(&connection, &mut queue, &mut app);
}

#[test]
fn absent_global_keeps_the_client_optional_and_emits_no_input_requests() {
    let (mut peer, connection) = Peer::start_with_text_input(false);
    let (registry, mut queue, mut app) = peer.initialize(&connection);
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = bind(&registry, &app, &qh);
    let seat: wl_seat::WlSeat = bind(&registry, &app, &qh);
    let surface = compositor.create_surface(&qh, ());
    app.input = TextInput::bind_registry(&registry, &app.globals, &qh);
    assert!(!app.input.available());
    app.input.add_seat(&qh, &seat);
    assert!(!app.input.set_context(&surface, Some(context())));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(peer.observed().commits, 0);
    assert!(app.received.is_empty());
}

#[test]
fn matching_done_acknowledges_applied_source_once_and_older_geometry_done_does_not() {
    let (mut peer, connection) = Peer::start();
    let (registry, mut queue, mut app) = peer.initialize(&connection);
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = bind(&registry, &app, &qh);
    let seat: wl_seat::WlSeat = bind(&registry, &app, &qh);
    let surface = compositor.create_surface(&qh, ());
    app.input = TextInput::bind_registry(&registry, &app.globals, &qh);
    app.model = Some(("aé界".into(), 3, 3));
    app.input.add_seat(&qh, &seat);
    app.input.set_context(&surface, Some(context()));
    peer.turn(&connection, &mut queue, &mut app);
    peer.turn(&connection, &mut queue, &mut app);
    let old = peer.observed().commits;
    peer.send(Command::Commit("候".into()));
    peer.send(Command::Done(old));
    peer.turn(&connection, &mut queue, &mut app);
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(app.model.as_ref().unwrap().0, "aé候界");
    let applied = peer.observed();
    assert_eq!(applied.commits, old + 1);
    assert_eq!(applied.surrounding, Some(("aé候界".into(), 6, 6)));
    let current = app.input.requested.as_ref().unwrap().1.clone();
    assert!(!app.input.set_context(&surface, Some(current.clone())));
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(peer.observed().commits, applied.commits);
    let mut geometry = current;
    geometry.cursor_rectangle.y += 20;
    app.input.set_context(&surface, Some(geometry));
    peer.turn(&connection, &mut queue, &mut app);
    let before = peer.observed().commits;
    let batches = app.received.len();
    peer.send(Command::Preedit("new".into(), 0, 3));
    peer.send(Command::Done(applied.commits));
    peer.turn(&connection, &mut queue, &mut app);
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(
        app.received.len(),
        batches + 1,
        "older same-epoch geometry serial still applies"
    );
    assert_eq!(
        peer.observed().commits,
        before,
        "older serial never acknowledges newer geometry state"
    );
    peer.send(Command::Preedit("next".into(), 0, 4));
    peer.send(Command::Done(before));
    peer.turn(&connection, &mut queue, &mut app);
    peer.turn(&connection, &mut queue, &mut app);
    assert_eq!(
        peer.observed().commits,
        before + 1,
        "matching preedit forces exactly one acknowledgement after model application"
    );
}
