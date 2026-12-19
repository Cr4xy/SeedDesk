//! Unchanged repository clients on their actual Wayland/toolkit backend.
//! This sibling has its own job so ordinary probe scenarios need no app build.

use super::headless::actual_clients::{ClientInventory, ClientProgram, ClientWindow, OwnedClient};
use super::headless::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::headless::software_rendering::{SoftwareFrame, SurfaceCommit};
use super::headless::{keys, HeadlessSession, HeadlessStart, VirtualDisplay};
use crate::model::Rect;
use crate::widget_inspection::{UiInventorySource, WidgetInventoryNode};
use std::time::Duration;

const EMPTY_INPUT: &str = "the line being typed, still empty";

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 900)])
            .application(StandIn::repository("calculator", "Calculator", (780, 680))),
    )
}

fn request_launch(session: &mut HeadlessSession) -> StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text("calculator");
    match session.launch_start_menu_entry("Calculator") {
        HeadlessLaunch::Started(launch) if launch.application_id == "calculator" => launch,
        other => panic!("the Start menu did not launch Calculator: {other:?}"),
    }
}

#[track_caller]
fn node<'a>(source: &'a UiInventorySource, role: &str, label: &str) -> &'a WidgetInventoryNode {
    let nodes = source
        .nodes
        .iter()
        .filter(|node| node.role == role && node.label == label)
        .collect::<Vec<_>>();
    assert_eq!(
        nodes.len(),
        1,
        "no unique {role} {label:?} in the actual client's answer: {source:?}"
    );
    nodes[0]
}

#[track_caller]
fn finished_answer(
    client: &mut OwnedClient,
    session: &mut HeadlessSession,
    window: ClientWindow,
    expected: &str,
) -> UiInventorySource {
    client.inventory_until(
        session,
        window,
        "the calculation's finished answer",
        |source| {
            source
                .nodes
                .iter()
                .any(|node| node.role == "answer" && node.label == expected)
        },
    )
}

#[track_caller]
fn await_inventory(
    session: &mut HeadlessSession,
    collection: &ClientInventory,
    what: &str,
) -> UiInventorySource {
    let mut answer = None;
    session.wait_for(what, |_| {
        answer = collection.try_complete();
        answer.is_some()
    });
    answer.unwrap()
}

#[track_caller]
fn close_and_retire(session: &mut HeadlessSession, client: &mut OwnedClient, window: ClientWindow) {
    session.chord(&[keys::ALT], keys::F4);
    let result = client.finish(session);
    assert_eq!(result.exit_code, Some(0));
    assert!(result.complete && !result.cancelled);
    assert!(!window.process.unwrap().exists());
}

fn centre(node: &WidgetInventoryNode) -> crate::model::Point {
    let rectangle = node
        .region
        .spans
        .iter()
        .find(|span| span.coverage > 0)
        .unwrap()
        .rectangle;
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    crate::model::Point {
        x: f64::from(rectangle.x + rectangle.width / 2) / unit,
        y: f64::from(rectangle.y + rectangle.height / 2) / unit,
    }
}

fn open(session: &mut HeadlessSession) -> (OwnedClient, ClientWindow, UiInventorySource) {
    let launch = request_launch(session);
    let mut client = session
        .launch_client(
            &launch,
            ClientProgram::calculator().env("GDK_BACKEND", "wayland"),
        )
        .unwrap();
    assert!(client.windows(session).is_empty());
    assert!(client.process.snapshot().unwrap().principal.is_none());
    // Startup is held across actual broker/generation work on the manual
    // clock. No OS scheduling delay can accidentally release this program.
    session.advance(Duration::from_millis(123));
    assert!(client.windows(session).is_empty());
    assert!(client.process.snapshot().unwrap().principal.is_none());
    client.release().unwrap();
    let window = client.await_window(session);
    let birth = window
        .process
        .expect("Wayland peer credentials identify the real application");
    assert_eq!(Some(birth), client.process.snapshot().unwrap().principal);
    assert_ne!(birth.pid, std::process::id());
    assert_eq!(window.launch, launch.serial);
    let inventory = client.inventory(session, window);
    assert_eq!(inventory.application_id, "calculator");
    node(&inventory, "text-field", EMPTY_INPUT);
    (client, window, inventory)
}

#[track_caller]
fn open_focused(session: &mut HeadlessSession) -> (OwnedClient, ClientWindow) {
    let (client, window, initial) = open(session);
    session.click(centre(node(&initial, "text-field", EMPTY_INPUT)));
    (client, window)
}

#[test]
fn actual_calculator_consumes_toolkit_keyboard_and_pointer_then_retires_normally() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = open_focused(&mut session);
    session.type_text("23");
    let typed = finished_answer(&mut client, &mut session, window, "= 23");
    node(&typed, "text-field", "23");
    node(&typed, "answer", "= 23");
    // A real SCTK pointer callback consumes the region reported by the real
    // application, then a new query witnesses the resulting text and answer.
    session.click(centre(node(&typed, "button", "7 key")));
    let clicked = finished_answer(&mut client, &mut session, window, "= 237");
    node(&clicked, "text-field", "237");
    node(&clicked, "answer", "= 237");
    assert_eq!(client.windows(&session), [window]);
    close_and_retire(&mut session, &mut client, window);
}

#[test]
fn broker_dispatch_cannot_complete_a_paused_toolkits_consumption_receipt() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = open_focused(&mut session);
    // Confirm the kernel stopped this exact application's principal before
    // dispatch. A slow scheduler cannot let it consume any later packet.
    client.process.pause().unwrap();
    session.type_text("42");
    let collection = client.request_inventory(&mut session, window);
    session.settle();
    assert!(
        collection.try_complete().is_none(),
        "broker delivery was mistaken for a toolkit callback"
    );
    assert_eq!(
        client.windows(&session),
        [window],
        "the mapped window is intentionally still present"
    );
    client.process.resume().unwrap();
    let answer = await_inventory(
        &mut session,
        &collection,
        "the released toolkit to answer the original collection",
    );
    node(&answer, "text-field", "42");
    // The original collection proves toolkit consumption. A background
    // calculation may complete after that same reply.
    let completed = finished_answer(&mut client, &mut session, window, "= 42");
    node(&completed, "text-field", "42");
    node(&completed, "answer", "= 42");
    close_and_retire(&mut session, &mut client, window);
}

#[test]
fn an_actual_clients_early_exit_and_startup_cancellation_retire_exact_launches() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = request_launch(&mut session);
    let mut client = session
        .launch_client(&launch, ClientProgram::calculator().arg("--not-an-option"))
        .unwrap();
    client.release().unwrap();
    let result = client.finish(&mut session);
    assert_eq!(result.exit_code, Some(2));
    assert!(client.windows(&session).is_empty());
    assert!(!result.principal.unwrap().exists());

    let second = request_launch(&mut session);
    assert_ne!(second.serial, launch.serial);
    let mut held = session
        .launch_client(&second, ClientProgram::calculator())
        .unwrap();
    held.process.cancel().unwrap();
    let cancelled = held.finish(&mut session);
    assert!(cancelled.complete);
    assert!(cancelled.principal.is_none());
    assert!(held.windows(&session).is_empty());
}

#[test]
fn cancelling_a_paused_actual_client_reaps_it_and_retires_its_window() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window, _) = open(&mut session);
    client.process.pause().unwrap();
    client.process.cancel().unwrap();
    let result = client.finish(&mut session);
    assert!(result.complete && result.cancelled);
    assert!(!window.process.unwrap().exists());
    assert!(client.windows(&session).is_empty());
    assert!(session.broker_running());
}

#[track_caller]
fn answer_region(node: &WidgetInventoryNode) -> Rect {
    let spans = node
        .region
        .spans
        .iter()
        .filter(|span| span.coverage > 0)
        .collect::<Vec<_>>();
    assert_eq!(
        spans.len(),
        1,
        "the answer must have one complete visible region"
    );
    let rectangle = spans[0].rectangle;
    let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    assert_eq!(rectangle.x % unit, 0);
    assert_eq!(rectangle.y % unit, 0);
    assert_eq!(rectangle.width % unit, 0);
    assert_eq!(rectangle.height % unit, 0);
    Rect {
        x: rectangle.x / unit,
        y: rectangle.y / unit,
        width: rectangle.width / unit,
        height: rectangle.height / unit,
    }
}

fn crop(frame: &SoftwareFrame, region: Rect) -> Vec<u8> {
    (region.y..region.bottom())
        .flat_map(|y| (region.x..region.right()).flat_map(move |x| frame.pixel(x as u32, y as u32)))
        .collect()
}

fn await_answer_frame(
    session: &mut HeadlessSession,
    window: ClientWindow,
    mut previous: SurfaceCommit,
    region: Rect,
    what: &str,
    matches: impl Fn(&[u8]) -> bool,
) -> SoftwareFrame {
    let mut result = None;
    session.wait_for(what, |session| {
        // Software sessions lack implicit page flips; advance a frame so paced clients receive
        // frame callbacks.
        session.advance_a_frame();
        let committed = session
            .window_buffer_commit(window.id)
            .expect("the client remains mapped");
        let frame = session.render_output("Virtual-1");
        assert!(
            frame.surfaces.contains(&committed),
            "the readback must contain the exact observed client commit"
        );
        if committed == previous {
            return false;
        }
        previous = committed.clone();
        if matches(&crop(&frame, region)) {
            result = Some(frame);
            true
        } else {
            false
        }
    });
    result.unwrap()
}

#[test]
fn calculator_consumption_and_new_buffer_commit_precede_real_answer_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = open_focused(&mut session);
    let initial = client.inventory(&mut session, window);
    let region = answer_region(node(&initial, "text", "no answer yet"));
    // Startup used the ordinary explicit virtual callback fixture. From this
    // point only completed production readbacks can publish frame callbacks.
    session.enable_software_rendering();
    client.process.pause().unwrap();
    // Drain client packets written before the confirmed stop. The stopped
    // principal can now neither finish a draw nor queue another commit.
    session.settle();
    let before = session.window_buffer_commit(window.id).unwrap();
    let baseline = session.render_output("Virtual-1");
    assert!(baseline.surfaces.contains(&before));
    let blank = crop(&baseline, region);

    session.type_text("42");
    let collection = client.request_inventory(&mut session, window);
    session.settle();
    assert!(collection.try_complete().is_none());
    assert_eq!(
        session.window_buffer_commit(window.id),
        Some(before.clone())
    );
    let held = session.render_output("Virtual-1");
    assert_eq!(
        crop(&held, region),
        blank,
        "broker dispatch cannot draw an answer for a stopped client"
    );

    client.process.resume().unwrap();
    let consumed = await_inventory(
        &mut session,
        &collection,
        "the released application's answer to the exact inventory request",
    );
    node(&consumed, "text-field", "42");
    let completed = finished_answer(&mut client, &mut session, window, "= 42");
    assert_eq!(answer_region(node(&completed, "answer", "= 42")), region);
    // Fencing after finished_answer and selecting text forces a post-calculating redraw to trigger
    // production readback.
    let finished = session.window_buffer_commit(window.id).unwrap();
    session.chord(&[keys::LEFT_CTRL], keys::A);
    let selected = client.inventory(&mut session, window);
    node(&selected, "text-field", "42");
    let releasing = session.window_buffer_commit(window.id).unwrap();
    let release = session.render_output("Virtual-1");
    assert!(release.surfaces.contains(&releasing));
    let painted = await_answer_frame(
        &mut session,
        window,
        finished,
        region,
        "the finished answer's nonblank pixels",
        |pixels| pixels != blank,
    );
    assert_ne!(crop(&painted, region), blank);
    let before_clear = session.window_buffer_commit(window.id).unwrap();
    session.tap(keys::ESCAPE);
    let cleared = client.inventory(&mut session, window);
    node(&cleared, "text-field", EMPTY_INPUT);
    assert_eq!(
        answer_region(node(&cleared, "text", "no answer yet")),
        region
    );
    let restored = await_answer_frame(
        &mut session,
        window,
        before_clear,
        region,
        "the cleared answer's original blank pixels",
        |pixels| pixels == blank,
    );
    assert_eq!(crop(&restored, region), blank);

    close_and_retire(&mut session, &mut client, window);
}
