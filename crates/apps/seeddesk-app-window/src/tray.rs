//! A StatusNotifierItem and its dbusmenu on the app's private bus. The app owns
//! the state and receives real activation/menu events; the desktop paints it.
//! Updates coalesce, so an app's animation cannot fill a queue of stale icons.

use crate::dbus::{CallHandler, Message, Value};
use crate::notifications::{bus_call, session, signal, WorkerStop, BUDGET};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const ITEM: &str = "org.kde.StatusNotifierItem";
const PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/Menu";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
static NEXT_ITEM: AtomicU64 = AtomicU64::new(1);

const WATCHER: &str = "org.kde.StatusNotifierWatcher";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Icon {
    pub name: String,
    /// Square ARGB pixels in network byte order, as StatusNotifierItem requires.
    pub pixels: Vec<u8>,
    pub size: i32,
}
impl Icon {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
    pub fn badge(label: &str, colour: u32) -> Self {
        // Use a separate thread-local font so tray resolution never mutates window text scale.
        thread_local! {
            static FONT: std::cell::OnceCell<Option<crate::text::Text>> = const {std::cell::OnceCell::new()};
            static LAST: std::cell::RefCell<Option<(String,u32,Icon)>> = const {std::cell::RefCell::new(None)};
        }
        LAST.with(|last| {
            let mut last = last.borrow_mut();
            if let Some((previous, previous_colour, icon)) = last.as_ref() {
                if previous == label && *previous_colour == colour {
                    return icon.clone();
                }
            }
            let icon = FONT.with(|font| {
                let Some(text) = font.get_or_init(|| crate::text::Text::new().ok()).as_ref() else {
                    return Self::default();
                };
                let size = 32;
                let mut pixels = vec![0; size as usize * size as usize * 4];
                let mut canvas = crate::canvas::Canvas::new(&mut pixels, size, size, 1);
                canvas.fill_rounded(
                    crate::geom::Rect::new(1, 1, 30, 30),
                    seeddesk_ui::appearance::theme::with(|t| t.shape.widgets.tray_label_radius),
                    colour,
                );
                let font_size = if label.chars().count() > 2 {
                    11.0
                } else {
                    17.0
                };
                let label = text.ellipsize(label, font_size, 28);
                let x = (size - text.measure(&label, font_size)) / 2;
                text.draw(
                    &mut canvas,
                    x,
                    22,
                    &label,
                    font_size,
                    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.tray_label.argb()),
                );
                // Native little-endian BGRA becomes the protocol's A,R,G,B.
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel.reverse();
                }
                Self {
                    name: String::new(),
                    pixels,
                    size,
                }
            });
            *last = Some((label.to_owned(), colour, icon.clone()));
            icon
        })
    }
    fn pixmaps(&self) -> Value {
        let valid = (1..=128).contains(&self.size)
            && self.pixels.len() == self.size as usize * self.size as usize * 4;
        Value::Array {
            element: "(iiay)".into(),
            items: if valid {
                vec![Value::Struct(vec![
                    Value::I32(self.size),
                    Value::I32(self.size),
                    Value::bytes(&self.pixels),
                ])]
            } else {
                Vec::new()
            },
        }
    }
}

pub use seeddesk_app_ui::menu::MenuEntry;
trait MenuWire {
    fn properties(&self) -> Value;
    fn layout(&self, depth: i32) -> Value;
}
impl MenuWire for MenuEntry {
    fn properties(&self) -> Value {
        let mut fields = vec![
            ("label".into(), Value::Str(self.label.clone())),
            ("enabled".into(), Value::Bool(self.enabled)),
            ("visible".into(), Value::Bool(true)),
        ];
        if let Some(checked) = self.checked {
            fields.push(("toggle-type".into(), Value::Str("checkmark".into())));
            fields.push(("toggle-state".into(), Value::I32(i32::from(checked))));
        }
        if !self.children.is_empty() {
            fields.push(("children-display".into(), Value::Str("submenu".into())));
        }
        Value::options(fields)
    }
    fn layout(&self, depth: i32) -> Value {
        Value::Struct(vec![
            Value::I32(self.id),
            self.properties(),
            Value::Array {
                element: "v".into(),
                items: if depth == 0 {
                    Vec::new()
                } else {
                    self.children
                        .iter()
                        .map(|child| {
                            Value::Variant(Box::new(child.layout(if depth < 0 {
                                -1
                            } else {
                                depth - 1
                            })))
                        })
                        .collect()
                },
            },
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub id: String,
    pub title: String,
    pub tooltip: String,
    pub icon: Icon,
    pub attention: bool,
    /// Open the menu on the primary click rather than delivering Activate.
    pub item_is_menu: bool,
    pub menu: Vec<MenuEntry>,
}
impl State {
    pub fn new(id: impl Into<String>, title: impl Into<String>, icon: Icon) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            tooltip: String::new(),
            icon,
            attention: false,
            item_is_menu: false,
            menu: Vec::new(),
        }
    }
    fn properties(&self) -> Value {
        Value::options([
            ("Category".into(), Value::Str("ApplicationStatus".into())),
            ("Id".into(), Value::Str(self.id.clone())),
            ("Title".into(), Value::Str(self.title.clone())),
            (
                "Status".into(),
                Value::Str(
                    if self.attention {
                        "NeedsAttention"
                    } else {
                        "Active"
                    }
                    .into(),
                ),
            ),
            ("IconName".into(), Value::Str(self.icon.name.clone())),
            ("IconPixmap".into(), self.icon.pixmaps()),
            (
                "AttentionIconName".into(),
                Value::Str(self.icon.name.clone()),
            ),
            ("AttentionIconPixmap".into(), self.icon.pixmaps()),
            (
                "ToolTip".into(),
                Value::Struct(vec![
                    Value::Str(self.icon.name.clone()),
                    self.icon.pixmaps(),
                    Value::Str(self.title.clone()),
                    Value::Str(self.tooltip.clone()),
                ]),
            ),
            ("ItemIsMenu".into(), Value::Bool(self.item_is_menu)),
            ("Menu".into(), Value::ObjectPath(MENU_PATH.into())),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Activate,
    SecondaryActivate,
    Menu(i32),
    Scroll(i32, String),
    Unavailable(String),
}

/// Dropping never waits for a connecting bus worker; cleanup finishes on the shared worker and
/// registers nothing more.
/// Items made with Item::listen deliver no events after drop.
pub struct Item {
    state: Arc<Mutex<State>>,
    wake: Arc<seeddesk_wait::Wake>,
    stopped: Arc<WorkerStop>,
    worker: Option<JoinHandle<()>>,
}
impl Item {
    pub fn listen<A: crate::shell::Application>(
        desk: &crate::shell::Desk<A>,
        state: State,
        events: impl FnMut(&mut A, &mut crate::shell::Desk<A>, Event) + 'static,
    ) -> Result<Self, String> {
        let stopped = Arc::new(WorkerStop::default());
        let sender = crate::notifications::event_channel(
            desk,
            crate::notifications::fenced(Arc::clone(&stopped), events),
        )?;
        Ok(Self::start(
            state,
            stopped,
            move |event| sender.send(event).is_ok(),
            session,
        ))
    }

    pub fn new(state: State, events: impl FnMut(Event) -> bool + Send + 'static) -> Self {
        Self::start(state, Arc::default(), events, session)
    }

    fn start(
        state: State,
        stopped: Arc<WorkerStop>,
        mut events: impl FnMut(Event) -> bool + Send + 'static,
        connect: impl FnOnce() -> crate::dbus::Result<crate::dbus::Connection> + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(state));
        let shared = Arc::clone(&state);
        let wake = Arc::new(seeddesk_wait::Wake::new().expect("create tray update wake"));
        let worker_wake = Arc::clone(&wake);
        let stop = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || {
            let mut events = |event| !stop.is_stopped() && events(event);
            let result = (|| -> crate::dbus::Result<()> {
                let mut bus = connect()?;
                if !stop.attach(&bus)? {
                    return Ok(());
                }
                // The well-known name lets a newly loaded tray host discover this
                // item even when the old watcher vanished between registration and reload.
                let name = format!(
                    "org.kde.StatusNotifierItem.i{}_{}",
                    std::process::id(),
                    NEXT_ITEM.fetch_add(1, Ordering::Relaxed)
                );
                let named = bus_call(
                    &mut bus,
                    "RequestName",
                    vec![Value::Str(name.clone()), Value::U32(4)],
                )?;
                if named.body != [Value::U32(1)] {
                    return Err(crate::dbus::Error::Protocol(
                        "The message bus did not give this tray item its name.".into(),
                    ));
                }
                bus_call(&mut bus,"AddMatch",vec![Value::Str(format!(
                    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{WATCHER}'"
                ))])?;
                let mut model = Model {
                    state: shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone(),
                    revision: 1,
                    events: Vec::new(),
                };
                let register = |bus: &mut crate::dbus::Connection, model: &mut Model| {
                    bus.call_with_timeout(
                        Message::call(
                            WATCHER,
                            "/StatusNotifierWatcher",
                            WATCHER,
                            "RegisterStatusNotifierItem",
                            vec![Value::Str(name.clone())],
                        ),
                        model,
                        BUDGET,
                    )
                };
                let _ = register(&mut bus, &mut model);
                bus.set_write_timeout(BUDGET)?;
                while !stop.is_stopped() {
                    let _ = worker_wake.clear();
                    if stop.is_stopped() {
                        break;
                    }
                    let next = shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if next != model.state {
                        let menu_changed = next.menu != model.state.menu;
                        model.state = next;
                        for member in ["NewIcon", "NewToolTip", "NewTitle"] {
                            bus.send(signal(PATH, ITEM, member, Vec::new()))?;
                        }
                        bus.send(signal(
                            PATH,
                            ITEM,
                            "NewStatus",
                            vec![Value::Str(
                                if model.state.attention {
                                    "NeedsAttention"
                                } else {
                                    "Active"
                                }
                                .into(),
                            )],
                        ))?;
                        if menu_changed {
                            model.revision = model.revision.wrapping_add(1);
                            bus.send(signal(
                                MENU_PATH,
                                MENU,
                                "LayoutUpdated",
                                vec![Value::U32(model.revision), Value::I32(0)],
                            ))?;
                        }
                    }
                    if let Some(request) =
                        bus.wait_for_message_or_wake(None, Some(worker_wake.as_fd()))?
                    {
                        if request.kind == 1 {
                            let reply = model.handle(&request).unwrap_or_else(|| {
                                Message::error_to(
                                    &request,
                                    "org.freedesktop.DBus.Error.UnknownMethod",
                                    "This tray item does not implement that method.",
                                )
                            });
                            if request.flags & 1 == 0 {
                                bus.send(reply)?;
                            }
                        } else if request.kind == 4
                            && request.sender.as_deref() == Some("org.freedesktop.DBus")
                            && request.addressed() == ("org.freedesktop.DBus", "NameOwnerChanged")
                            && request.body.first().and_then(Value::as_str) == Some(WATCHER)
                            && request
                                .body
                                .get(2)
                                .and_then(Value::as_str)
                                .is_some_and(|owner| !owner.is_empty())
                        {
                            let _ = register(&mut bus, &mut model);
                            bus.set_write_timeout(BUDGET)?;
                        }
                    }
                    for event in model.events.drain(..) {
                        if !events(event) {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                events(Event::Unavailable(error.to_string()));
            }
        });
        Self {
            state,
            wake,
            stopped,
            worker: Some(worker),
        }
    }
    pub fn update(&self, state: State) {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
        let _ = self.wake.wake();
    }
}
impl Drop for Item {
    fn drop(&mut self) {
        self.stopped.stop();
        let _ = self.wake.wake();
        if let Some(worker) = self.worker.take() {
            crate::owned_work::retire_join(worker);
        }
    }
}

struct Model {
    state: State,
    revision: u32,
    events: Vec<Event>,
}
impl Model {
    fn root(&self) -> MenuEntry {
        MenuEntry {
            id: 0,
            label: String::new(),
            enabled: true,
            checked: None,
            children: self.state.menu.clone(),
        }
    }
    fn enabled_action(entries: &[MenuEntry], id: i32) -> bool {
        entries.iter().any(|entry| {
            entry.enabled
                && if entry.id == id {
                    entry.children.is_empty()
                } else {
                    Self::enabled_action(&entry.children, id)
                }
        })
    }
    fn entry(entries: &[MenuEntry], id: i32) -> Option<&MenuEntry> {
        entries.iter().find_map(|entry| {
            if entry.id == id {
                Some(entry)
            } else {
                Self::entry(&entry.children, id)
            }
        })
    }
}
impl CallHandler for Model {
    fn handle(&mut self, request: &Message) -> Option<Message> {
        let path = request.path.as_deref()?;
        let (interface, member) = request.addressed();
        let mut reply = Message::reply_to(request);
        match (path, interface, member) {
            (MENU_PATH, PROPERTIES, "GetAll") if request.body.first()?.as_str()? == MENU => {
                reply.body.push(Value::options([
                    ("Version".into(), Value::U32(3)),
                    ("TextDirection".into(), Value::Str("ltr".into())),
                    ("Status".into(), Value::Str("normal".into())),
                    (
                        "IconThemePath".into(),
                        Value::Array {
                            element: "s".into(),
                            items: vec![],
                        },
                    ),
                ]));
            }
            (PATH, PROPERTIES, "GetAll") if request.body.first()?.as_str()? == ITEM => {
                reply.body.push(self.state.properties())
            }
            (PATH, PROPERTIES, "Get") if request.body.first()?.as_str()? == ITEM => {
                let property = self.state.properties();
                let value = property.entry(request.body.get(1)?.as_str()?)?;
                // a{sv} already wraps this property in one variant.
                reply.body.push(value.clone());
            }
            (PATH, ITEM, "Activate") => self.events.push(Event::Activate),
            (PATH, ITEM, "SecondaryActivate") => self.events.push(Event::SecondaryActivate),
            (PATH, ITEM, "ContextMenu") => {} // the host renders Menu itself
            (PATH, ITEM, "Scroll") => {
                let Value::I32(delta) = request.body.first()? else {
                    return None;
                };
                self.events
                    .push(Event::Scroll(*delta, request.body.get(1)?.as_str()?.into()));
            }
            (MENU_PATH, MENU, "GetLayout") => {
                let Value::I32(id) = request.body.first()? else {
                    return None;
                };
                let Value::I32(depth) = request.body.get(1)? else {
                    return None;
                };
                let root = self.root();
                let entry = if *id == 0 {
                    &root
                } else {
                    Self::entry(&root.children, *id)?
                };
                reply.body = vec![Value::U32(self.revision), entry.layout(*depth)];
            }
            (MENU_PATH, MENU, "AboutToShow") => reply.body.push(Value::Bool(false)),
            (MENU_PATH, MENU, "Event") => {
                let Value::I32(id) = request.body.first()? else {
                    return None;
                };
                if request.body.get(1)?.as_str()? == "clicked"
                    && Self::enabled_action(&self.state.menu, *id)
                {
                    self.events.push(Event::Menu(*id));
                }
            }
            (_, "org.freedesktop.DBus.Peer", "Ping") if path == PATH || path == MENU_PATH => {}
            _ => return None,
        }
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_during_bus_setup_returns_at_once_and_registers_nothing() {
        use std::io::Read;
        let (connect, entered, release, mut peer) = crate::notifications::tests::held_connector();
        let (seen, events) = std::sync::mpsc::channel();
        let item = Item::start(
            State::new("test", "A test app", Icon::named("mail-unread")),
            Arc::default(),
            move |event| seen.send(event).is_ok(),
            connect,
        );
        entered.recv().unwrap();
        // The worker is inside the handshake; dropping must not wait for it.
        drop(item);
        release.send(()).unwrap();
        crate::owned_work::finish_retirements_for_test();
        let mut written = Vec::new();
        peer.read_to_end(&mut written).unwrap();
        assert!(
            written.is_empty(),
            "a dropped item asked for a name or registered"
        );
        assert!(
            events.try_recv().is_err(),
            "a dropped item reported an event"
        );
    }
    fn model() -> Model {
        let mut state = State::new("test", "A test app", Icon::named("mail-unread"));
        state.tooltip = "2 unread messages".into();
        state.menu = vec![
            MenuEntry::action(1, "Refresh"),
            MenuEntry {
                enabled: false,
                ..MenuEntry::action(2, "Disabled")
            },
        ];
        Model {
            state,
            revision: 3,
            events: Vec::new(),
        }
    }
    #[test]
    fn properties_and_menu_have_the_wire_shape_the_desktop_reads() {
        let mut model = model();
        let properties = model
            .handle(&Message::call(
                "",
                PATH,
                PROPERTIES,
                "GetAll",
                vec![Value::Str(ITEM.into())],
            ))
            .unwrap();
        let properties = Message::decode(&properties.encode(1)).unwrap();
        assert_eq!(
            properties.body[0].entry("ItemIsMenu"),
            Some(&Value::Variant(Box::new(Value::Bool(false))))
        );
        let Value::Variant(tip) = properties.body[0].entry("ToolTip").unwrap() else {
            panic!("one variant");
        };
        assert_eq!(tip.signature(), "(sa(iiay)ss)");
        let get = model
            .handle(&Message::call(
                "",
                PATH,
                PROPERTIES,
                "Get",
                vec![Value::Str(ITEM.into()), Value::Str("ItemIsMenu".into())],
            ))
            .unwrap();
        assert_eq!(get.body, [Value::Variant(Box::new(Value::Bool(false)))]);
        let menu = model
            .handle(&Message::call(
                "",
                MENU_PATH,
                MENU,
                "GetLayout",
                vec![
                    Value::I32(0),
                    Value::I32(-1),
                    Value::Array {
                        element: "s".into(),
                        items: Vec::new(),
                    },
                ],
            ))
            .unwrap();
        assert_eq!(
            menu.body.iter().map(Value::signature).collect::<String>(),
            "u(ia{sv}av)"
        );
        assert_eq!(Message::decode(&menu.encode(2)).unwrap().body, menu.body);
    }
    #[test]
    fn activation_and_enabled_menu_rows_deliver_events() {
        let mut model = model();
        model.handle(&Message::call(
            "",
            PATH,
            ITEM,
            "Activate",
            vec![Value::I32(0), Value::I32(0)],
        ));
        for id in [1, 2, 99] {
            model.handle(&Message::call(
                "",
                MENU_PATH,
                MENU,
                "Event",
                vec![
                    Value::I32(id),
                    Value::Str("clicked".into()),
                    Value::Variant(Box::new(Value::I32(0))),
                    Value::U32(0),
                ],
            ));
        }
        assert_eq!(model.events, [Event::Activate, Event::Menu(1)]);
    }
    #[test]
    fn malformed_pixmaps_are_omitted_and_badges_use_network_argb() {
        assert!(Icon {
            size: 128,
            pixels: vec![0],
            name: String::new()
        }
        .pixmaps()
        .as_items()
        .unwrap()
        .is_empty());
        let icon = Icon::badge("2", 0xff123456);
        assert_eq!(icon.pixmaps().signature(), "a(iiay)");
        assert!(icon
            .pixels
            .as_chunks::<4>()
            .0
            .contains(&[0xff, 0x12, 0x34, 0x56]));
        // The same frame retention as every other shared/app paint test.
        let mut canvas_pixels = icon.pixels.clone();
        for pixel in canvas_pixels.as_chunks_mut::<4>().0 {
            pixel.reverse();
        }
        crate::frame_png::keep(&canvas_pixels, 32, 32, 1);
    }
    #[test]
    fn a_disabled_submenu_cannot_deliver_a_child_action() {
        let mut model = model();
        model.state.menu.push(MenuEntry {
            children: vec![MenuEntry::action(4, "Child")],
            enabled: false,
            ..MenuEntry::action(3, "Parent")
        });
        let call = Message::call(
            "",
            MENU_PATH,
            MENU,
            "Event",
            vec![
                Value::I32(4),
                Value::Str("clicked".into()),
                Value::Variant(Box::new(Value::I32(0))),
                Value::U32(0),
            ],
        );
        model.handle(&call);
        assert!(model.events.is_empty());
        model.state.menu[2].enabled = true;
        model.handle(&call);
        assert_eq!(model.events, [Event::Menu(4)]);
    }
}
