use super::*;
use crate::desktop_protocol::RepositoryApplication;
use smithay::reexports::wayland_server::protocol::wl_pointer;
use std::os::unix::process::ExitStatusExt;

const EVERY_CURSOR_ICON: &[CursorIcon] = &[
    CursorIcon::Default,
    CursorIcon::ContextMenu,
    CursorIcon::Help,
    CursorIcon::Pointer,
    CursorIcon::Progress,
    CursorIcon::Wait,
    CursorIcon::Cell,
    CursorIcon::Crosshair,
    CursorIcon::Text,
    CursorIcon::VerticalText,
    CursorIcon::Alias,
    CursorIcon::Copy,
    CursorIcon::Move,
    CursorIcon::NoDrop,
    CursorIcon::NotAllowed,
    CursorIcon::Grab,
    CursorIcon::Grabbing,
    CursorIcon::EResize,
    CursorIcon::NResize,
    CursorIcon::NeResize,
    CursorIcon::NwResize,
    CursorIcon::SResize,
    CursorIcon::SeResize,
    CursorIcon::SwResize,
    CursorIcon::WResize,
    CursorIcon::EwResize,
    CursorIcon::NsResize,
    CursorIcon::NeswResize,
    CursorIcon::NwseResize,
    CursorIcon::ColResize,
    CursorIcon::RowResize,
    CursorIcon::AllScroll,
    CursorIcon::ZoomIn,
    CursorIcon::ZoomOut,
    CursorIcon::DndAsk,
    CursorIcon::AllResize,
];

#[test]
fn every_cursor_a_desktop_can_draw_is_one_a_client_can_ask_for() {
    let asked = EVERY_CURSOR_ICON
        .iter()
        .map(|icon| pointer_cursor_for(*icon))
        .collect::<Vec<_>>();
    assert_eq!(
        asked.len(),
        asked.iter().collect::<std::collections::HashSet<_>>().len(),
        "two shapes arrive under one name, so one of them cannot be asked for"
    );
    for cursor in PointerCursor::EVERY {
        // Hiding and supplying a surface both use core `wl_pointer`
        // requests rather than naming shapes, so neither belongs in the
        // cursor-shape extension's list.
        if matches!(cursor, PointerCursor::Hidden | PointerCursor::ClientSurface) {
            continue;
        }
        assert!(
            asked.contains(cursor),
            "{cursor:?} can be drawn but not asked for"
        );
    }
}

/// A shape from a later edition of the standard than this broker knows is
/// reported as the ordinary pointer rather than guessed at, because the
/// desktop draws whatever it is handed and a guess would be drawn too.
#[test]
fn an_unknown_shape_arrives_as_the_ordinary_pointer() {
    assert_eq!(
        pointer_cursor_for(CursorIcon::Default),
        PointerCursor::Default
    );
}

struct PointerWireState;

impl Dispatch<wl_pointer::WlPointer, ()> for PointerWireState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_pointer::WlPointer,
        _request: wl_pointer::Request,
        _data: &(),
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

#[derive(Debug)]
struct WireEvent {
    object_id: u32,
    opcode: u16,
    payload: Vec<u8>,
}

fn wire_events(mut bytes: &[u8]) -> Vec<WireEvent> {
    let mut events = Vec::new();
    while !bytes.is_empty() {
        assert!(bytes.len() >= 8, "truncated Wayland event header");
        let object_id = u32::from_ne_bytes(bytes[..4].try_into().unwrap());
        let header = u32::from_ne_bytes(bytes[4..8].try_into().unwrap());
        let size = usize::from((header >> 16) as u16);
        assert!(
            size >= 8 && size % 4 == 0,
            "invalid Wayland event size {size}"
        );
        assert!(bytes.len() >= size, "truncated Wayland event payload");
        events.push(WireEvent {
            object_id,
            opcode: header as u16,
            payload: bytes[8..size].to_vec(),
        });
        bytes = &bytes[size..];
    }
    events
}

fn read_available(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut block = [0_u8; 64 * 1024];
    loop {
        match stream.read(&mut block) {
            Ok(0) => return Ok(bytes),
            Ok(read) => bytes.extend_from_slice(&block[..read]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(bytes),
            Err(error) => return Err(error),
        }
    }
}

fn read_wayland_events_before(
    stream: &mut UnixStream,
    minimum_bytes: usize,
    deadline: Instant,
) -> Vec<WireEvent> {
    let mut bytes = Vec::new();
    loop {
        bytes.extend(read_available(stream).expect("read synthetic Wayland client"));
        if bytes.len() >= minimum_bytes
            || !seeddesk_wait::ready(&*stream, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .expect("wait for the synthetic Wayland client's events")
        {
            break;
        }
    }
    assert!(
        bytes.len() >= minimum_bytes,
        "received only {} of at least {minimum_bytes} Wayland bytes",
        bytes.len()
    );
    wire_events(&bytes)
}

/// An account session at fixed paths. Its layout is only named, never
/// created, so tests that need real files bring their own home.
pub(super) fn test_session() -> ApplicationSession {
    ApplicationSession {
        runtime_export_launcher: Default::default(),
        layout: crate::locations::RuntimeLocations::test_account_at(
            1000,
            Path::new("/home/seedtest"),
            Path::new("/run/user/1000/seeddesk"),
        ),
        user: "seedtest".to_owned(),
        uid: 1000,
        gid: 1000,
        home: PathBuf::from("/home/seedtest"),
        run_id: "6f1d2c3b-4a59-4e6f-8d7c-1b2a3c4d5e6f".to_owned(),
        harness: None,
    }
}

pub(super) fn empty_repository_catalog(build_id: &str) -> RepositoryCatalog {
    RepositoryCatalog {
        schema: crate::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: build_id.to_owned(),
        applications: Vec::new(),
    }
}

pub(super) fn repository_app(identifier: &str, title: &str) -> RepositoryApplication {
    RepositoryApplication {
        id: identifier.to_owned(),
        repository: None,
        title: title.to_owned(),
        description: format!("{title} description"),
        keywords: Vec::new(),
        locales: Default::default(),
        artifact: format!("app-{identifier}"),
        icon_png: Vec::new(),
        width: 640,
        height: 480,
        background: false,
        open_path: false,
        command_argv: false,
        xwayland: false,
        type_ahead: false,
        noninteractive: false,
        unlisted: false,
        open_types: Vec::new(),
        open_extensions: Vec::new(),
        places: Vec::new(),
        capabilities: Default::default(),
    }
}

pub(super) fn direct_registry_test_build_id(
    path: &Path,
    _label: &str,
    _session: &ApplicationSession,
    _deadline: Option<&OperationDeadline>,
) -> Result<String> {
    assert!(path.is_file());
    Ok("new-app-build".to_owned())
}

pub(super) fn unexpected_registry_build_id_probe(
    _path: &Path,
    _label: &str,
    _session: &ApplicationSession,
    _deadline: Option<&OperationDeadline>,
) -> Result<String> {
    panic!("an off-loop prepared build identity must not be probed again during commit")
}

fn pointer_signature(
    location: (f64, f64),
    focus: Option<(u32, (f64, f64))>,
) -> PointerDeliverySignature<u32> {
    PointerDeliverySignature {
        location: crate::model::Point {
            x: location.0,
            y: location.1,
        },
        focus: focus.map(|(surface, origin)| PointerFocusSignature {
            surface,
            origin,
            scale: 1.0,
        }),
    }
}

#[test]
fn pointer_backpressure_keeps_most_of_every_socket_as_nonreplaceable_reserve() {
    assert_eq!(pointer_backpressure_watermarks(212_992), (53_248, 26_624));
    assert_eq!(pointer_backpressure_watermarks(425_984), (65_536, 32_768));
    assert_eq!(pointer_backpressure_watermarks(64 * 1024), (16_384, 8_192));
}

#[test]
fn pointer_backpressure_retains_only_the_newest_absolute_position() {
    let mut pending = None;
    assert_eq!(coalesce_pointer_motion(&mut pending, 10, true), None);
    assert_eq!(pending, Some(10));
    assert_eq!(coalesce_pointer_motion(&mut pending, 20, true), None);
    assert_eq!(pending, Some(20));
    assert_eq!(coalesce_pointer_motion(&mut pending, 30, false), Some(30));
    assert_eq!(pending, None);
}

#[test]
fn a_scroll_nobody_holds_focus_for_is_counted_apart_from_a_delivered_one() {
    assert_eq!(
        pointer_scroll_outcome(false, false),
        Counter::PointerScrollsUnfocused
    );
    assert_eq!(
        pointer_scroll_outcome(false, true),
        Counter::PointerScrollsDelivered
    );
}

#[test]
fn a_modal_plane_claims_a_scroll_whatever_the_seat_is_focused_on() {
    for focused in [false, true] {
        assert_eq!(
            pointer_scroll_outcome(true, focused),
            Counter::PointerScrollsClaimed
        );
    }
}

#[test]
fn every_scroll_is_accounted_for_exactly_once() {
    let outcomes = [
        pointer_scroll_outcome(false, false),
        pointer_scroll_outcome(false, true),
        pointer_scroll_outcome(true, false),
        pointer_scroll_outcome(true, true),
    ];
    // Three distinct counts over four inputs: the two claimed cases are
    // deliberately the same one. Were any other pair to collapse, a
    // scroll that reached nobody would read as one that reached a client.
    let distinct = outcomes.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(distinct.len(), 3);
    for outcome in outcomes {
        assert_ne!(outcome, Counter::PointerScrolls);
    }
}

#[test]
fn a_button_nobody_holds_focus_for_is_counted_apart_from_a_delivered_one() {
    assert_eq!(
        pointer_button_outcome(false, false),
        Counter::PointerButtonsUnfocused
    );
    assert_eq!(
        pointer_button_outcome(false, true),
        Counter::PointerButtonsDelivered
    );
}

#[test]
fn a_modal_plane_claims_a_button_transition_whatever_the_seat_is_focused_on() {
    for focused in [false, true] {
        assert_eq!(
            pointer_button_outcome(true, focused),
            Counter::PointerButtonsClaimed
        );
    }
}

#[test]
fn every_button_transition_is_accounted_for_exactly_once() {
    let outcomes = [
        pointer_button_outcome(false, false),
        pointer_button_outcome(false, true),
        pointer_button_outcome(true, false),
        pointer_button_outcome(true, true),
    ];
    let distinct = outcomes.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(distinct.len(), 3);
    for outcome in outcomes {
        assert_ne!(outcome, Counter::PointerButtons);
    }
}

#[test]
fn identical_pointer_delivery_is_coalesced() {
    let route = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    assert!(pointer_delivery_is_redundant(
        Some(&route),
        Some(&7),
        &route,
        false,
    ));
}

#[test]
fn pointer_motion_is_never_coalesced() {
    let delivered = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    let moved = pointer_signature((10.25, 20.0), Some((7, (2.0, 3.0))));
    assert!(!pointer_delivery_is_redundant(
        Some(&delivered),
        Some(&7),
        &moved,
        false,
    ));
}

#[test]
fn pointer_surface_transition_is_never_coalesced() {
    let delivered = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    for requested in [
        pointer_signature((10.0, 20.0), Some((8, (2.0, 3.0)))),
        pointer_signature((10.0, 20.0), None),
    ] {
        assert!(!pointer_delivery_is_redundant(
            Some(&delivered),
            requested.focus.as_ref().map(|focus| &focus.surface),
            &requested,
            false,
        ));
    }
}

#[test]
fn moved_surface_origin_reannounces_local_pointer_coordinates() {
    let delivered = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    let moved_surface = pointer_signature((10.0, 20.0), Some((7, (3.0, 3.0))));
    assert!(!pointer_delivery_is_redundant(
        Some(&delivered),
        Some(&7),
        &moved_surface,
        false,
    ));
}

#[test]
fn seat_focus_disagreement_forces_pointer_repair() {
    let route = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    assert!(!pointer_delivery_is_redundant(
        Some(&route),
        Some(&6),
        &route,
        false,
    ));
    assert!(!pointer_delivery_is_redundant(
        Some(&route),
        None,
        &route,
        false,
    ));
}

#[test]
fn first_pointer_delivery_and_first_leave_are_not_coalesced() {
    let focused = pointer_signature((10.0, 20.0), Some((7, (2.0, 3.0))));
    let unfocused = pointer_signature((10.0, 20.0), None);
    assert!(!pointer_delivery_is_redundant(
        None,
        Some(&7),
        &focused,
        false,
    ));
    assert!(!pointer_delivery_is_redundant(
        None, None, &unfocused, false,
    ));
}

#[test]
fn an_implicit_grab_does_not_defeat_identical_delivery_coalescing() {
    let delivered = pointer_signature((10.0, 20.0), Some((8, (2.0, 3.0))));

    assert!(pointer_delivery_is_redundant(
        Some(&delivered),
        Some(&7),
        &delivered,
        true,
    ));
    assert!(
        !pointer_delivery_is_redundant(Some(&delivered), Some(&7), &delivered, false,),
        "ending the grab must repair the seat's stale focus"
    );
}

/// Taking over the press on a client-initiated window move prevents the client from misreading
/// window displacement as pointer motion across its own surface.
#[test]
fn a_move_request_takes_over_the_press_made_on_the_window_it_moves() {
    assert!(a_move_takes_over_its_press(true, Some(4), 4));
}

/// A move request on one window must not steal a press held on another window, or the held window
/// would stop receiving pointer events.
#[test]
fn a_press_on_another_window_is_not_the_one_a_move_hands_over() {
    assert!(!a_move_takes_over_its_press(true, Some(7), 4));
    assert!(!a_move_takes_over_its_press(true, None, 4));
}

/// Only a physical press is handed over. A popup grab and a drag-and-drop are
/// gestures the client took the pointer over with, and a move request neither
/// names nor ends one of those.
#[test]
fn a_move_request_never_takes_over_a_grab_the_client_asked_for() {
    assert!(!a_move_takes_over_its_press(false, Some(4), 4));
}

/// Guards browser right-click menus: if a popup maps under the cursor while the button is held,
/// routing the release to the menu would activate the item beneath it.
#[test]
fn a_menu_opening_under_a_held_button_does_not_take_its_release() {
    assert!(!pointer_route_may_move(
        PointerRouteChange::DesktopMoved,
        true,
        true
    ));
}

#[test]
fn dragging_from_a_menu_button_into_its_menu_still_moves_the_route() {
    for buttons_held in [false, true] {
        assert!(pointer_route_may_move(
            PointerRouteChange::PointerMoved,
            buttons_held,
            true
        ));
    }
}

/// The same right-click one tremor later. Nothing about the menu changed —
/// it is still the surface that came to a cursor that asked for it — so the
/// hand moving the mouse a hair must not hand it the release either.
#[test]
fn a_menu_standing_over_the_press_keeps_the_release_off_itself() {
    assert!(held_press_keeps_its_route(Some(&"menu"), Some(&"menu")));
}

/// The other half of the same drag: the menu the press opened stands below
/// the button that was pressed, so the point of the press is still the
/// window underneath and the pointer really does travel into the menu.
#[test]
fn a_menu_the_pointer_travels_into_takes_the_route() {
    assert!(!held_press_keeps_its_route(Some(&"menu"), Some(&"window")));
}

/// A pointer dragged clear of every surface has to reach the client that
/// owns the press as a leave, not be mistaken for one holding a route.
#[test]
fn a_pointer_over_nothing_holds_no_route() {
    assert!(!held_press_keeps_its_route::<&str>(None, None));
}

/// A press that dismissed a popup grab leaves the seat holding nothing at
/// all. There is no press to protect there, and refusing to read the route
/// would leave the pointer over a surface nothing has been told about.
#[test]
fn a_seat_holding_nothing_is_always_read_again() {
    assert!(pointer_route_may_move(
        PointerRouteChange::DesktopMoved,
        true,
        false
    ));
}

/// With no button down there is no press whose release is owed to anyone,
/// so a window, menu, or tray icon that appears under a resting pointer is
/// what a click there reaches.
#[test]
fn a_surface_appearing_under_a_free_pointer_takes_the_route() {
    for seat_holds_a_surface in [false, true] {
        assert!(pointer_route_may_move(
            PointerRouteChange::DesktopMoved,
            false,
            seat_holds_a_surface
        ));
    }
}

// Worker owns the display so timeout or unwind won't deadlock dropping it while libwayland holds
// its lock.
fn run_wayland_lifetime_regression(run: impl FnOnce() + Send + 'static) {
    let (finished, completion) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        let _ = finished.send(result);
    });
    let result = completion
        .recv_timeout(Duration::from_secs(30))
        .expect("Wayland lifetime regression stalled");
    worker.join().unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn wayland_client_iteration_visits_each_live_client_once() {
    seeddesk_test_seal::seal_test!();
    run_wayland_lifetime_regression(|| {
        let display: Display<()> = Display::new().unwrap();
        let mut handle = display.handle();
        let mut peers = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..2 {
            let (peer, server) = UnixStream::pair().unwrap();
            peers.push(peer);
            expected.push(
                handle
                    .insert_client(server, Arc::new(ClientState::default()))
                    .unwrap()
                    .id(),
            );
        }
        let mut visited = Vec::new();
        handle.backend_handle().with_all_clients(|client| {
            assert!(
                !visited.contains(&client),
                "client iteration returned the same client twice"
            );
            visited.push(client);
        });
        assert_eq!(visited.len(), expected.len());
        assert!(expected.iter().all(|client| visited.contains(client)));
    });
}

fn encode_wayland_wire_request(sender_id: u32, opcode: u16, payload: &[u8]) -> Vec<u8> {
    assert_eq!(
        payload.len() % 4,
        0,
        "Wayland wire request payload must be 4-byte aligned"
    );
    let size = u32::try_from(8 + payload.len()).expect("Wayland request size fits in u32");
    let mut bytes = Vec::with_capacity(8 + payload.len());
    bytes.extend_from_slice(&sender_id.to_ne_bytes());
    bytes.extend_from_slice(&((size << 16) | u32::from(opcode)).to_ne_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn encode_wayland_wire_string(value: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let len_with_nul = u32::try_from(value.len() + 1).expect("Wayland string length fits in u32");
    bytes.extend_from_slice(&len_with_nul.to_ne_bytes());
    bytes.extend_from_slice(value.as_bytes());
    bytes.push(0);
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    bytes
}

fn encode_bind_wl_compositor(registry_id: u32, global_name: u32, new_id: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&global_name.to_ne_bytes());
    payload.extend_from_slice(&encode_wayland_wire_string("wl_compositor"));
    payload.extend_from_slice(&1_u32.to_ne_bytes());
    payload.extend_from_slice(&new_id.to_ne_bytes());
    encode_wayland_wire_request(registry_id, 0, &payload)
}

struct TestObjectData {
    dropped: Option<Arc<AtomicUsize>>,
}

impl TestObjectData {
    fn noop() -> Arc<Self> {
        Arc::new(Self { dropped: None })
    }

    fn counting(dropped: &Arc<AtomicUsize>) -> Arc<Self> {
        Arc::new(Self {
            dropped: Some(Arc::clone(dropped)),
        })
    }
}

impl Drop for TestObjectData {
    fn drop(&mut self) {
        if let Some(dropped) = &self.dropped {
            dropped.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl smithay::reexports::wayland_server::backend::ObjectData<()> for TestObjectData {
    fn request(
        self: Arc<Self>,
        _handle: &smithay::reexports::wayland_server::backend::Handle,
        _data: &mut (),
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _msg: smithay::reexports::wayland_server::backend::protocol::Message<
            smithay::reexports::wayland_server::backend::ObjectId,
            OwnedFd,
        >,
    ) -> Option<Arc<dyn smithay::reexports::wayland_server::backend::ObjectData<()>>> {
        None
    }

    fn destroyed(
        self: Arc<Self>,
        _handle: &smithay::reexports::wayland_server::backend::Handle,
        _data: &mut (),
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _object_id: smithay::reexports::wayland_server::backend::ObjectId,
    ) {
    }
}

#[track_caller]
fn compositor_global_display(
    global: Arc<dyn smithay::reexports::wayland_server::backend::GlobalHandler<()>>,
) -> (Display<()>, UnixStream) {
    use smithay::reexports::wayland_server::{protocol::wl_compositor::WlCompositor, Resource};

    let display: Display<()> = Display::new().unwrap();
    let mut handle = display.handle();
    handle
        .backend_handle()
        .create_global(WlCompositor::interface(), 1, global);
    let (peer, server) = UnixStream::pair().unwrap();
    handle
        .insert_client(server, Arc::new(ClientState::default()))
        .unwrap();
    (display, peer)
}

#[test]
fn wayland_post_error_delivers_percent_sequences_literally() {
    use smithay::reexports::wayland_server::backend::{
        ClientId, GlobalHandler, GlobalId, Handle, ObjectData, ObjectId,
    };

    struct CaptureBoundGlobal(Arc<Mutex<Option<ObjectId>>>);

    impl GlobalHandler<()> for CaptureBoundGlobal {
        fn bind(
            self: Arc<Self>,
            _handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            _global_id: GlobalId,
            object_id: ObjectId,
        ) -> Arc<dyn ObjectData<()>> {
            *self.0.lock().unwrap() = Some(object_id);
            TestObjectData::noop()
        }
    }

    let expected_message = "literal %s%n%x%% protocol error";
    let bound = Arc::new(Mutex::new(None));
    let (display, mut peer) =
        compositor_global_display(Arc::new(CaptureBoundGlobal(Arc::clone(&bound))));
    let expected_object_id = {
        let mut display = display;
        let handle = display.handle();
        // wl_display.get_registry(new_id=2) followed by wl_registry.bind(1, "wl_compositor", 1, 3).
        let mut requests = encode_wayland_wire_request(1, 1, &2_u32.to_ne_bytes());
        requests.extend_from_slice(&encode_bind_wl_compositor(2, 1, 3));
        peer.write_all(&requests).unwrap();

        display.dispatch_clients(&mut ()).unwrap();
        let object_id = bound
            .lock()
            .unwrap()
            .clone()
            .expect("client bound wl_compositor");

        handle.backend_handle().post_error(
            object_id.clone(),
            42,
            CString::new(expected_message).unwrap(),
        );
        display.flush_clients().unwrap();
        object_id.protocol_id()
    };

    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut raw = Vec::new();
    peer.read_to_end(&mut raw).unwrap();
    let events = wire_events(&raw);
    let error_event = events
        .iter()
        .find(|event| event.object_id == 1 && event.opcode == 0)
        .expect("server sent wl_display.error");
    assert!(
        error_event.payload.len() >= 12,
        "wl_display.error payload truncated"
    );
    let error_object_id = u32::from_ne_bytes(error_event.payload[0..4].try_into().unwrap());
    let error_code = u32::from_ne_bytes(error_event.payload[4..8].try_into().unwrap());
    let message_len = u32::from_ne_bytes(error_event.payload[8..12].try_into().unwrap()) as usize;
    assert_eq!(error_object_id, expected_object_id);
    assert_eq!(error_code, 42);
    assert!(message_len > 0);
    assert!(error_event.payload.len() >= 12 + message_len);
    assert_eq!(error_event.payload[12 + message_len - 1], 0);
    let received_message =
        std::str::from_utf8(&error_event.payload[12..12 + message_len - 1]).unwrap();
    assert_eq!(received_message, expected_message);
}

#[test]
fn wayland_global_bind_handles_synchronous_resource_destruction() {
    use smithay::reexports::wayland_server::backend::{
        ClientId, GlobalHandler, GlobalId, Handle, InvalidId, ObjectData, ObjectId,
    };

    struct DestroyingBindHandler {
        bound_ids: Arc<Mutex<Vec<ObjectId>>>,
        dropped: Arc<AtomicUsize>,
    }

    impl GlobalHandler<()> for DestroyingBindHandler {
        fn bind(
            self: Arc<Self>,
            handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            _global_id: GlobalId,
            object_id: ObjectId,
        ) -> Arc<dyn ObjectData<()>> {
            self.bound_ids.lock().unwrap().push(object_id.clone());
            handle
                .destroy_object::<()>(&object_id)
                .expect("destroy newly bound resource synchronously");
            TestObjectData::counting(&self.dropped)
        }
    }

    let bound_ids = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (mut display, mut peer) = compositor_global_display(Arc::new(DestroyingBindHandler {
        bound_ids: Arc::clone(&bound_ids),
        dropped: Arc::clone(&dropped),
    }));
    let handle = display.handle();

    let mut requests = encode_wayland_wire_request(1, 1, &2_u32.to_ne_bytes());
    for new_id in 3_u32..11 {
        requests.extend_from_slice(&encode_bind_wl_compositor(2, 1, new_id));
    }
    peer.write_all(&requests).unwrap();

    display.dispatch_clients(&mut ()).unwrap();

    let bound = bound_ids.lock().unwrap();
    assert_eq!(bound.len(), 8);
    for id in bound.iter() {
        assert!(matches!(
            handle.backend_handle().object_info(id.clone()),
            Err(InvalidId)
        ));
    }
    assert_eq!(
        dropped.load(Ordering::Acquire),
        8,
        "returned ObjectData for already-destroyed bound resources must be dropped cleanly"
    );
}

#[test]
fn wayland_request_new_id_handles_synchronous_child_destruction() {
    use smithay::reexports::wayland_server::backend::{
        protocol::{Argument, Message},
        ClientId, GlobalHandler, GlobalId, Handle, InvalidId, ObjectData, ObjectId,
    };

    struct SelfDestroyingSurfaceData {
        destroyed_called: Arc<AtomicBool>,
        dropped: Arc<AtomicUsize>,
    }

    impl Drop for SelfDestroyingSurfaceData {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    impl ObjectData<()> for SelfDestroyingSurfaceData {
        fn request(
            self: Arc<Self>,
            handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            msg: Message<ObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData<()>>> {
            assert_eq!(msg.opcode, 0, "expected wl_surface.destroy");
            handle
                .destroy_object::<()>(&msg.sender_id)
                .expect("destroy sender synchronously inside destructor request");
            None
        }

        fn destroyed(
            self: Arc<Self>,
            _handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            _object_id: ObjectId,
        ) {
            self.destroyed_called.store(true, Ordering::Release);
        }
    }

    struct CompositorObjectData {
        created_ids: Arc<Mutex<Vec<ObjectId>>>,
        dropped: Arc<AtomicUsize>,
        surface_destroyed: Arc<AtomicBool>,
    }

    impl ObjectData<()> for CompositorObjectData {
        fn request(
            self: Arc<Self>,
            handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            msg: Message<ObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData<()>>> {
            assert_eq!(msg.opcode, 0, "expected wl_compositor.create_surface");
            let child_id = match msg.args.first() {
                Some(Argument::NewId(id)) => id.clone(),
                other => panic!("expected NewId argument, got {other:?}"),
            };
            let mut created = self.created_ids.lock().unwrap();
            let index = created.len();
            created.push(child_id.clone());
            drop(created);

            match index {
                0 => {
                    handle
                        .destroy_object::<()>(&child_id)
                        .expect("destroy child resource synchronously");
                    Some(TestObjectData::counting(&self.dropped))
                }
                1 => {
                    handle
                        .destroy_object::<()>(&child_id)
                        .expect("destroy child resource synchronously");
                    None
                }
                2 => {
                    // Keep child alive so a subsequent wl_surface.destroy exercises
                    // synchronous sender destruction inside a destructor request.
                    Some(Arc::new(SelfDestroyingSurfaceData {
                        destroyed_called: Arc::clone(&self.surface_destroyed),
                        dropped: Arc::clone(&self.dropped),
                    }))
                }
                _ => panic!("unexpected create_surface request index {index}"),
            }
        }

        fn destroyed(
            self: Arc<Self>,
            _handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            _object_id: ObjectId,
        ) {
        }
    }

    struct CompositorGlobalHandler {
        created_ids: Arc<Mutex<Vec<ObjectId>>>,
        dropped: Arc<AtomicUsize>,
        surface_destroyed: Arc<AtomicBool>,
    }

    impl GlobalHandler<()> for CompositorGlobalHandler {
        fn bind(
            self: Arc<Self>,
            _handle: &Handle,
            _data: &mut (),
            _client_id: ClientId,
            _global_id: GlobalId,
            _object_id: ObjectId,
        ) -> Arc<dyn ObjectData<()>> {
            Arc::new(CompositorObjectData {
                created_ids: Arc::clone(&self.created_ids),
                dropped: Arc::clone(&self.dropped),
                surface_destroyed: Arc::clone(&self.surface_destroyed),
            })
        }
    }

    let created_ids = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicUsize::new(0));
    let surface_destroyed = Arc::new(AtomicBool::new(false));
    let (mut display, mut peer) = compositor_global_display(Arc::new(CompositorGlobalHandler {
        created_ids: Arc::clone(&created_ids),
        dropped: Arc::clone(&dropped),
        surface_destroyed: Arc::clone(&surface_destroyed),
    }));
    let handle = display.handle();

    let mut requests = encode_wayland_wire_request(1, 1, &2_u32.to_ne_bytes());
    requests.extend_from_slice(&encode_bind_wl_compositor(2, 1, 3));
    // wl_compositor.create_surface(new_id=4, 5, 6)
    requests.extend_from_slice(&encode_wayland_wire_request(3, 0, &4_u32.to_ne_bytes()));
    requests.extend_from_slice(&encode_wayland_wire_request(3, 0, &5_u32.to_ne_bytes()));
    requests.extend_from_slice(&encode_wayland_wire_request(3, 0, &6_u32.to_ne_bytes()));
    // wl_surface@6.destroy()
    requests.extend_from_slice(&encode_wayland_wire_request(6, 0, &[]));
    peer.write_all(&requests).unwrap();

    display.dispatch_clients(&mut ()).unwrap();

    let created = created_ids.lock().unwrap();
    assert_eq!(created.len(), 3);
    for id in created.iter() {
        assert!(matches!(
            handle.backend_handle().object_info(id.clone()),
            Err(InvalidId)
        ));
    }
    assert!(
        surface_destroyed.load(Ordering::Acquire),
        "self-destroyed surface must still deliver its pending destructor notification"
    );
    assert_eq!(
        dropped.load(Ordering::Acquire),
        2,
        "child ObjectData instances for both synchronously destroyed and self-destroyed resources must be dropped cleanly"
    );
}

#[test]
fn xwayland_worker_preparation_leaves_the_display_untouched_until_loop_adoption() {
    seeddesk_test_seal::seal_test!();
    run_wayland_lifetime_regression(|| {
        for adopt in [false, true] {
            let display: Display<()> = Display::new().unwrap();
            let handle = display.handle();
            let (reaped, reap_done) = std::sync::mpsc::channel();
            // Preparation owns no display handle. The launcher double retains
            // the child's endpoint until the server closes its connection.
            let prepared = thread::spawn(move || {
                XWayland::prepare_with_launcher(
                    123,
                    vec![],
                    std::iter::empty::<(&str, &str)>(),
                    Stdio::null(),
                    Stdio::null(),
                    |_| (),
                    move |command, descriptors| {
                        // The server's own command names no descriptor: the
                        // launcher hands each over and names it itself.
                        assert!(command.get_envs().all(|(key, _)| key != "WAYLAND_SOCKET"));
                        assert!(command
                            .get_args()
                            .all(|argument| !argument.to_string_lossy().ends_with("fd")));
                        let peer = descriptors.wayland.try_clone_to_owned().unwrap();
                        let mut peer = UnixStream::from(peer);
                        Ok(smithay::xwayland::XWaylandProcess::new(move || {
                            let mut bytes = [0; 32];
                            while peer.read(&mut bytes)? != 0 {}
                            let _ = reaped.send(());
                            Ok(ExitStatus::from_raw(0))
                        }))
                    },
                )
                .unwrap()
            })
            .join()
            .unwrap();
            let count_clients = || {
                let mut clients = 0;
                handle.backend_handle().with_all_clients(|_| {
                    clients += 1;
                    assert!(clients <= 1, "client iteration repeated its one client");
                });
                clients
            };
            assert_eq!(
                count_clients(),
                0,
                "a launch worker registered a Wayland client before loop adoption"
            );
            if adopt {
                let (server, client) = prepared.adopt(&handle).unwrap();
                assert_eq!(
                    count_clients(),
                    1,
                    "loop adoption did not register its client"
                );
                drop(server);
                drop(client);
            } else {
                drop(prepared);
            }
            reap_done
                .recv()
                .expect("server cleanup did not retire its process");
            assert_eq!(count_clients(), 0, "server cleanup retained a client");
        }
    });
}

#[test]
fn fatal_wayland_errors_are_observed_before_libwayland_disconnects_the_client() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK
        .lock()
        .expect("local socket test lock");
    let mut display: Display<()> = Display::new().expect("create test Wayland display");
    let mut display_handle = display.handle();
    let _observer =
        WaylandDisplayObserver::install(&display_handle).expect("install display observer");
    let (mut client, server) = UnixStream::pair().expect("create test Wayland connection");
    display_handle
        .insert_client(server, Arc::new(ClientState::default()))
        .expect("insert test Wayland client");
    let observed_before = WAYLAND_PROTOCOL_ERRORS_OBSERVED.load(Ordering::SeqCst);

    // A Wayland request header is its object ID followed by its byte size
    // and opcode. Object 999 has never existed, so libwayland must emit a
    // fatal wl_display.error without calling any application dispatcher.
    let mut invalid_request = 999_u32.to_ne_bytes().to_vec();
    invalid_request.extend_from_slice(&(8_u32 << 16).to_ne_bytes());
    client
        .write_all(&invalid_request)
        .expect("send invalid Wayland request");
    display
        .dispatch_clients(&mut ())
        .expect("dispatch invalid Wayland request");

    assert!(
        WAYLAND_PROTOCOL_ERRORS_OBSERVED.load(Ordering::SeqCst) > observed_before,
        "the fatal error event passed through libwayland without a durable diagnostic"
    );
}

#[test]
fn wayland_backpressure_threshold_is_visible_in_the_kernel_send_queue() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut sender, _receiver) = UnixStream::pair().expect("create test client socket");
    sender
        .set_nonblocking(true)
        .expect("make test client socket nonblocking");
    let block = [0_u8; 4096];
    let mut reached_backpressure = false;
    for _ in 0..4096 {
        match sender.write(&block) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                reached_backpressure = true;
                break;
            }
            Err(error) => panic!("fill test client socket: {error}"),
        }
    }
    assert!(
        reached_backpressure,
        "the unread peer must eventually apply backpressure"
    );
    let mut queued: libc::c_int = 0;
    assert_eq!(
        unsafe { libc::ioctl(sender.as_raw_fd(), libc::TIOCOUTQ, &raw mut queued) },
        0
    );
    assert!(
        queued >= WAYLAND_BACKPRESSURE_WARNING_BYTES,
        "{queued} queued bytes must cross the diagnostic threshold"
    );
}

#[test]
fn slow_wayland_pointer_client_gets_one_ordered_catchup_without_harming_its_peer() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let display: Display<PointerWireState> = Display::new().expect("create pointer wire display");
    let mut display_handle = display.handle();
    let observer =
        WaylandDisplayObserver::install(&display_handle).expect("install display observer");
    let registry = observer.clients();

    let mut add_client = |send_buffer: Option<libc::c_int>| {
        let (peer, server) = UnixStream::pair().expect("create Wayland connection");
        peer.set_nonblocking(true).expect("make peer nonblocking");
        server
            .set_nonblocking(true)
            .expect("make server socket nonblocking");
        let fd = server.as_raw_fd();
        let client = display_handle
            .insert_client(server, Arc::new(ClientState::default()))
            .expect("insert Wayland client");
        let applied_buffer = send_buffer.map(|size| {
            set_wayland_socket_send_buffer(fd, size).expect("set old-size Wayland send buffer")
        });
        let backpressure = backpressure_for_client(&registry, &display_handle, &client.id())
            .expect("display observer must register every inserted client");
        let pointer = client
            .create_resource::<wl_pointer::WlPointer, (), PointerWireState>(&display_handle, 5, ())
            .expect("create client's pointer");
        (peer, fd, backpressure, pointer, applied_buffer)
    };
    // Linux doubles SO_SNDBUF for kernel accounting (106,496 yields 212,992 bytes); use the
    // measured value below so host socket clamps do not break the test.
    let (mut slow_peer, slow_fd, slow_state, slow_pointer, slow_send_buffer) =
        add_client(Some(106_496));
    let slow_send_buffer = slow_send_buffer.unwrap();
    let (mut fast_peer, _, _, fast_pointer, _) = add_client(None);

    const POINTER_MOTION_AND_FRAME_BYTES: usize = 28;
    let injected_motions = usize::try_from(slow_send_buffer)
        .unwrap()
        .div_ceil(POINTER_MOTION_AND_FRAME_BYTES)
        + 4096;
    assert!(
        injected_motions * POINTER_MOTION_AND_FRAME_BYTES
            > usize::try_from(slow_send_buffer).unwrap(),
        "the synthetic motion stream must exceed the old socket capacity"
    );
    let mut retained = None;
    for index in 0..injected_motions {
        let time = u32::try_from(index).unwrap();
        let x = 10.0 + index as f64 / 16.0;
        let y = 20.0 + index as f64 / 32.0;
        let newest = (time, x, y);
        if let Some((time, x, y)) =
            coalesce_pointer_motion(&mut retained, newest, slow_state.retain_pointer_motion())
        {
            slow_pointer.motion(time, x, y);
            slow_pointer.frame();
        }
        display_handle
            .flush_clients()
            .expect("flush synthetic Wayland clients");
    }

    let newest = retained.expect("pressure must retain one newest motion");
    let sample = wayland_socket_queue(slow_fd).expect("sample slow client queue");
    let (high_water, low_water) = pointer_backpressure_watermarks(slow_send_buffer);
    assert!(slow_pointer.is_alive(), "the slow client was disconnected");
    assert!(
        sample.queued_bytes <= high_water + 8 * 1024,
        "the {}-byte queue escaped its {}-byte high-water bound",
        sample.queued_bytes,
        high_water
    );
    let coalesced = slow_state
        .outbound
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observed_pressure
        .as_ref()
        .map(|episode| episode.coalesced_motions)
        .unwrap_or_default();
    assert!(
        coalesced > 4096,
        "more than an old buffer of candidate motion must be replaced in one bounded slot"
    );

    // A display-wide flush must continue serving a different client while
    // the slow peer reads nothing.
    fast_pointer.motion(1, 7.5, 9.25);
    fast_pointer.frame();
    display_handle
        .flush_clients()
        .expect("flush responsive Wayland client");
    let fast_events = read_wayland_events_before(
        &mut fast_peer,
        POINTER_MOTION_AND_FRAME_BYTES,
        seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10)),
    );
    assert_eq!(
        fast_events
            .iter()
            .filter(|event| event.object_id == fast_pointer.id().protocol_id())
            .map(|event| event.opcode)
            .collect::<Vec<_>>(),
        vec![2, 5],
        "the responsive peer did not receive its motion and frame"
    );

    // Resume the slow client and discard the already delivered prefix.
    // Once both the kernel and libwayland have drained, recovery emits
    // only the retained newest coordinate.
    let drain_deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
    loop {
        let _ = read_available(&mut slow_peer).expect("drain slow Wayland peer");
        display_handle
            .flush_clients()
            .expect("flush while slow peer drains");
        let queued = wayland_socket_queue(slow_fd)
            .expect("sample draining Wayland queue")
            .queued_bytes;
        if queued == 0 {
            let _ = read_available(&mut slow_peer).expect("finish draining slow peer");
            break;
        }
        assert!(
            seeddesk_wait::ready(&slow_peer, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(drain_deadline)
            })
            .expect("wait for the slow Wayland peer's next bytes"),
            "slow Wayland queue did not drain from {queued} bytes"
        );
    }
    assert!(
        wayland_socket_queue(slow_fd)
            .expect("sample drained slow client")
            .queued_bytes
            <= low_water
    );
    assert!(slow_state.pointer_pressure_has_drained());

    let (time, x, y) = newest;
    slow_pointer.motion(time, x, y);
    slow_pointer.frame();
    slow_pointer.button(
        99,
        time.saturating_add(1),
        0x110,
        wl_pointer::ButtonState::Pressed,
    );
    slow_pointer.frame();
    display_handle
        .flush_clients()
        .expect("flush catch-up motion and click");
    let slow_events = read_wayland_events_before(
        &mut slow_peer,
        60,
        seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10)),
    );
    let pointer_events = slow_events
        .iter()
        .filter(|event| event.object_id == slow_pointer.id().protocol_id())
        .collect::<Vec<_>>();
    assert_eq!(
        pointer_events
            .iter()
            .map(|event| event.opcode)
            .collect::<Vec<_>>(),
        vec![2, 5, 3, 5],
        "catch-up motion must precede the button and keep both frames"
    );
    let fixed_x = i32::from_ne_bytes(pointer_events[0].payload[4..8].try_into().unwrap());
    let fixed_y = i32::from_ne_bytes(pointer_events[0].payload[8..12].try_into().unwrap());
    assert_eq!(fixed_x, (x * 256.0) as i32);
    assert_eq!(fixed_y, (y * 256.0) as i32);

    let mut last_coordinate = None;
    let mut click_coordinate = None;
    for event in pointer_events {
        match event.opcode {
            2 => {
                last_coordinate = Some((
                    i32::from_ne_bytes(event.payload[4..8].try_into().unwrap()),
                    i32::from_ne_bytes(event.payload[8..12].try_into().unwrap()),
                ));
            }
            3 => click_coordinate = last_coordinate,
            _ => {}
        }
    }
    assert_eq!(
        click_coordinate,
        Some((fixed_x, fixed_y)),
        "the click observed a coordinate older than the retained catch-up"
    );
    assert!(
        slow_pointer.is_alive(),
        "the recovered client disconnected after its ordered click"
    );
    drop(observer);
}

#[test]
fn broker_inserted_socketpair_clients_get_send_buffer_coalescing_and_telemetry() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let display: Display<PointerWireState> = Display::new().expect("create pointer wire display");
    let mut display_handle = display.handle();
    let observer =
        WaylandDisplayObserver::install(&display_handle).expect("install display observer");
    let registry = observer.clients();

    let (reference_left, _reference_right) =
        UnixStream::pair().expect("create reference socketpair");
    let expected_send_buffer = configure_wayland_socket_send_buffer(reference_left.as_raw_fd())
        .expect("measure enlarged Wayland send buffer on this host");

    // A launch's Xwayland carries Smithay's XWaylandClientData rather than
    // SeedDesk's ClientState, and connects over an internal socketpair.
    let mut xwayland_peer = None;
    let prepared = XWayland::prepare_with_launcher(
        1,
        Vec::new(),
        Vec::<(String, String)>::new(),
        Stdio::null(),
        Stdio::null(),
        |_| {},
        |_, descriptors| {
            let peer = UnixStream::from(descriptors.wayland.try_clone_to_owned()?);
            peer.set_nonblocking(true)?;
            xwayland_peer = Some(peer);
            Ok(smithay::xwayland::XWaylandProcess::new(|| {
                Ok(ExitStatus::from_raw(0))
            }))
        },
    )
    .expect("prepare Xwayland socketpair");
    let (xwayland_server, xwayland_client) = prepared
        .adopt(&display_handle)
        .expect("adopt Xwayland connection");
    let mut xwayland_peer = xwayland_peer.expect("captured Xwayland peer socket");
    assert!(
        xwayland_client.get_data::<XWaylandClientData>().is_some()
            && xwayland_client.get_data::<ClientState>().is_none(),
        "Xwayland must keep Smithay's XWaylandClientData"
    );
    let xwayland_fd = client_socket_fd(&display_handle, &xwayland_client.id())
        .expect("resolve Xwayland server socket fd");
    assert_eq!(
        wayland_socket_queue(xwayland_fd)
            .expect("inspect Xwayland send buffer")
            .send_buffer_bytes,
        expected_send_buffer,
        "Xwayland did not automatically receive the enlarged Wayland send buffer"
    );
    let xwayland_pointer = xwayland_client
        .create_resource::<wl_pointer::WlPointer, (), PointerWireState>(&display_handle, 5, ())
        .expect("create Xwayland pointer");
    let xwayland_backpressure = backpressure_for_resource(&registry, &xwayland_pointer)
        .expect("Xwayland must be registered for backpressure lookup by resource");

    // Shrink the socket to exercise high-water coalescing and protocol-logger
    // sampling quickly and deterministically without assuming host wmem_max.
    let shrunk = set_wayland_socket_send_buffer(xwayland_fd, 106_496)
        .expect("shrink Xwayland send buffer for burst test");
    const POINTER_MOTION_AND_FRAME_BYTES: usize = 28;
    let injected_motions = usize::try_from(shrunk)
        .unwrap()
        .div_ceil(POINTER_MOTION_AND_FRAME_BYTES)
        + 4096;
    let mut retained = None;
    for index in 0..injected_motions {
        let time = u32::try_from(index).unwrap();
        let newest = (time, 12.0 + index as f64 / 16.0, 24.0 + index as f64 / 32.0);
        let retain = backpressure_for_resource(&registry, &xwayland_pointer)
            .is_some_and(|backpressure| backpressure.retain_pointer_motion());
        if let Some((time, x, y)) = coalesce_pointer_motion(&mut retained, newest, retain) {
            xwayland_pointer.motion(time, x, y);
            xwayland_pointer.frame();
        }
        display_handle
            .flush_clients()
            .expect("flush Xwayland client");
    }
    assert!(
        retained.is_some(),
        "Xwayland pointer motion must coalesce once its socket crosses high water"
    );
    assert!(
        xwayland_pointer.is_alive(),
        "stalled Xwayland was disconnected despite backpressure protection"
    );
    {
        let outbound = xwayland_backpressure
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let episode = outbound
            .observed_pressure
            .as_ref()
            .expect("Xwayland backpressure episode must be recorded in the registry");
        assert!(
            episode.coalesced_motions > 4096,
            "expected >4096 coalesced motions, got {}",
            episode.coalesced_motions
        );
        assert!(
            episode.sampled_events > 0,
            "protocol logger must sample Xwayland's outbound queue in the registry"
        );
    }

    let drain_deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
    loop {
        let _ = read_available(&mut xwayland_peer).expect("drain Xwayland peer");
        display_handle
            .flush_clients()
            .expect("flush draining Xwayland");
        if wayland_socket_queue(xwayland_fd)
            .expect("sample draining Xwayland queue")
            .queued_bytes
            == 0
        {
            break;
        }
        assert!(
            seeddesk_wait::ready(&xwayland_peer, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(drain_deadline)
            })
            .expect("wait for draining Xwayland bytes"),
            "Xwayland queue did not drain"
        );
    }
    assert!(xwayland_backpressure.pointer_pressure_has_drained());

    drop(xwayland_server);
    assert!(
        !registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&xwayland_fd),
        "disconnected Xwayland fd remained in the backpressure registry"
    );

    // A launch-helper socketpair client (such as the X drag bridge) inserted
    // directly with `insert_client` gets the same enlarged send buffer and
    // registry lifecycle automatically.
    let (_helper_peer, helper_server) = UnixStream::pair().expect("create helper socketpair");
    let helper_fd = helper_server.as_raw_fd();
    let mut helper_accounts = DescriptorAccounts::new(DescriptorLimits::for_table(256));
    let helper_account = helper_accounts.of_application(None);
    let helper_client = display_handle
        .insert_client(
            helper_server,
            Arc::new(ClientState::for_launch_helper(helper_account)),
        )
        .expect("insert launch-helper client");
    assert_eq!(
        wayland_socket_queue(helper_fd)
            .expect("inspect launch-helper send buffer")
            .send_buffer_bytes,
        expected_send_buffer,
        "launch-helper socketpair client did not receive the enlarged send buffer"
    );
    assert!(
        backpressure_for_client(&registry, &display_handle, &helper_client.id()).is_some(),
        "launch-helper socketpair client was missing from the backpressure registry"
    );
    display_handle
        .backend_handle()
        .kill_client(helper_client.id(), DisconnectReason::ConnectionClosed);
    assert!(
        !registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&helper_fd),
        "disconnected launch-helper fd remained in the backpressure registry"
    );
    drop(observer);
}

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[test]
fn held_pointer_buttons_are_kept_in_press_order() {
    let mut held = Vec::new();
    note_pointer_button(&mut held, BTN_LEFT, ButtonState::Pressed);
    note_pointer_button(&mut held, BTN_RIGHT, ButtonState::Pressed);
    assert_eq!(held, vec![BTN_LEFT, BTN_RIGHT]);
    // A device that repeats a press it never released must not make the
    // same button look like two held ones.
    note_pointer_button(&mut held, BTN_LEFT, ButtonState::Pressed);
    assert_eq!(held, vec![BTN_RIGHT, BTN_LEFT]);
    note_pointer_button(&mut held, BTN_RIGHT, ButtonState::Released);
    assert_eq!(held, vec![BTN_LEFT]);
    note_pointer_button(&mut held, BTN_MIDDLE, ButtonState::Released);
    assert_eq!(held, vec![BTN_LEFT]);
    note_pointer_button(&mut held, BTN_LEFT, ButtonState::Released);
    assert!(held.is_empty());
}

#[test]
fn an_x11_move_is_carried_by_a_button_that_can_still_be_released() {
    // Chromium states no button at all and drops its own X grab, so the
    // only thing that can end the carry is what the person still holds.
    assert_eq!(x11_move_button(0, &[BTN_LEFT]), Some(BTN_LEFT));
    assert_eq!(
        x11_move_button(3, &[BTN_LEFT, BTN_RIGHT]),
        Some(BTN_RIGHT),
        "the named button decides among several held ones"
    );
    assert_eq!(x11_move_button(1, &[BTN_LEFT]), Some(BTN_LEFT));
    assert_eq!(x11_move_button(2, &[BTN_MIDDLE]), Some(BTN_MIDDLE));
    // X11 numbering is never the generation's code space, so a number that
    // happens to equal an evdev code is still only an X11 number.
    assert_eq!(x11_move_button(BTN_LEFT, &[BTN_MIDDLE]), Some(BTN_MIDDLE));
    // A named button nobody is holding — a scroll direction, a pointer-map
    // entry, or one already released — falls back to the newest press
    // rather than naming a release that will never come.
    for named in [0, 4, 5, 6, 7, 12, u32::MAX] {
        assert_eq!(
            x11_move_button(named, &[BTN_LEFT, BTN_MIDDLE]),
            Some(BTN_MIDDLE),
            "{named} must not be forwarded as a carrying button"
        );
    }
    assert_eq!(x11_move_button(3, &[BTN_LEFT]), Some(BTN_LEFT));
    // Nothing held means nothing can ever end the carry, so there is no
    // move to forward.
    for named in [0, 1, 3, 9] {
        assert_eq!(x11_move_button(named, &[]), None);
    }
}

#[test]
fn a_toplevel_drag_uses_only_its_still_held_grab_button() {
    assert_eq!(
        held_toplevel_drag_button(Some(BTN_LEFT), &[BTN_LEFT, BTN_RIGHT]),
        Some(BTN_LEFT)
    );
    assert_eq!(
        held_toplevel_drag_button(Some(BTN_LEFT), &[BTN_RIGHT]),
        None,
        "an inherited grab start is stale after its physical button was released"
    );
    assert_eq!(
        held_toplevel_drag_button(None, &[BTN_LEFT]),
        None,
        "an unrelated held button cannot stand in for the DnD grab's own"
    );
    assert_eq!(
        toplevel_drag_button_after_release(Some(BTN_LEFT), BTN_LEFT, &[BTN_RIGHT]),
        Some(BTN_RIGHT),
        "a multi-button DnD continues until its last held button is released"
    );
    assert_eq!(
        toplevel_drag_button_after_release(Some(BTN_LEFT), BTN_RIGHT, &[BTN_LEFT]),
        Some(BTN_LEFT),
        "releasing another button does not replace the move's end button"
    );
}

#[test]
fn a_toplevel_drag_cannot_be_destroyed_before_its_dnd_ends() {
    assert!(!ToplevelDragLifecycle::AwaitingDrag.may_destroy(true));
    assert!(!ToplevelDragLifecycle::Active.may_destroy(true));
    assert!(ToplevelDragLifecycle::Finished.may_destroy(true));
    for lifecycle in [
        ToplevelDragLifecycle::AwaitingDrag,
        ToplevelDragLifecycle::Active,
        ToplevelDragLifecycle::Finished,
    ] {
        assert!(
            lifecycle.may_destroy(false),
            "a destroyed data source leaves its extension object inert"
        );
    }
}

#[test]
fn a_toplevel_drag_source_is_reserved_before_and_after_start_drag() {
    assert!(data_source_may_create_toplevel_drag(false, None));
    assert!(!data_source_may_create_toplevel_drag(true, None));
    assert!(!data_source_may_create_toplevel_drag(
        false,
        Some(DataSourceUse::Selection)
    ));
    assert!(!data_source_may_create_toplevel_drag(
        false,
        Some(DataSourceUse::DragAndDrop)
    ));
    assert!(!data_source_may_be_selection(true, None));
    assert!(!data_source_may_be_selection(
        false,
        Some(DataSourceUse::DragAndDrop)
    ));
    assert!(data_source_may_be_selection(
        false,
        Some(DataSourceUse::Selection)
    ));
}

#[test]
fn an_attached_unmapped_toplevel_still_owns_the_drag_slot() {
    assert_eq!(
        toplevel_drag_attach_decision(true, false),
        ToplevelDragAttachDecision::Attach
    );
    assert_eq!(
        toplevel_drag_attach_decision(true, true),
        ToplevelDragAttachDecision::AlreadyAttached,
        "mapping is not what activates an xdg-toplevel role"
    );
    assert_eq!(
        toplevel_drag_attach_decision(false, false),
        ToplevelDragAttachDecision::Inert,
        "destroying the underlying source makes later requests inert"
    );
}

#[test]
fn only_a_mapped_to_bufferless_commit_is_an_unmap() {
    assert_eq!(surface_mapping_change(false, false), None);
    assert_eq!(
        surface_mapping_change(false, true),
        Some(SurfaceMappingChange::Mapped)
    );
    assert_eq!(surface_mapping_change(true, true), None);
    assert_eq!(
        surface_mapping_change(true, false),
        Some(SurfaceMappingChange::Unmapped)
    );
}

#[test]
fn every_translatable_x11_button_is_a_distinct_device_button() {
    let mut codes: Vec<_> = X11_BUTTON_CODES.iter().map(|(_, code)| *code).collect();
    codes.sort_unstable();
    let count = codes.len();
    codes.dedup();
    assert_eq!(codes.len(), count, "two X11 buttons share one evdev code");
    for (number, code) in X11_BUTTON_CODES {
        assert_eq!(x11_move_button(number, &[code]), Some(code));
        assert!(!(4..=7).contains(&number), "{number} is a scroll direction");
    }
}

#[test]
fn a_selection_offers_every_media_type_once_in_the_order_it_was_stated() {
    // Xwayland maps multiple X11 targets (e.g. UTF8_STRING and text/plain;charset=utf-8) to the
    // same MIME type; deduplicate so pasting clients and X servers do not see duplicate offers.
    assert_eq!(
        distinct_mime_types(vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/plain".to_owned(),
            "text/plain;charset=utf-8".to_owned(),
            "text/html".to_owned(),
        ]),
        vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/plain".to_owned(),
            "text/html".to_owned(),
        ],
        "the first statement of a media type is the one that decides its place"
    );
    assert!(distinct_mime_types(Vec::new()).is_empty());
}

#[test]
fn a_long_selection_keeps_each_media_type_once_in_the_order_it_was_first_stated() {
    let names: Vec<String> = (0..20_000).map(|index| format!("type/{index}")).collect();
    let mut stated = names.clone();
    stated.extend(names.iter().step_by(10).cloned());
    stated.extend(names.iter().rev().cloned());
    assert_eq!(distinct_mime_types(stated), names);
}

#[test]
fn an_x11_media_type_name_too_long_for_one_wayland_message_is_left_out() {
    // X names may be 65535 bytes long; the window manager already leaves
    // out a name over 1 KiB, and the bridge does too, whatever reaches it.
    let longest = format!("a/{}", "x".repeat(1022));
    assert_eq!(
        x11_offer_mime_types(vec![
            "text/plain".to_owned(),
            format!("application/{}", "x".repeat(65_000)),
            format!("{longest}x"),
            longest.clone(),
            "image/png".to_owned(),
        ]),
        vec!["text/plain".to_owned(), longest, "image/png".to_owned()],
        "a name over the limit is skipped, never shortened, and the rest keep their order"
    );
}

fn conversion_fixture() -> ClipboardConversion {
    ClipboardConversion {
        source_mime_types: vec!["image/png".to_owned()],
        target_mime_types: vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/plain".to_owned(),
        ],
        application_id: "text-from-picture".to_owned(),
        parameters: BTreeMap::new(),
        timeout_millis: 5_000,
        max_output_bytes: 64 * 1024,
    }
}

fn picture_selection() -> BTreeMap<String, Arc<ClipboardPayload>> {
    BTreeMap::from([(
        "image/png".to_owned(),
        Arc::new(ClipboardPayload::from(b"\x89PNG-pixels".to_vec())),
    )])
}

fn exchanged(
    program: &str,
    source: &[u8],
    limit: usize,
    timeout: Duration,
) -> (Result<Vec<u8>>, BackgroundJobOutcome) {
    exchanged_payload(
        program,
        &ClipboardPayload::from(source.to_vec()),
        limit,
        timeout,
    )
}
fn exchanged_payload(
    program: &str,
    source: &ClipboardPayload,
    limit: usize,
    timeout: Duration,
) -> (Result<Vec<u8>>, BackgroundJobOutcome) {
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("a conversion test helper starts");
    let input = child.stdin.take().expect("the helper has an input");
    let output = child.stdout.take().expect("the helper has an output");
    let deadline = CLIPBOARD_CONVERSION.deadline(timeout);
    let produced = exchange_clipboard_conversion(input, output, source, limit, deadline);
    let cancel = seeddesk_wait::Flag::new().expect("a cancel flag");
    let outcome = wait_for_clipboard_conversion(&mut child, deadline, &cancel);
    (produced, outcome)
}

/// Verifies lazy per-selection conversion precedence: original selection bytes always win, cached
/// outputs are reused, and a converter runs only for uncached types.
#[test]
fn a_paste_runs_a_conversion_once_and_is_answered_from_it_afterwards() {
    let conversions = [conversion_fixture()];
    let contents = picture_selection();
    let mut derived = DerivedClipboard::default();
    derived.invalidate(7);

    assert_eq!(
        owned_clipboard_answer(&contents, &derived, &conversions, "image/png"),
        OwnedClipboardAnswer::Held,
        "the picture itself is never derived"
    );
    assert_eq!(
        owned_clipboard_answer(&contents, &derived, &conversions, "text/plain"),
        OwnedClipboardAnswer::Convert,
        "the first paste asking for text is what starts the program"
    );
    assert_eq!(
        owned_clipboard_answer(&contents, &derived, &conversions, "text/html"),
        OwnedClipboardAnswer::Unoffered
    );

    let produced = Arc::new(b"Paste this into Notepad".to_vec());
    assert!(derived.retain(7, &conversions[0].target_mime_types, &produced));
    assert_eq!(
        owned_clipboard_answer(&contents, &derived, &conversions, "text/plain"),
        OwnedClipboardAnswer::Derived,
        "the second paste is answered out of what the first run produced"
    );
    assert_eq!(
        owned_clipboard_answer(
            &contents,
            &derived,
            &conversions,
            "text/plain;charset=utf-8"
        ),
        OwnedClipboardAnswer::Derived,
        "one run answers every spelling the declaration produces"
    );
    assert_eq!(derived.get("text/plain").as_deref(), Some(&*produced));
}

#[test]
fn a_new_selection_forgets_every_reading_of_the_one_it_replaced() {
    let conversions = [conversion_fixture()];
    let contents = picture_selection();
    let mut derived = DerivedClipboard::default();
    derived.invalidate(7);
    let produced = Arc::new(b"the older picture".to_vec());
    assert!(derived.retain(7, &conversions[0].target_mime_types, &produced));

    derived.invalidate(8);
    assert!(derived.get("text/plain").is_none());
    assert_eq!(
        owned_clipboard_answer(&contents, &derived, &conversions, "text/plain"),
        OwnedClipboardAnswer::Convert,
        "the new copy is read for itself"
    );

    // A program that was still running when the copy changed comes back with
    // the identity it started against, and what it produced is dropped.
    assert!(
        !derived.retain(7, &conversions[0].target_mime_types, &produced),
        "a reading of a replaced copy is never held"
    );
    assert!(derived.get("text/plain").is_none());
}

/// What a converter produced answers the pastes waiting on it only when the
/// program really finished. Everything else drops their descriptors, which is
/// the end of file a pasting application reads as an empty selection.
#[test]
fn only_a_converter_that_finished_answers_the_pastes_waiting_on_it() {
    assert!(clipboard_conversion_retained(
        ClipboardConversionOutcome::Converted
    ));
    assert!(
        clipboard_conversion_retained(ClipboardConversionOutcome::Empty),
        "a picture with no writing in it is an empty paste, not a failure"
    );
    assert!(!clipboard_conversion_retained(
        ClipboardConversionOutcome::Failed
    ));
    assert!(!clipboard_conversion_retained(
        ClipboardConversionOutcome::TimedOut
    ));
}

/// A converter is fed and read at the same time, so neither half can stall the
/// other. The payload is far larger than a pipe holds, which is the case a
/// broker that wrote everything first and read afterwards would deadlock on.
#[test]
fn a_converter_is_fed_and_read_at_once() {
    let source = vec![b'x'; 512 * 1024];
    let (produced, outcome) = exchanged(
        "exec /bin/cat",
        &source,
        1024 * 1024,
        Duration::from_secs(30),
    );
    assert_eq!(
        produced.expect("a filter that copies its input finishes"),
        source
    );
    assert_eq!(outcome, BackgroundJobOutcome::Completed);
}

/// A converter that answers before it has read everything is a filter making
/// an ordinary decision, not a failure: what it wrote is still its answer.
#[test]
fn a_converter_that_stops_reading_early_still_answers() {
    let source = vec![b'y'; 512 * 1024];
    let (produced, outcome) = exchanged(
        "exec /usr/bin/head -c 16",
        &source,
        1024 * 1024,
        Duration::from_secs(30),
    );
    assert_eq!(
        produced.expect("a filter that takes a prefix finishes"),
        vec![b'y'; 16]
    );
    assert_eq!(outcome, BackgroundJobOutcome::Completed);
}

#[test]
fn a_converter_is_held_to_the_bytes_its_declaration_allows() {
    let (produced, _) = exchanged(
        "exec /usr/bin/yes seeddesk",
        b"ignored",
        4096,
        Duration::from_secs(30),
    );
    let refusal = produced.expect_err("an endless converter is refused");
    assert!(
        format!("{refusal:#}").contains("more than the 4096 bytes"),
        "the refusal was {refusal:#}"
    );

    // Exactly the bound is not over it: the byte read past the budget is what
    // tells those two apart, and it must not turn a legal answer into a
    // refusal.
    let (produced, outcome) = exchanged(
        "exec /usr/bin/head -c 4096 /dev/zero",
        b"ignored",
        4096,
        Duration::from_secs(30),
    );
    assert_eq!(
        produced
            .expect("a converter writing exactly its bound finishes")
            .len(),
        4096
    );
    assert_eq!(outcome, BackgroundJobOutcome::Completed);
}

/// A stalled converter must abort at its deadline and report a timeout distinct from an ordinary
/// failure, since the desktop reports them differently.
#[test]
fn a_converter_that_never_finishes_reaches_its_deadline() {
    let started = seeddesk_test_seal::hang_guard::now();
    let (produced, outcome) = exchanged(
        "exec /bin/sleep 600",
        b"ignored",
        4096,
        Duration::from_millis(400),
    );
    assert!(
        produced.is_err(),
        "a converter that wrote nothing and never exited produced an answer"
    );
    assert_eq!(outcome, BackgroundJobOutcome::TimedOut);
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < Duration::from_secs(30),
        "the deadline did not end the wait"
    );
}

#[test]
fn a_converter_s_exit_status_decides_the_outcome() {
    let (produced, outcome) = exchanged("exit 3", b"ignored", 4096, Duration::from_secs(30));
    assert!(produced
        .expect("a converter that says nothing still ends")
        .is_empty());
    assert_eq!(outcome, BackgroundJobOutcome::Failed);

    let (produced, outcome) = exchanged("exit 0", b"ignored", 4096, Duration::from_secs(30));
    assert!(produced
        .expect("a converter that says nothing still ends")
        .is_empty());
    assert_eq!(
        outcome,
        BackgroundJobOutcome::Completed,
        "a program that succeeded and wrote nothing is an empty reading"
    );
}

#[test]
fn the_broker_runs_a_bounded_number_of_conversions_at_once() {
    let held = std::iter::repeat_with(ClipboardConversionSlot::claim)
        .take(MAX_CLIPBOARD_CONVERSION_WORKERS)
        .collect::<Vec<_>>();
    assert!(
        held.iter().all(Option::is_some),
        "the first {MAX_CLIPBOARD_CONVERSION_WORKERS} conversions are allowed to run"
    );
    assert!(
        ClipboardConversionSlot::claim().is_none(),
        "one more would be a process per paste"
    );
    drop(held);
    assert!(
        ClipboardConversionSlot::claim().is_some(),
        "a finished conversion gives its slot back"
    );
}

/// Moving each loop turn's queue into a running conversion retains its slots.
#[test]
fn waiting_clipboard_pastes_remain_bounded_across_loop_turns() {
    seeddesk_test_seal::seal_test!();
    let mut pending = Vec::new();
    let mut running = Vec::new();
    let mut readers = Vec::new();
    for _ in 0..2 {
        for _ in 0..MAX_WAITING_CLIPBOARD_CONVERSIONS / 2 {
            let (reader, fd) = clipboard_pipe().unwrap();
            readers.push(reader);
            pending.push(WaitingClipboardPaste {
                mime_type: "text/plain".to_owned(),
                fd,
                _slot: WaitingClipboardPasteSlot::claim().unwrap(),
            });
        }
        running.extend(std::mem::take(&mut pending));
    }
    assert!(pending.is_empty());
    assert!(WaitingClipboardPasteSlot::claim().is_none());
    drop(running.pop());
    let returned = WaitingClipboardPasteSlot::claim().unwrap();
    assert!(WaitingClipboardPasteSlot::claim().is_none());
    drop(returned);
    drop(running);
    let held = std::iter::repeat_with(WaitingClipboardPasteSlot::claim)
        .take(MAX_WAITING_CLIPBOARD_CONVERSIONS)
        .collect::<Vec<_>>();
    assert!(held.iter().all(Option::is_some));
    assert!(WaitingClipboardPasteSlot::claim().is_none());
}

/// Only writer EOF marks a complete clipboard transfer, since the source process writes in
/// arbitrary chunks at its own pace.
#[test]
fn a_clipboard_transfer_is_read_to_its_end_and_no_further() {
    let (reader, writer) = clipboard_pipe().unwrap();
    let written = thread::spawn(move || {
        let mut pipe = File::from(writer);
        pipe.write_all(b"seeddesk").unwrap();
        pipe.flush().unwrap();
        pipe.write_all(b"-clipboard").unwrap();
    });
    let bytes = read_clipboard_transfer(reader, MAX_CLIPBOARD_TEXT_BYTES).unwrap();
    written.join().unwrap();
    assert_eq!(bytes, b"seeddesk-clipboard");

    // Oversized clipboard reads truncate at the limit rather than failing, keeping the prefix and
    // closing the reader so the writer sees the stop.
    let (reader, writer) = clipboard_pipe().unwrap();
    let written = thread::spawn(move || {
        let _ = File::from(writer).write_all(&vec![b'x'; 128 * 1024]);
    });
    let bytes = read_clipboard_transfer(reader, 4096).unwrap();
    written.join().unwrap();
    assert_eq!(bytes.len(), 4096);
}

/// Xwayland supplies nonblocking pipes; treating WouldBlock as transfer end silently truncates
/// large pastes at pipe capacity instead of letting X11 INCR proceed.
#[test]
fn a_large_clipboard_paste_waits_for_a_nonblocking_pipe() {
    let (reader, mut destination, filled) = filled_nonblocking_pipe(b'f');

    let payload = (0..256 * 1024)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect::<Vec<_>>();
    let expected = payload.clone();
    let (started_sender, started_receiver) = std::sync::mpsc::sync_channel(1);
    let writer = thread::spawn(move || {
        started_sender.send(()).unwrap();
        // This test proves complete delivery under backpressure. The reader
        // and writer share CPU time with the whole gate, so give the fixture
        // its own budget; the stalled-client test below checks the deadline.
        write_clipboard_transfer(&mut destination, &payload, Duration::from_secs(90))
    });
    started_receiver
        .recv_timeout(Duration::from_secs(90))
        .unwrap();
    assert!(
        !writer.is_finished(),
        "the paste reported completion while its destination was still full"
    );

    let mut received = Vec::new();
    File::from(reader).read_to_end(&mut received).unwrap();
    writer.join().unwrap().unwrap();
    let mut expected_received = vec![b'f'; filled];
    expected_received.extend_from_slice(&expected);
    assert_eq!(received, expected_received);
}

/// A client which never reads cannot permanently consume one of the bounded
/// paste workers.
#[test]
fn a_stalled_clipboard_paste_reaches_its_deadline() {
    let (_reader, mut destination, _) = filled_nonblocking_pipe(0_u8);
    let started = CLIPBOARD_WRITE.now();
    let error = write_clipboard_transfer(
        &mut destination,
        &vec![b'x'; 256 * 1024],
        Duration::from_millis(30),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(CLIPBOARD_WRITE.since(started) >= Duration::from_millis(30));
}

/// A received blocking descriptor becomes nonblocking before its first write,
/// and an unread pipe gives its worker slot back exactly at the idle deadline.
#[test]
fn an_unread_blocking_clipboard_pipe_returns_its_worker_slot() {
    seeddesk_test_seal::seal_test!();
    check_unread_clipboard_pipe(false);
}

#[test]
fn an_already_nonblocking_clipboard_pipe_is_cut_off_after_an_idle_timeout() {
    seeddesk_test_seal::seal_test!();
    check_unread_clipboard_pipe(true);
}

fn full_clipboard_pipe(already_nonblocking: bool) -> (OwnedFd, OwnedFd, usize) {
    let (reader, writer) = clipboard_pipe().unwrap();
    let mut destination = File::from(writer);
    let flags = rustix::fs::fcntl_getfl(&destination).unwrap();
    assert!(!flags.contains(rustix::fs::OFlags::NONBLOCK));
    set_nonblocking(destination.as_raw_fd()).unwrap();
    // SAFETY: this queries the capacity of the pipe owned by `destination`.
    let capacity = unsafe { libc::fcntl(destination.as_raw_fd(), libc::F_GETPIPE_SZ) };
    let capacity = usize::try_from(capacity).unwrap();
    destination.write_all(&vec![b'f'; capacity]).unwrap();
    assert_eq!(
        destination.write(b"x").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    if !already_nonblocking {
        rustix::fs::fcntl_setfl(&destination, flags).unwrap();
    }
    (reader, destination.into(), capacity)
}

#[test]
fn a_clipboard_idle_timeout_fixture_starts_full_with_the_requested_flags() {
    for already_nonblocking in [false, true] {
        let (reader, writer, capacity) = full_clipboard_pipe(already_nonblocking);
        assert_eq!(
            rustix::fs::fcntl_getfl(&writer)
                .unwrap()
                .contains(rustix::fs::OFlags::NONBLOCK),
            already_nonblocking
        );
        let mut destination = File::from(writer);
        prepare_clipboard_writer(&destination).unwrap();
        assert_eq!(
            destination.write(b"x").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let mut filled = vec![0; capacity];
        File::from(reader).read_exact(&mut filled).unwrap();
        assert_eq!(filled, vec![b'f'; capacity]);
    }
}

fn check_unread_clipboard_pipe(already_nonblocking: bool) {
    let directory = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(directory.path());
    clock.opt_in_watchdog(CLIPBOARD_WRITE);
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(90));
    let bound = || seeddesk_test_seal::hang_guard::remaining(guard);
    // Watchdog reads also accompany successful-write deadline refreshes.
    // Establish backpressure first, so observing those reads cannot race
    // with further progress and a later idle deadline on the manual clock.
    let (_reader, fd, capacity) = full_clipboard_pipe(already_nonblocking);
    assert_eq!(
        rustix::fs::fcntl_getfl(&fd)
            .unwrap()
            .contains(rustix::fs::OFlags::NONBLOCK),
        already_nonblocking
    );
    let payload = vec![b'x'; capacity * 4];
    let mut slots = std::iter::repeat_with(ClipboardWriterSlot::claim)
        .take(MAX_CLIPBOARD_WRITERS)
        .map(Option::unwrap)
        .collect::<Vec<_>>();
    let slot = slots.pop().unwrap();
    let writer = seeddesk_wait::spawn(thread::Builder::new(), move || {
        write_clipboard_payload(slot, "text/plain", &ClipboardPayload::from(payload), fd)
    })
    .unwrap();
    assert!(clock.still_waiting(CLIPBOARD_WRITE, &bound));
    assert!(ClipboardWriterSlot::claim().is_none());
    clock.advance(CLIPBOARD_WRITE_TIMEOUT - Duration::from_micros(1));
    assert!(clock.still_waiting(CLIPBOARD_WRITE, &bound));
    assert!(ClipboardWriterSlot::claim().is_none());
    clock.advance(Duration::from_micros(1));
    assert!(writer.wait(&bound).unwrap());
    assert_eq!(
        writer.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert!(ClipboardWriterSlot::claim().is_some());
}

/// A real pipe with its reader serviced at deterministic backpressure points.
/// Each successful write advances one second on the manual clock, so the
/// test covers a slow reader without a sleep or a race between test threads.
struct SteadyClipboardReader {
    destination: File,
    reader: File,
    buffered: usize,
    received: Vec<u8>,
    clock: &'static crate::clock::harness::HarnessClock,
}

impl SteadyClipboardReader {
    fn drain(&mut self) -> io::Result<()> {
        let start = self.received.len();
        self.received.resize(start + self.buffered, 0);
        self.reader.read_exact(&mut self.received[start..])?;
        self.buffered = 0;
        Ok(())
    }
}

impl AsFd for SteadyClipboardReader {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.destination.as_fd()
    }
}

impl Write for SteadyClipboardReader {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.destination.write(&bytes[..bytes.len().min(4096)]) {
            Ok(written) => {
                self.buffered += written;
                self.clock.advance(Duration::from_secs(1));
                Ok(written)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                self.drain()?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.destination.flush()
    }
}

fn a_slow_clipboard_reader(already_nonblocking: bool) -> (io::Result<()>, Vec<u8>, Duration) {
    let directory = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(directory.path());
    clock.opt_in_watchdog(CLIPBOARD_WRITE);
    let (reader, writer) = clipboard_pipe().unwrap();
    if already_nonblocking {
        set_nonblocking(writer.as_raw_fd()).unwrap();
    }
    let destination = File::from(writer);
    prepare_clipboard_writer(&destination).unwrap();
    // SAFETY: this queries the capacity of the pipe owned by `destination`.
    let capacity = unsafe { libc::fcntl(destination.as_raw_fd(), libc::F_GETPIPE_SZ) };
    let payload = vec![b'p'; usize::try_from(capacity).unwrap() * 4];
    let mut transfer = SteadyClipboardReader {
        destination,
        reader: File::from(reader),
        buffered: 0,
        received: Vec::new(),
        clock,
    };
    let started = clock.elapsed();
    let result = write_clipboard_transfer(&mut transfer, &payload, CLIPBOARD_WRITE_TIMEOUT);
    transfer.drain().unwrap();
    if result.is_ok() {
        assert_eq!(transfer.received, payload);
    }
    (result, transfer.received, clock.elapsed() - started)
}

#[test]
fn a_slow_steady_clipboard_reader_completes_past_two_seconds() {
    seeddesk_test_seal::seal_test!();
    let (result, received, elapsed) = a_slow_clipboard_reader(false);
    result.unwrap();
    assert!(!received.is_empty());
    assert!(elapsed > CLIPBOARD_WRITE_TIMEOUT);
}

#[test]
fn an_already_nonblocking_clipboard_pipe_completes_while_its_reader_keeps_progressing() {
    seeddesk_test_seal::seal_test!();
    let (result, received, elapsed) = a_slow_clipboard_reader(true);
    result.unwrap();
    assert!(!received.is_empty());
    assert!(elapsed > CLIPBOARD_WRITE_TIMEOUT);
}

/// Preserving a selection waits for every advertised representation, rather
/// than keeping only whichever alias happened to answer first.
#[test]
fn a_clipboard_capture_retains_every_complete_representation() {
    let directory = tempfile::tempdir().unwrap();
    let cancel = seeddesk_wait::Flag::new().unwrap();
    let (first_reader, first_writer) = clipboard_pipe().unwrap();
    let (second_reader, second_writer) = clipboard_pipe().unwrap();
    let written = thread::spawn(move || {
        let mut first = File::from(first_writer);
        first.write_all(b"seed").unwrap();
        first.write_all(b"desk").unwrap();
        File::from(second_writer)
            .write_all(b"<b>SeedDesk</b>")
            .unwrap();
    });
    let captured = read_clipboard_transfers(
        vec![
            ("text/plain".to_owned(), first_reader),
            ("text/html".to_owned(), second_reader),
        ],
        1024,
        CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
        &cancel,
        directory.path(),
    )
    .unwrap();
    written.join().unwrap();
    assert_eq!(
        captured
            .into_iter()
            .map(|(mime, bytes)| (mime, bytes.prefix(1024).unwrap()))
            .collect::<Vec<_>>(),
        vec![
            ("text/plain".to_owned(), b"seeddesk".to_vec()),
            ("text/html".to_owned(), b"<b>SeedDesk</b>".to_vec()),
        ]
    );
}

/// The broker never takes ownership of a truncated selection: doing so would
/// advertise bytes different from the ones the source copied.
#[test]
fn a_copy_past_the_memory_threshold_spills_and_keeps_every_byte() {
    let directory = tempfile::tempdir().unwrap();
    let spool = directory.path().join("clipboard-spool");
    let cancel = seeddesk_wait::Flag::new().unwrap();
    let (reader, writer) = clipboard_pipe().unwrap();
    File::from(writer).write_all(b"ninebytes").unwrap();
    let captured = read_clipboard_transfers(
        vec![("text/plain".into(), reader)],
        8,
        CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
        &cancel,
        &spool,
    )
    .unwrap();
    assert!(matches!(captured[0].1, ClipboardPayload::File(_)));
    assert_eq!(captured[0].1.prefix(100).unwrap(), b"ninebytes");
    assert_eq!(fs::read_dir(&spool).unwrap().count(), 0);

    assert!(prepare_clipboard_capture(&[]).is_err());
    let (_, selected) = prepare_clipboard_capture(
        &(0..32)
            .map(|index| format!("application/x-seeddesk-{index}"))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        selected.is_empty(),
        "unsupported offers remain live without reads"
    );
}

/// Keeps the write end open to simulate a hung clipboard owner that never writes or closes,
/// ensuring the read times out instead of blocking the paster.
#[test]
fn a_clipboard_transfer_nobody_writes_gives_up() {
    let (reader, writer) = clipboard_pipe().unwrap();
    let started = CLIPBOARD_READ.now();
    let read = read_clipboard_transfer(reader, MAX_CLIPBOARD_TEXT_BYTES);
    let waited = CLIPBOARD_READ.since(started);
    drop(writer);
    assert!(read.is_err(), "a transfer nobody wrote is not an empty one");
    assert!(
        waited >= CLIPBOARD_READ_TIMEOUT,
        "the wait ended after {waited:?}, before the deadline it states"
    );
    assert!(
        waited < CLIPBOARD_READ_TIMEOUT * 4,
        "the wait ran to {waited:?}, far past the deadline it states"
    );
}

#[test]
fn clipboard_bytes_become_text_or_nothing() {
    assert_eq!(
        clipboard_text_of("seeddesk".as_bytes()).unwrap(),
        "seeddesk"
    );
    assert_eq!(clipboard_text_of(&[]).unwrap(), "");
    let cut = "termö".as_bytes();
    assert_eq!(
        clipboard_text_of(&cut[..cut.len() - 1]).unwrap(),
        "term",
        "a transfer stopped mid-character keeps what came before it"
    );
    assert!(clipboard_text_of(&[0xff, 0xfe, b'a']).is_err());
}

#[test]
fn owned_clipboard_text_keeps_its_allocation_and_trims_only_incomplete_utf8() {
    let bytes = b"private-fixture".to_vec();
    let pointer = bytes.as_ptr();
    let text = clipboard_owned_text_of(bytes).unwrap();
    assert_eq!(text.as_ptr(), pointer);
    assert_eq!(text, "private-fixture");
    assert_eq!(clipboard_owned_text_of(vec![b'a', 0xc3]).unwrap(), "a");
    assert!(clipboard_owned_text_of(vec![b'a', 0xff]).is_err());
}

/// A generation can observe the input thread's shared cursor before the broker
/// drains that motion. A scene response must not send that future position to
/// clients, splitting its absolute and relative halves into different frames.
#[test]
fn a_generation_refresh_cannot_route_motion_ahead_of_the_input_queue() {
    let mut model = CompositorModel::new(vec![rect(0, 0, 1280, 800)]);
    let mut positions = PointerPositions::default();
    positions.deliver(model.pointer());
    let delivered = PointerDeliverySignature {
        location: positions.input,
        focus: Some(PointerFocusSignature {
            surface: 1,
            origin: (0.0, 0.0),
            scale: 1.0,
        }),
    };
    assert!(model.move_pointer(12.0, 0.0));
    positions.observe_for_generation(model.pointer());
    assert_eq!(positions.generation, model.pointer());
    assert_ne!(positions.input, positions.generation);
    assert_eq!(
        generation_pointer_placement(positions.generation, positions.generation),
        None,
    );
    let scene_refresh = PointerDeliverySignature {
        location: positions.input,
        ..delivered.clone()
    };
    assert!(pointer_delivery_is_redundant(
        Some(&delivered),
        Some(&1),
        &scene_refresh,
        false,
    ));
    // Only processing the physical message permits a client motion. Its raw
    // delta can now precede that absolute position in the same pointer frame.
    positions.deliver(model.pointer());
    let physical_motion = PointerDeliverySignature {
        location: positions.input,
        ..delivered.clone()
    };
    assert!(!pointer_delivery_is_redundant(
        Some(&delivered),
        Some(&1),
        &physical_motion,
        false,
    ));
}
#[test]
fn held_pointer_origins_require_exact_native_serial_and_retire_on_release_or_reset() {
    let mut held = HeldPointerPresses::default();
    let press = PointerPress {
        sequence: 5,
        time: crate::desktop_protocol::InputTime {
            epoch: 2,
            micros: 160_000,
        },
        button: 272,
        position: crate::model::Point { x: 40.0, y: 60.0 },
    };
    held.press(press);
    assert_eq!(
        held.native_origin(272, Serial::from(7)),
        None,
        "an undelivered modal press has no native serial"
    );
    assert_eq!(
        held.inferred_origin(272),
        Some(MovePressOrigin::CurrentHeld(press))
    );
    held.delivered(272, Serial::from(7));
    assert_eq!(held.native_origin(272, Serial::from(8)), None);
    assert_eq!(
        held.native_origin(272, Serial::from(7)),
        Some(MovePressOrigin::ImplicitGrab(press))
    );
    held.release(272);
    assert_eq!(held.native_origin(272, Serial::from(7)), None);
    assert_eq!(held.inferred_origin(272), None);
    let replacement = PointerPress {
        sequence: 6,
        ..press
    };
    held.press(replacement);
    held.delivered(272, Serial::from(8));
    assert_eq!(
        held.native_origin(272, Serial::from(7)),
        None,
        "the old serial cannot borrow a later press of the same button"
    );
    assert_eq!(
        held.inferred_origin(272),
        Some(MovePressOrigin::CurrentHeld(replacement)),
        "X11 current-held evidence deliberately remains inferred"
    );
    held.clear();
    assert_eq!(held.native_origin(272, Serial::from(8)), None);
    assert_eq!(held.inferred_origin(272), None);
}

#[test]
fn file_backed_converter_input_streams_while_its_output_is_drained() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let _clock = crate::clock::harness::HarnessClock::install(directory.path());
    let spool = directory.path().join("clipboard-spool");
    let cancel = seeddesk_wait::Flag::new().unwrap();
    let bytes = vec![b'x'; 512 * 1024];
    let (reader, writer) = clipboard_pipe().unwrap();
    let feed = bytes.clone();
    let feeder = seeddesk_wait::spawn(thread::Builder::new(), move || {
        File::from(writer).write_all(&feed)
    })
    .unwrap();
    let payload = read_clipboard_transfers(
        vec![("text/plain".into(), reader)],
        8,
        CLIPBOARD_CAPTURE.deadline(CLIPBOARD_READ_TIMEOUT),
        &cancel,
        &spool,
    )
    .unwrap()
    .remove(0)
    .1;
    feeder.join().unwrap().unwrap();
    assert!(matches!(payload, ClipboardPayload::File(_)));
    let (result, outcome) = exchanged_payload("cat", &payload, bytes.len(), Duration::from_secs(2));
    assert_eq!(result.unwrap(), bytes);
    assert_eq!(outcome, BackgroundJobOutcome::Completed);
    let (result, _) = exchanged_payload("cat", &payload, 16, Duration::from_secs(2));
    assert!(
        result.is_err(),
        "converter output retains its protocol sanity bound"
    );
}
