//! What one launch may make the broker keep open, end to end on a headless
//! session whose limits are set small: its connections, its `wl_shm` pools and
//! its dmabuf planes are counted, the one past the limit is refused, and other
//! launches go on. At the session's total the launch holding the most is
//! ended, and only that one.
//!
//! The limits are the session's own rather than the machine's descriptor
//! table, so nothing here depends on how many descriptors the test process
//! holds. Explicit-sync timelines need a DRM device to import, which a
//! headless session has none of; they are charged by the same one admission.

use super::probe::*;
use super::*;
use ::wayland_client::protocol::{wl_shm, wl_shm_pool};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use std::io::Read;

::wayland_client::delegate_noop!(ProbeState: ignore ZwpLinuxDmabufV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpLinuxBufferParamsV1);

/// What one connection is charged.
const CONNECTION: usize = 3;

fn start(connections: usize, descriptors: usize, total: usize) -> HeadlessSession {
    let session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .descriptor_limits(DescriptorLimits {
                connections,
                descriptors,
                session: total,
            })
            .capture_logs(),
    );
    assert_eq!(
        session.runtime.wayland.session_descriptors(),
        0,
        "the session starts with nothing charged"
    );
    session
}

fn launch(serial: u64) -> DesktopApplicationInstance {
    DesktopApplicationInstance::Launch { serial }
}

fn held(session: &HeadlessSession, serial: u64) -> (usize, usize) {
    session.runtime.wayland.launch_descriptors(launch(serial))
}

fn pools(probe: &Probe, count: usize) -> Vec<wl_shm_pool::WlShmPool> {
    let shm: wl_shm::WlShm = probe.bind_global("wl_shm", 1);
    let file = tempfile::tempfile().expect("a pool's file");
    file.set_len(4096).expect("size the pool's file");
    (0..count)
        .map(|_| shm.create_pool(file.as_fd(), 4096, &probe.handle(), ()))
        .collect()
}

fn planes(probe: &Probe, count: usize) -> Vec<ZwpLinuxBufferParamsV1> {
    let dmabuf: ZwpLinuxDmabufV1 = probe.bind_global("zwp_linux_dmabuf_v1", 3);
    let file = tempfile::tempfile().expect("a plane's file");
    (0..count)
        .map(|_| {
            let params = dmabuf.create_params(&probe.handle(), ());
            params.add(file.as_fd(), 0, 0, 64, 0, 0);
            params
        })
        .collect()
}

fn connection(session: &mut HeadlessSession, application_id: &str, serial: u64) -> UnixStream {
    let (client, server) = UnixStream::pair().expect("a connection");
    server
        .set_nonblocking(true)
        .expect("a nonblocking connection");
    let identity = ApplicationConnectionIdentity {
        application_id: application_id.to_owned(),
        launch_pid: launches::launch_pid(serial),
        instance: launch(serial),
        launch_context: 0,
        clipboard_without_focus: false,
        desktop_tools: false,
    };
    admit_headless_client(server, Some(identity), &mut session.runtime);
    client
}

fn is_closed(connection: &mut UnixStream) -> bool {
    connection
        .set_nonblocking(true)
        .expect("a nonblocking connection");
    matches!(connection.read(&mut [0_u8; 1]), Ok(0))
}

/// Connections past a launch's limit are closed before becoming Wayland clients and their
/// descriptor charges are refunded, allowing the launch to connect again while other launches are
/// unaffected.
#[test]
fn the_connection_past_a_launchs_limit_is_closed() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(4, 1000, 10_000);
    let mut open: Vec<_> = (0..4)
        .map(|_| connection(&mut session, "crowded", 1))
        .collect();
    assert!(!open.iter_mut().any(is_closed));
    assert_eq!(held(&session, 1), (4, 4 * CONNECTION));

    let mut refused = connection(&mut session, "crowded", 1);
    assert!(
        is_closed(&mut refused),
        "the fifth connection was not closed"
    );
    assert_eq!(held(&session, 1), (4, 4 * CONNECTION));
    let mut again = connection(&mut session, "crowded", 1);
    assert!(is_closed(&mut again));
    assert_eq!(
        session
            .logged("wayland_launch_descriptor_limit_reached")
            .len(),
        1,
        "one burst is named once"
    );

    let mut other = connection(&mut session, "other", 2);
    assert!(!is_closed(&mut other));
    assert_eq!(held(&session, 2), (1, CONNECTION));

    drop(open);
    session.wait_for("the closed connections to be given back", |session| {
        held(session, 1) == (0, 0)
    });
    let mut fresh = connection(&mut session, "crowded", 1);
    assert!(!is_closed(&mut fresh));
}

/// Exceeding a launch's shm-pool limit sends OOM and terminates the program while reclaiming all
/// descriptors it held and leaving other launches unaffected.
#[test]
fn a_program_asking_for_more_pools_than_its_launch_may_keep_is_ended() {
    seeddesk_test_seal::seal_test!();
    const LIMIT: usize = 16;
    let mut session = start(64, LIMIT, 10_000);
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 2));
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));

    let kept = pools(&program, LIMIT - CONNECTION);
    session.roundtrip(&mut program);
    assert_eq!(held(&session, 1), (1, LIMIT));
    kept[0].destroy();
    session.roundtrip(&mut program);
    assert_eq!(held(&session, 1), (1, LIMIT - 1));
    let _replaced = pools(&program, 1);
    session.roundtrip(&mut program);

    let _refused = pools(&program, 1);
    let refusal = session.protocol_refusal(&mut program);
    assert_eq!(
        (refusal.object_interface.as_str(), refusal.code),
        ("wl_display", 2),
        "the program was not told it was out of room: {refusal:?}"
    );
    let _granted = pools(&bystander, 1);
    session.roundtrip(&mut bystander);
    assert_eq!(held(&session, 2), (1, CONNECTION + 1));

    drop(program);
    session.wait_for("the ended program's pools to be given back", |session| {
        held(session, 1) == (0, 0)
    });
    assert_eq!(
        session.runtime.wayland.session_descriptors(),
        CONNECTION + 1
    );
}

/// The planes of a buffer count from the moment they are added, whether a
/// buffer is ever made of them or not.
#[test]
fn a_program_adding_more_planes_than_its_launch_may_keep_is_ended() {
    seeddesk_test_seal::seal_test!();
    const LIMIT: usize = 16;
    let mut session = start(64, LIMIT, 10_000);
    session.offer_dmabuf(&[smithay::backend::allocator::Fourcc::Argb8888]);
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));

    let kept = planes(&program, LIMIT - CONNECTION);
    session.roundtrip(&mut program);
    assert_eq!(held(&session, 1), (1, LIMIT));
    kept[0].destroy();
    session.roundtrip(&mut program);
    assert_eq!(held(&session, 1), (1, LIMIT - 1));

    let _refused = planes(&program, 2);
    let refusal = session.protocol_refusal(&mut program);
    assert_eq!(
        (refusal.object_interface.as_str(), refusal.code),
        ("wl_display", 2),
        "the program was not told it was out of room: {refusal:?}"
    );
    drop(program);
    session.wait_for("the ended program's planes to be given back", |session| {
        held(session, 1) == (0, 0)
    });
}

/// At the session total, only the heaviest-holding launch is terminated and the request succeeds;
/// its remaining held descriptors stop counting immediately so other launches are not
/// cascade-killed and it can reconnect later.
#[test]
fn the_sessions_total_ends_only_the_launch_holding_the_most() {
    seeddesk_test_seal::seal_test!();
    const TOTAL: usize = 48;
    let mut session = start(64, 1000, TOTAL);
    let mut heavy = session.connect_as(ProbeIdentity::new("heavy", 1));
    let mut heavy_second = session.connect_as(ProbeIdentity::new("heavy", 1));
    let mut small = session.connect_as(ProbeIdentity::new("small", 2));
    let mut asking = session.connect_as(ProbeIdentity::new("asking", 3));
    let _heavy_pools = pools(&heavy, 24);
    session.roundtrip(&mut heavy);
    let spent = session.runtime.wayland.session_descriptors();
    assert_eq!(spent, 4 * CONNECTION + 24);

    let _asked = pools(&asking, TOTAL - spent + 1);
    session.roundtrip(&mut asking);
    assert_eq!(
        session
            .logged("wayland_launch_descriptor_flood_disconnected")
            .len(),
        1
    );
    let _more = pools(&asking, 8);
    session.roundtrip(&mut asking);
    let _small_pools = pools(&small, 4);
    session.roundtrip(&mut small);
    assert!(session.runtime.wayland.session_descriptors() > TOTAL);
    assert_eq!(
        session
            .logged("wayland_launch_descriptor_flood_disconnected")
            .len(),
        1,
        "another launch was ended while the first still goes"
    );

    for ended in [&mut heavy, &mut heavy_second] {
        let refusal = session.protocol_refusal(ended);
        assert_eq!(
            (refusal.object_interface.as_str(), refusal.code),
            ("wl_display", 2),
            "{refusal:?}"
        );
    }
    drop(heavy);
    drop(heavy_second);
    session.wait_for("the ended launch to be given back", |session| {
        session.runtime.wayland.session_descriptors() == held(session, 2).1 + held(session, 3).1
    });

    let mut again = session.connect_as(ProbeIdentity::new("heavy", 1));
    session.roundtrip(&mut again);
    assert_eq!(held(&session, 1), (1, CONNECTION));
}

#[test]
fn the_launch_holding_the_most_is_refused_at_the_sessions_total() {
    seeddesk_test_seal::seal_test!();
    const TOTAL: usize = 32;
    let mut session = start(64, 1000, TOTAL);
    let mut small = session.connect_as(ProbeIdentity::new("small", 2));
    let mut heavy = session.connect_as(ProbeIdentity::new("heavy", 1));
    let _pools = pools(&heavy, TOTAL);
    let refusal = session.protocol_refusal(&mut heavy);
    assert_eq!(
        (refusal.object_interface.as_str(), refusal.code),
        ("wl_display", 2),
        "{refusal:?}"
    );
    session.roundtrip(&mut small);
    drop(heavy);
    session.wait_for("the ended launch to be given back", |session| {
        session.runtime.wayland.session_descriptors() == CONNECTION
    });
}
