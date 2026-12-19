//! A program that hands the broker a GPU buffer in a format it names by
//! number, end to end on a headless session: whatever number it names, a
//! format the offer did not advertise is refused with `invalid_format`, the
//! program's connection ends there, and the session goes on serving every
//! other program.
//!
//! The number is the program's own, and drm-fourcc 2.2.0 — the newest
//! release — panics formatting some of them: its `DrmFourcc` enum holds the
//! bare big-endian flag `0x80000000`, whose bytes are not text, and its
//! `UnrecognizedFourcc` takes apart a value whose four bytes are one UTF-8
//! character as though it were two. Smithay's refusal once named an
//! unadvertised format through that `Debug`, inside libwayland's dispatch
//! callback, which cannot unwind: one request from any program aborted the
//! broker and ended the whole session. SeedDesk's Smithay names the raw
//! number instead (`third-party/smithay/src/wayland/dmabuf/mod.rs`).

use super::*;
use ::wayland_client::{
    backend::protocol::ProtocolError,
    protocol::{wl_buffer, wl_callback, wl_registry},
    Connection, Dispatch, EventQueue, QueueHandle,
};
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};

/// `DRM_FORMAT_BIG_ENDIAN` alone: a flag a format may carry, never a format,
/// and the one value drm-fourcc's enum holds whose `Debug` panics.
const BIG_ENDIAN_FLAG: u32 = 0x8000_0000;

/// U+1F600 (f0 9f 98 80): drm-fourcc panics reading two chars from a 1-char UTF-8 fourcc.
const ONE_FOUR_BYTE_CHARACTER: u32 = 0x8098_9ff0;

impl HeadlessSession {
    /// Advertises `zwp_linux_dmabuf_v1` with linear `formats` like
    /// `Runtime::reconcile_dmabuf_global` (virtual displays lack a render node); no renderer
    /// imports buffers here, so protocol-only tests reject imports at GPU handoff.
    pub(super) fn offer_dmabuf(&mut self, formats: &[Fourcc]) {
        let formats = formats.iter().map(|&code| Format {
            code,
            modifier: Modifier::Linear,
        });
        // The first render node's number, as a machine's feedback would name
        // it. Nothing here opens it.
        let feedback = DmabufFeedbackBuilder::new(libc::makedev(226, 128), formats)
            .build()
            .expect("build the dmabuf offer's default feedback");
        let global = self
            .runtime
            .wayland
            .dmabuf
            .create_global_with_default_feedback::<WaylandState>(
                &self.runtime.wayland.display_handle,
                &feedback,
            );
        self.runtime.wayland.dmabuf_global = Some(global);
    }
}

/// How a program asks for its buffer to be made: answered by an event
/// (`create`), or made at once and answered by a protocol error if it cannot
/// be (`create_immed`).
#[derive(Clone, Copy, Debug)]
enum BufferRequest {
    Create,
    CreateImmediately,
}

#[derive(Default)]
struct RefusedClientState {
    /// Every global the session advertised: its name and version.
    globals: HashMap<String, (u32, u32)>,
    /// The formats and layouts the default feedback now names, and the table
    /// and entries of the one being stated.
    feedback: Vec<(u32, u64)>,
    table: Vec<(u32, u64)>,
    stated: Vec<(u32, u64)>,
    /// Ordered log of global announcements `(interface, name)`.
    global_additions: Vec<(String, u32)>,
    global_removals: Vec<u32>,
    synced: bool,
}

/// A program that may be sent away: its own connection on the test's thread,
/// pumped like a probe's, but one whose round trip ends in the protocol
/// error the broker posted, if it posted one, rather than in a failed read.
struct RefusedClient {
    connection: Connection,
    queue: EventQueue<RefusedClientState>,
    state: RefusedClientState,
    registry: wl_registry::WlRegistry,
}

impl RefusedClient {
    fn connect(session: &mut HeadlessSession) -> Self {
        let (client, server) = UnixStream::pair().expect("a client socket pair");
        server
            .set_nonblocking(true)
            .expect("a nonblocking client socket");
        admit_headless_client(server, None, &mut session.runtime);
        Self::connect_on(session, client)
    }

    fn connect_on(session: &mut HeadlessSession, client: UnixStream) -> Self {
        let connection = Connection::from_socket(client).expect("connect the client");
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            state: RefusedClientState::default(),
            registry,
        };
        client.round_trip(session).unwrap_or_else(|error| {
            panic!("the session refused a client's first request: {error}")
        });
        client
    }

    /// Asks for the default feedback, which every later change is stated on.
    fn ask_for_feedback(&mut self, session: &mut HeadlessSession) {
        let (name, _) = self.state.globals["zwp_linux_dmabuf_v1"];
        let handle = self.queue.handle();
        let dmabuf: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
            self.registry.bind(name, 4, &handle, ());
        let _feedback = dmabuf.get_default_feedback(&handle, ());
        self.round_trip(session).expect("the default feedback");
    }

    /// The layouts the feedback offers `format` in, in no order.
    fn offered(&self, format: Fourcc) -> std::collections::BTreeSet<u64> {
        self.state
            .feedback
            .iter()
            .filter(|(code, _)| *code == format as u32)
            .map(|(_, modifier)| *modifier)
            .collect()
    }

    /// Requests a GPU buffer of `format` on fresh params and returns the broker's `ProtocolError`;
    /// fails the test if accepted since none of these formats were offered.
    fn ask_for_buffer(
        &mut self,
        session: &mut HeadlessSession,
        format: u32,
        request: BufferRequest,
    ) -> ProtocolError {
        let (name, version) = *self
            .state
            .globals
            .get("zwp_linux_dmabuf_v1")
            .expect("the session offers zwp_linux_dmabuf_v1");
        // Version 3 is the oldest whose parameters make a buffer either way.
        assert!(version >= 3, "zwp_linux_dmabuf_v1 is older than version 3");
        let handle = self.queue.handle();
        let dmabuf: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
            self.registry.bind(name, 3, &handle, ());
        // No plane is added: the format is the first thing a request is
        // judged by, and a program needs no buffer of its own to name one.
        let params = dmabuf.create_params(&handle, ());
        let flags = zwp_linux_buffer_params_v1::Flags::empty();
        match request {
            BufferRequest::Create => params.create(1, 1, format, flags),
            BufferRequest::CreateImmediately => {
                let _buffer = params.create_immed(1, 1, format, flags, &handle, ());
            }
        }
        match self.round_trip(session) {
            Err(error) => error,
            Ok(()) => panic!(
                "the broker answered a request for a buffer of format {format:#x} ({request:?}) \
                 without refusing it"
            ),
        }
    }

    fn round_trip(&mut self, session: &mut HeadlessSession) -> Result<(), ProtocolError> {
        self.state.synced = false;
        self.connection.display().sync(&self.queue.handle(), ());
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            if let Some(error) = self.connection.protocol_error() {
                return Err(error);
            }
            // A connection the broker ended refuses the flush, and the error
            // it posted before ending it is read below.
            let _ = self.connection.flush();
            session.turn(Some(Duration::ZERO));
            if let Some(read) = self.queue.prepare_read() {
                let mut descriptor = libc::pollfd {
                    fd: read.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one live descriptor and a zero timeout.
                let ready = unsafe { libc::poll(&mut descriptor, 1, 0) } > 0;
                if ready {
                    match read.read() {
                        Ok(_) | Err(::wayland_client::backend::WaylandError::Protocol(_)) => {}
                        Err(::wayland_client::backend::WaylandError::Io(error)) => panic!(
                            "the client's connection ended without a protocol error: {error}"
                        ),
                    }
                }
            }
            if self.connection.protocol_error().is_none() {
                self.queue
                    .dispatch_pending(&mut self.state)
                    .expect("dispatch the client's events");
            }
            if self.state.synced {
                return Ok(());
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung answering a client\n{}",
                crate::clock::harness::watchdog_report()
            );
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for RefusedClientState {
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
            } => {
                state.global_additions.push((interface.clone(), name));
                state.globals.insert(interface, (name, version));
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.global_removals.push(name);
                state.globals.retain(|_, (existing, _)| *existing != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for RefusedClientState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
        }
    }
}

::wayland_client::delegate_noop!(RefusedClientState: ignore zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for RefusedClientState {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use std::os::unix::fs::FileExt as _;
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                let mut table = vec![0; size as usize];
                std::fs::File::from(fd)
                    .read_exact_at(&mut table, 0)
                    .expect("read the format table");
                state.table = table
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|entry| {
                        (
                            u32::from_ne_bytes(entry[..4].try_into().unwrap()),
                            u64::from_ne_bytes(entry[8..].try_into().unwrap()),
                        )
                    })
                    .collect();
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                for index in indices.as_chunks::<2>().0 {
                    let index = u16::from_ne_bytes(*index);
                    state.stated.push(state.table[usize::from(index)]);
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                state.feedback = std::mem::take(&mut state.stated);
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for RefusedClientState {
    fn event(
        _: &mut Self,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    ::wayland_client::event_created_child!(RefusedClientState, zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (wl_buffer::WlBuffer, ()),
    ]);
}

::wayland_client::delegate_noop!(RefusedClientState: ignore wl_buffer::WlBuffer);

/// Tests that a bare big-endian flag (via `create` or `create_immed`) and a non-fourcc u32 each
/// fail with `invalid_format` naming the hex value, while an existing client keeps its connection
/// and window.
#[test]
fn a_program_naming_a_number_no_format_has_is_refused_and_the_session_goes_on() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    session.offer_dmabuf(&[Fourcc::Argb8888, Fourcc::Xrgb8888]);
    let mut editor = session.connect();
    editor.create_window(&mut session, "Editor", (500, 300), None);
    let window = session.window_id("Editor");

    for (format, request) in [
        (BIG_ENDIAN_FLAG, BufferRequest::CreateImmediately),
        (BIG_ENDIAN_FLAG, BufferRequest::Create),
        (ONE_FOUR_BYTE_CHARACTER, BufferRequest::CreateImmediately),
    ] {
        let mut client = RefusedClient::connect(&mut session);
        let refusal = client.ask_for_buffer(&mut session, format, request);
        assert_eq!(
            (refusal.object_interface.as_str(), refusal.code),
            (
                "zwp_linux_buffer_params_v1",
                zwp_linux_buffer_params_v1::Error::InvalidFormat as u32
            ),
            "a buffer of format {format:#x} ({request:?}) was refused with {refusal:?}"
        );
        assert!(
            refusal.message.contains(&format!("{format:x}")),
            "the refusal of format {format:#x} ({request:?}) does not name it: {refusal:?}"
        );
    }

    assert!(
        session.broker_running(),
        "the broker stopped serving the session"
    );
    session.roundtrip(&mut editor);
    assert!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == window && record.shell.alive()),
        "the program already on the session lost its window"
    );
    editor.disconnect(&mut session);
}

#[test]
fn out_of_order_dmabuf_planes_keep_their_indices_and_gaps_are_refused() {
    seeddesk_test_seal::seal_test!();
    use smithay::backend::allocator::dmabuf::Dmabuf;
    use std::{os::fd::AsFd, sync::Mutex};
    let mut session = HeadlessSession::start_default();
    session.offer_dmabuf(&[Fourcc::Nv12]);
    session
        .runtime
        .wayland
        .seat
        .user_data()
        .insert_if_missing(Mutex::<Vec<Dmabuf>>::default);
    let first = tempfile::tempfile().unwrap();
    let second = tempfile::tempfile().unwrap();
    first.set_len(256).unwrap();
    second.set_len(256).unwrap();
    let params = |client: &RefusedClient| {
        let (name, _) = client.state.globals["zwp_linux_dmabuf_v1"];
        let manager: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
            client.registry.bind(name, 3, &client.queue.handle(), ());
        manager.create_params(&client.queue.handle(), ())
    };
    let mut client = RefusedClient::connect(&mut session);
    let buffer = params(&client);
    buffer.add(second.as_fd(), 1, 64, 8, 0, 0);
    buffer.add(first.as_fd(), 0, 8, 16, 0, 0);
    buffer.create(
        8,
        4,
        Fourcc::Nv12 as u32,
        zwp_linux_buffer_params_v1::Flags::empty(),
    );
    client.round_trip(&mut session).unwrap();
    {
        let observed = session
            .runtime
            .wayland
            .seat
            .user_data()
            .get::<Mutex<Vec<Dmabuf>>>()
            .unwrap()
            .lock()
            .unwrap();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].offsets().collect::<Vec<_>>(), [8, 64]);
        assert_eq!(observed[0].strides().collect::<Vec<_>>(), [16, 8]);
        use std::os::unix::fs::MetadataExt;
        let inodes = observed[0]
            .handles()
            .map(|fd| {
                std::fs::File::from(fd.try_clone_to_owned().unwrap())
                    .metadata()
                    .unwrap()
                    .ino()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            inodes,
            [
                first.metadata().unwrap().ino(),
                second.metadata().unwrap().ino()
            ]
        );
    }
    for gap in [None, Some(1), Some(2)] {
        let mut client = RefusedClient::connect(&mut session);
        let buffer = params(&client);
        if let Some(index) = gap {
            buffer.add(first.as_fd(), index, 0, 16, 0, 0);
        }
        buffer.create(
            8,
            4,
            Fourcc::Nv12 as u32,
            zwp_linux_buffer_params_v1::Flags::empty(),
        );
        let refusal = client.round_trip(&mut session).unwrap_err();
        assert_eq!(
            refusal.code,
            zwp_linux_buffer_params_v1::Error::Incomplete as u32
        );
    }
    assert_eq!(
        session
            .runtime
            .wayland
            .seat
            .user_data()
            .get::<Mutex<Vec<Dmabuf>>>()
            .unwrap()
            .lock()
            .unwrap()
            .len(),
        1
    );
    assert!(session.broker_running());
}

#[test]
fn dmabuf_and_explicit_sync_globals_survive_scanout_only_changes() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut client = RefusedClient::connect(&mut session);

    let card0 = libc::makedev(226, 0);
    let card1 = libc::makedev(226, 1);
    let render0 = libc::makedev(226, 128);
    let render1 = libc::makedev(226, 129);
    let argb_linear = Format {
        code: Fourcc::Argb8888,
        modifier: Modifier::Linear,
    };
    let xrgb_linear = Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    };
    let argb_invalid = Format {
        code: Fourcc::Argb8888,
        modifier: Modifier::Invalid,
    };

    assert!(DmabufOffer::new(render0, std::iter::empty()).is_none());

    let mut explicit_sync_publishes = 0_u32;

    fn reconcile(
        session: &mut HeadlessSession,
        scanout: Option<libc::dev_t>,
        render: libc::dev_t,
        formats: &[Format],
        explicit_sync_publishes: &mut u32,
    ) -> (Option<libc::dev_t>, bool) {
        let mut active_scanout = None;
        let mut last_retained = false;
        let input = scanout.and_then(|scanout| {
            let offer = DmabufOffer::new(render, formats.iter().copied())?;
            Some((scanout, offer, formats.to_vec()))
        });
        session.runtime.reconcile_dmabuf_offer(
            input,
            |_runtime, scanout_dev_id, retained| {
                active_scanout = Some(scanout_dev_id);
                last_retained = retained;
            },
            |runtime| {
                *explicit_sync_publishes += 1;
                let file = tempfile::tempfile().expect("syncobj placeholder fd");
                let drm_fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
                runtime.wayland.explicit_sync = Some(DrmSyncobjState::new::<WaylandState>(
                    &runtime.wayland.display_handle,
                    drm_fd,
                ));
            },
        );
        (active_scanout, last_retained)
    }

    let (active_scanout, last_retained) = reconcile(
        &mut session,
        Some(card0),
        render0,
        &[argb_linear, xrgb_linear],
        &mut explicit_sync_publishes,
    );
    client.round_trip(&mut session).unwrap();
    let dmabuf_v1 = client.state.globals["zwp_linux_dmabuf_v1"].0;
    let syncobj_v1 = client.state.globals["wp_linux_drm_syncobj_manager_v1"].0;
    assert_eq!(active_scanout, Some(card0));
    assert!(!last_retained);
    assert_eq!(explicit_sync_publishes, 1);
    assert_eq!(
        session.runtime.wayland.dmabuf_offer,
        DmabufOffer::new(render0, [argb_linear, xrgb_linear])
    );

    // 2. Scanout-only change to card1 with identical render node and formats
    //    (even in a different order): both globals must be retained intact.
    client.state.global_additions.clear();
    client.state.global_removals.clear();
    let (active_scanout, last_retained) = reconcile(
        &mut session,
        Some(card1),
        render0,
        &[xrgb_linear, argb_linear, argb_linear],
        &mut explicit_sync_publishes,
    );
    client.round_trip(&mut session).unwrap();
    assert_eq!(active_scanout, Some(card1));
    assert!(
        last_retained,
        "scanout-only change withdrew the dmabuf global"
    );
    assert_eq!(explicit_sync_publishes, 1);
    assert!(
        client.state.global_removals.is_empty(),
        "scanout-only change removed globals: {:?}",
        client.state.global_removals
    );
    assert!(
        client.state.global_additions.is_empty(),
        "scanout-only change re-announced globals: {:?}",
        client.state.global_additions
    );
    assert_eq!(client.state.globals["zwp_linux_dmabuf_v1"].0, dmabuf_v1);
    assert_eq!(
        client.state.globals["wp_linux_drm_syncobj_manager_v1"].0,
        syncobj_v1
    );

    // 3. Format/modifier offer change on the same scanout + render node must
    //    withdraw and re-advertise both globals cleanly.
    client.state.global_additions.clear();
    client.state.global_removals.clear();
    let (_, last_retained) = reconcile(
        &mut session,
        Some(card1),
        render0,
        &[argb_invalid],
        &mut explicit_sync_publishes,
    );
    client.round_trip(&mut session).unwrap();
    assert!(!last_retained);
    assert_eq!(explicit_sync_publishes, 2);
    assert!(client.state.global_removals.contains(&dmabuf_v1));
    assert!(client.state.global_removals.contains(&syncobj_v1));
    let dmabuf_v2 = client.state.globals["zwp_linux_dmabuf_v1"].0;
    let syncobj_v2 = client.state.globals["wp_linux_drm_syncobj_manager_v1"].0;
    assert_ne!(dmabuf_v2, dmabuf_v1);
    assert_ne!(syncobj_v2, syncobj_v1);

    // 4. Render-node change with identical scanout + formats must withdraw and
    //    re-advertise both globals cleanly.
    client.state.global_additions.clear();
    client.state.global_removals.clear();
    let (_, last_retained) = reconcile(
        &mut session,
        Some(card1),
        render1,
        &[argb_invalid],
        &mut explicit_sync_publishes,
    );
    client.round_trip(&mut session).unwrap();
    assert!(!last_retained);
    assert_eq!(explicit_sync_publishes, 3);
    assert!(client.state.global_removals.contains(&dmabuf_v2));
    assert!(client.state.global_removals.contains(&syncobj_v2));
    let dmabuf_v3 = client.state.globals["zwp_linux_dmabuf_v1"].0;
    let syncobj_v3 = client.state.globals["wp_linux_drm_syncobj_manager_v1"].0;
    assert_ne!(dmabuf_v3, dmabuf_v2);
    assert_ne!(syncobj_v3, syncobj_v2);
    assert_eq!(
        session
            .runtime
            .wayland
            .dmabuf_offer
            .as_ref()
            .map(|offer| offer.render_node),
        Some(render1)
    );

    // 5. Unavailability must withdraw both globals and clear persisted state.
    client.state.global_additions.clear();
    client.state.global_removals.clear();
    let _ = reconcile(
        &mut session,
        None,
        render1,
        &[],
        &mut explicit_sync_publishes,
    );
    client.round_trip(&mut session).unwrap();
    assert!(client.state.global_removals.contains(&dmabuf_v3));
    assert!(client.state.global_removals.contains(&syncobj_v3));
    assert!(!client.state.globals.contains_key("zwp_linux_dmabuf_v1"));
    assert!(!client
        .state
        .globals
        .contains_key("wp_linux_drm_syncobj_manager_v1"));
    assert!(session.runtime.wayland.dmabuf_global.is_none());
    assert!(session.runtime.wayland.explicit_sync.is_none());
    assert!(session.runtime.wayland.dmabuf_device.is_none());
    assert!(session.runtime.wayland.dmabuf_offer.is_none());
}

/// A render daemon taking over changes which buffers clients are asked to make
/// first, never the global they made their buffers on: the new preference is
/// new default feedback on the same `zwp_linux_dmabuf_v1`.
#[test]
fn a_new_preference_keeps_the_dmabuf_global_and_states_new_feedback() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut client = RefusedClient::connect(&mut session);
    let card0 = libc::makedev(226, 0);
    let render0 = libc::makedev(226, 128);
    let linear = Format {
        code: Fourcc::Xbgr8888,
        modifier: Modifier::Linear,
    };
    let tiled = Format {
        code: Fourcc::Xbgr8888,
        modifier: Modifier::from(0x0300_0000_0060_6014),
    };
    let formats = [linear, tiled];
    let reconcile = |session: &mut HeadlessSession, preferred: &[Format]| -> bool {
        let offer = DmabufOffer::new(render0, formats).unwrap().preferring(
            preferred
                .iter()
                .map(|format| (format.code as u32, u64::from(format.modifier))),
        );
        let mut retained = None;
        session.runtime.reconcile_dmabuf_offer(
            Some((card0, offer, formats.to_vec())),
            |_runtime, _scanout, kept| retained = Some(kept),
            |_runtime| {},
        );
        retained.expect("an offer was reconciled")
    };

    assert!(!reconcile(&mut session, &[]));
    client.round_trip(&mut session).unwrap();
    let global = client.state.globals["zwp_linux_dmabuf_v1"].0;
    client.state.global_additions.clear();
    client.state.global_removals.clear();

    assert!(reconcile(&mut session, &[tiled]));
    client.round_trip(&mut session).unwrap();
    assert!(client.state.global_removals.is_empty());
    assert!(client.state.global_additions.is_empty());
    assert_eq!(client.state.globals["zwp_linux_dmabuf_v1"].0, global);
    let offer = session.runtime.wayland.dmabuf_offer.as_ref().unwrap();
    assert_eq!(
        offer.preferred,
        [(Fourcc::Xbgr8888 as u32, 0x0300_0000_0060_6014)]
    );
    assert_eq!(offer.formats.len(), 2);

    assert!(reconcile(&mut session, &[tiled]));
    client.round_trip(&mut session).unwrap();
    assert!(client.state.global_removals.is_empty());
    assert!(client.state.global_additions.is_empty());
    assert!(session.broker_running());
}

/// DRI3 flattens dmabuf layouts without preference order, so XWayland is offered only layouts the
/// render daemon also imports while Wayland clients keep all layouts in order; updates re-use the X
/// server's existing global.
#[test]
fn an_x_server_is_offered_only_layouts_the_render_daemon_imports() {
    use smithay::xwayland::XWayland;
    use std::os::unix::process::ExitStatusExt as _;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    const TILED: u64 = 0x0300_0000_0060_6014;
    const COMPRESSED: u64 = 0x0300_0000_00e0_8014;
    let implicit = u64::from(Modifier::Invalid);
    let formats: Vec<Format> = [
        (Fourcc::Xrgb8888, 0),
        (Fourcc::Xrgb8888, TILED),
        (Fourcc::Xrgb8888, COMPRESSED),
        (Fourcc::Xrgb8888, implicit),
        // The daemon imports this one in no layout at all.
        (Fourcc::Xrgb2101010, TILED),
        (Fourcc::Xrgb2101010, COMPRESSED),
    ]
    .into_iter()
    .map(|(code, modifier)| Format {
        code,
        modifier: Modifier::from(modifier),
    })
    .collect();
    let reconcile = |session: &mut HeadlessSession, preferred: &[(u32, u64)]| {
        let offer = DmabufOffer::new(libc::makedev(226, 128), formats.iter().copied())
            .unwrap()
            .preferring(preferred.iter().copied());
        session.runtime.reconcile_dmabuf_offer(
            Some((libc::makedev(226, 0), offer, formats.clone())),
            |_, _, _| {},
            |_| {},
        );
    };
    reconcile(&mut session, &[]);

    let mut socket = None;
    let prepared = XWayland::prepare_with_launcher(
        1,
        Vec::new(),
        Vec::<(String, String)>::new(),
        std::process::Stdio::null(),
        std::process::Stdio::null(),
        initialize_x11_frame_clocks,
        |_, descriptors| {
            socket = Some(UnixStream::from(descriptors.wayland.try_clone_to_owned()?));
            Ok(smithay::xwayland::XWaylandProcess::new(|| {
                Ok(std::process::ExitStatus::from_raw(0))
            }))
        },
    )
    .expect("prepare an X server's connection");
    let (_server, _client) = prepared
        .adopt(&session.runtime.wayland.display_handle)
        .expect("adopt the X server's connection");
    let mut x_server = RefusedClient::connect_on(&mut session, socket.unwrap());
    let mut program = RefusedClient::connect(&mut session);
    for client in [&mut x_server, &mut program] {
        let seen = client
            .state
            .global_additions
            .iter()
            .filter(|(interface, _)| interface == "zwp_linux_dmabuf_v1")
            .count();
        assert_eq!(seen, 1, "a client sees exactly one offer");
        client.ask_for_feedback(&mut session);
    }
    let every = std::collections::BTreeSet::from([0, TILED, COMPRESSED, implicit]);
    // Before a daemon says what it imports, everybody is offered everything.
    assert_eq!(x_server.offered(Fourcc::Xrgb8888), every);
    assert_eq!(program.offered(Fourcc::Xrgb8888), every);

    reconcile(&mut session, &[(Fourcc::Xrgb8888 as u32, TILED)]);
    x_server.round_trip(&mut session).unwrap();
    program.round_trip(&mut session).unwrap();
    assert_eq!(
        x_server.offered(Fourcc::Xrgb8888),
        std::collections::BTreeSet::from([TILED, implicit])
    );
    assert_eq!(
        x_server.offered(Fourcc::Xrgb2101010),
        std::collections::BTreeSet::from([TILED, COMPRESSED])
    );
    assert_eq!(program.offered(Fourcc::Xrgb8888), every);
    assert_eq!(
        program.state.feedback.first(),
        Some(&(Fourcc::Xrgb8888 as u32, TILED))
    );
    assert!(x_server.state.global_removals.is_empty());
    assert!(program.state.global_removals.is_empty());

    session
        .runtime
        .reconcile_dmabuf_offer(None::<(_, _, Vec<Format>)>, |_, _, _| {}, |_| {});
    x_server.round_trip(&mut session).unwrap();
    program.round_trip(&mut session).unwrap();
    assert!(!x_server.state.globals.contains_key("zwp_linux_dmabuf_v1"));
    assert!(!program.state.globals.contains_key("zwp_linux_dmabuf_v1"));
    assert!(session.runtime.wayland.x_dmabuf_global.is_none());
}
