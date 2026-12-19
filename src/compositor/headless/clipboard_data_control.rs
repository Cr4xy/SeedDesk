//! The clipboard reaches programs with no window through `ext_data_control_v1`
//! and the wlroots `zwlr_data_control_manager_v1`, as `wl-copy` and `wl-paste`
//! use them: a coding agent in a terminal reads a copied picture this way.
//! Such a program never holds the keyboard, and reads and replaces the same
//! clipboard every focused program uses, whichever protocol it speaks, while
//! a window of its own launch holds the keyboard. A program of any other
//! launch is told nothing of the clipboard — its device receives only one
//! empty selection when made — and cannot read or replace it, unless the
//! desktop started its launch to keep the clipboard without focus, as it
//! starts the person's saved commands.
use super::probe::*;
use super::*;
use ::wayland_client::{backend::ObjectId, Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use smithay_client_toolkit::reexports::protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Protocol {
    /// `ext_data_control_v1`.
    Ext,
    /// `zwlr_data_control_manager_v1`, what wl-clipboard 2.2 speaks.
    Wlr,
}

#[derive(Clone)]
pub(super) enum ControlOffer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

impl ControlOffer {
    fn id(&self) -> ObjectId {
        match self {
            Self::Ext(offer) => offer.id(),
            Self::Wlr(offer) => offer.id(),
        }
    }

    fn receive(&self, mime_type: String, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Self::Ext(offer) => offer.receive(mime_type, fd),
            Self::Wlr(offer) => offer.receive(mime_type, fd),
        }
    }
}

#[derive(Default)]
pub(super) struct ProbeDataControl {
    offers: Vec<(ObjectId, Vec<String>)>,
    pub(super) selection: Option<(ControlOffer, Vec<String>)>,
    pub(super) selections: usize,
    sources: Vec<(ObjectId, Vec<u8>)>,
    pub(super) requests: Vec<String>,
    pub(super) cancelled: usize,
}

impl ProbeDataControl {
    fn offered(&mut self, offer: ObjectId, mime_type: String) {
        match self.offers.iter_mut().find(|(known, _)| *known == offer) {
            Some((_, mime_types)) => mime_types.push(mime_type),
            None => self.offers.push((offer, vec![mime_type])),
        }
    }

    fn selected(&mut self, offer: Option<ControlOffer>) {
        self.selections += 1;
        self.selection = offer.map(|offer| {
            let mime_types = self
                .offers
                .iter()
                .find(|(known, _)| *known == offer.id())
                .map(|(_, mime_types)| mime_types.clone())
                .unwrap_or_default();
            (offer, mime_types)
        });
    }

    fn send(&mut self, source: ObjectId, mime_type: String, fd: OwnedFd) {
        self.requests.push(mime_type);
        if let Some((_, payload)) = self.sources.iter().find(|(known, _)| *known == source) {
            let _ = File::from(fd).write_all(payload);
        }
    }
}

enum Device {
    Ext(ExtDataControlManagerV1, ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlManagerV1, ZwlrDataControlDeviceV1),
}

pub(super) struct DataControl(Device);

impl DataControl {
    pub(super) fn bind(
        session: &mut HeadlessSession,
        probe: &mut Probe,
        protocol: Protocol,
    ) -> Self {
        let handle = probe.handle();
        let device = match protocol {
            Protocol::Ext => {
                let manager: ExtDataControlManagerV1 =
                    probe.bind_global("ext_data_control_manager_v1", 1);
                let device = manager.get_data_device(probe.seat(), &handle, ());
                Device::Ext(manager, device)
            }
            Protocol::Wlr => {
                let manager: ZwlrDataControlManagerV1 =
                    probe.bind_global("zwlr_data_control_manager_v1", 2);
                let device = manager.get_data_device(probe.seat(), &handle, ());
                Device::Wlr(manager, device)
            }
        };
        session.roundtrip(probe);
        Self(device)
    }

    pub(super) fn copy(
        &self,
        session: &mut HeadlessSession,
        probe: &mut Probe,
        mime_type: &str,
        payload: &[u8],
    ) {
        self.copy_types(session, probe, &[mime_type.to_owned()], payload);
    }

    pub(super) fn copy_types(
        &self,
        session: &mut HeadlessSession,
        probe: &mut Probe,
        mime_types: &[String],
        payload: &[u8],
    ) {
        let handle = probe.handle();
        let source = match &self.0 {
            Device::Ext(manager, device) => {
                let source = manager.create_data_source(&handle, ());
                for mime_type in mime_types {
                    source.offer(mime_type.clone());
                }
                device.set_selection(Some(&source));
                source.id()
            }
            Device::Wlr(manager, device) => {
                let source = manager.create_data_source(&handle, ());
                for mime_type in mime_types {
                    source.offer(mime_type.clone());
                }
                device.set_selection(Some(&source));
                source.id()
            }
        };
        probe
            .state
            .data_control
            .sources
            .push((source, payload.to_vec()));
        session.roundtrip(probe);
    }

    /// Reads the clipboard the device was last offered as `mime_type`, or
    /// returns `None` when the device holds no offer.
    pub(super) fn read(
        session: &mut HeadlessSession,
        probe: &mut Probe,
        source: &mut Probe,
        mime_type: &str,
    ) -> Option<Vec<u8>> {
        probe.state.data_control.selection.as_ref()?;
        Some(Self::paste(session, probe, source, mime_type))
    }

    /// Reads the clipboard the device was last offered as `mime_type`, as
    /// `wl-paste --type` does. `source` is the program that answers, the one
    /// that copied, or any other once the desktop holds the copy itself.
    pub(super) fn paste(
        session: &mut HeadlessSession,
        probe: &mut Probe,
        source: &mut Probe,
        mime_type: &str,
    ) -> Vec<u8> {
        let (offer, mime_types) = probe
            .state
            .data_control
            .selection
            .clone()
            .expect("the device was offered no clipboard");
        assert!(
            mime_types.iter().any(|offered| offered == mime_type),
            "the clipboard offered {mime_types:?}, not {mime_type}"
        );
        let (mut reader, writer) = std::io::pipe().expect("a transfer pipe");
        offer.receive(mime_type.to_owned(), writer.as_fd());
        drop(writer);
        session.roundtrip(probe);
        session.roundtrip(source);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read the clipboard");
        bytes
    }
}

macro_rules! probe_data_control {
    (
        $offer_variant:ident,
        manager: $manager:ty,
        device: $device:ty, $device_events:ident,
        offer: $offer:ty, $offer_events:ident,
        source: $source:ty, $source_events:ident $(,)?
    ) => {
        ::wayland_client::delegate_noop!(ProbeState: ignore $manager);

        impl Dispatch<$device, ()> for ProbeState {
            fn event(
                state: &mut Self,
                _: &$device,
                event: $device_events::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $device_events::Event::Selection { id } => state
                        .data_control
                        .selected(id.map(ControlOffer::$offer_variant)),
                    $device_events::Event::PrimarySelection { .. } => {
                        panic!("the desktop offered a primary selection")
                    }
                    _ => {}
                }
            }

            ::wayland_client::event_created_child!(ProbeState, $device, [
                $device_events::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        probe_dispatch!($offer, () => |state, offer, event, _| {
            if let $offer_events::Event::Offer { mime_type } = event {
                state.data_control.offered(offer.id(), mime_type);
            }
        });

        probe_dispatch!($source, () => |state, source, event, _| {
            match event {
                $source_events::Event::Send { mime_type, fd } => {
                    state.data_control.send(source.id(), mime_type, fd)
                }
                $source_events::Event::Cancelled => state.data_control.cancelled += 1,
                _ => {}
            }
        });
    };
}

probe_data_control!(
    Ext,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1, ext_data_control_device_v1,
    offer: ExtDataControlOfferV1, ext_data_control_offer_v1,
    source: ExtDataControlSourceV1, ext_data_control_source_v1,
);

probe_data_control!(
    Wlr,
    manager: ZwlrDataControlManagerV1,
    device: ZwlrDataControlDeviceV1, zwlr_data_control_device_v1,
    offer: ZwlrDataControlOfferV1, zwlr_data_control_offer_v1,
    source: ZwlrDataControlSourceV1, zwlr_data_control_source_v1,
);

#[test]
fn a_program_with_no_window_pastes_a_picture_a_focused_program_copied() {
    seeddesk_test_seal::seal_test!();
    check_picture_paste(Protocol::Ext);
}

/// The same paste through the wlroots protocol, the one wl-clipboard 2.2
/// speaks. Without it, `wl-paste` opens a window of its own to read the
/// clipboard, which the person sees flash and vanish.
#[test]
fn a_program_with_no_window_pastes_a_picture_through_the_wlroots_protocol() {
    seeddesk_test_seal::seal_test!();
    check_picture_paste(Protocol::Wlr);
}

fn check_picture_paste(protocol: Protocol) {
    let mut session = HeadlessSession::start_default();
    let (mut paint, _) =
        session.open_window_as(ProbeIdentity::new("paint", 1), "Paint", (500, 400));
    let press = session.focus_window(&mut paint, "Paint");
    let picture = b"\x89PNG\r\n\x1a\nnot really a picture";
    paint.set_selection(&mut session, press, "image/png", picture);
    session.wait_for_clipboard_backup(&mut paint, "the desktop to retain the copy");

    let (mut terminal, _) =
        session.open_window_as(ProbeIdentity::new("seedterm", 2), "SeedTerm", (500, 400));
    session.focus_window(&mut terminal, "SeedTerm");
    // `wl-paste`, started in the focused terminal, is a connection of its own
    // that belongs to the terminal's launch.
    let mut wl_paste = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let _reader = DataControl::bind(&mut session, &mut wl_paste, protocol);
    let offered = wl_paste
        .state
        .data_control
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("a new data-control device was not offered the clipboard");
    assert_eq!(offered.first().map(String::as_str), Some("image/png"));
    assert_eq!(
        DataControl::paste(&mut session, &mut wl_paste, &mut paint, "image/png"),
        picture
    );
    assert_eq!(
        paint.state.data.source_requests,
        ["image/png"],
        "the paste asked the copying program again instead of using the held copy"
    );

    paint.disconnect(&mut session);
    session.roundtrip(&mut wl_paste);
    let mut unrelated = session.connect();
    assert_eq!(
        DataControl::paste(&mut session, &mut wl_paste, &mut unrelated, "image/png"),
        picture,
        "the copy did not outlive the program that made it"
    );
}

/// A program with no window, started in the focused terminal, replaces the
/// clipboard without any input to cite. Permitted data-control devices hear
/// of it at once, whichever protocol they speak, while an ordinary background
/// device hears nothing; the program focused next is offered it, and the copy
/// outlives the program that made it, read from it exactly once.
#[test]
fn a_program_with_no_window_copies_for_the_focused_program_and_its_copy_outlives_it() {
    seeddesk_test_seal::seal_test!();
    check_copy(Protocol::Ext, Protocol::Wlr);
}

#[test]
fn a_wlroots_copy_reaches_the_focused_program_and_permitted_data_control_devices() {
    seeddesk_test_seal::seal_test!();
    check_copy(Protocol::Wlr, Protocol::Ext);
}

fn check_copy(copying: Protocol, watching: Protocol) {
    let mut session = HeadlessSession::start_default();
    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let mut watcher = session.connect_as(ProbeIdentity {
        clipboard_without_focus: true,
        desktop_tools: false,
        ..ProbeIdentity::new("clipboard-watcher", 2)
    });
    let _watching = DataControl::bind(&mut session, &mut watcher, watching);
    let before = watcher.state.data_control.selections;
    let mut background_watcher = session.connect_as(ProbeIdentity::new("background-watcher", 4));
    let _background_watching = DataControl::bind(&mut session, &mut background_watcher, watching);
    assert_eq!(
        background_watcher.state.data_control.selections, 1,
        "a refused data-control device should receive one initial empty selection"
    );
    assert!(background_watcher.state.data_control.selection.is_none());

    let (mut terminal, _) =
        session.open_window_as(ProbeIdentity::new("seedterm", 3), "SeedTerm", (500, 400));
    session.focus_window(&mut terminal, "SeedTerm");
    let mut copier = session.connect_as(ProbeIdentity::new("seedterm", 3));
    let copying = DataControl::bind(&mut session, &mut copier, copying);
    let text = b"copied from a terminal";
    copying.copy(&mut session, &mut copier, "text/plain;charset=utf-8", text);
    session.wait_for_clipboard_backup(&mut copier, "the desktop to retain the copy");
    assert_eq!(copier.state.data_control.cancelled, 0);
    assert_eq!(
        copier.state.data_control.requests,
        ["text/plain;charset=utf-8"]
    );

    session.roundtrip(&mut watcher);
    assert!(
        watcher.state.data_control.selections > before,
        "a permitted data-control device did not hear of the new copy"
    );
    session.roundtrip(&mut background_watcher);
    assert_eq!(
        background_watcher.state.data_control.selections, 1,
        "a background data-control device heard of a copy it may not read"
    );
    assert!(background_watcher.state.data_control.selection.is_none());
    session.focus_window(&mut notepad, "Notepad");
    let offered = notepad
        .state
        .data
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("the focused program was not offered the copy");
    assert!(offered
        .iter()
        .any(|mime| mime == "text/plain;charset=utf-8"));
    assert_eq!(notepad.read_selection(&mut session, &mut copier), text);

    copier.disconnect(&mut session);
    session.roundtrip(&mut watcher);
    session.roundtrip(&mut notepad);
    let mut unrelated = session.connect();
    assert_eq!(
        notepad.read_selection(&mut session, &mut unrelated),
        text,
        "the copy did not outlive the program that made it"
    );
}

/// A program of a launch whose window does not hold the keyboard is told
/// nothing of the clipboard — its device receives only one empty selection at
/// creation — and cannot read or replace it: nothing running in the background
/// learns what or when the person copied or swaps it for something else. A
/// connection that belongs to no launch at all, like a service started outside
/// the session's programs, is refused the same way. Once the person focuses a
/// window of that launch, the same program receives the current clipboard,
/// reads the copy and replaces it.
#[test]
fn a_program_in_the_background_neither_reads_nor_replaces_the_clipboard() {
    seeddesk_test_seal::seal_test!();
    check_background_refused(Protocol::Ext);
}

#[test]
fn a_wlroots_program_in_the_background_neither_reads_nor_replaces_the_clipboard() {
    seeddesk_test_seal::seal_test!();
    check_background_refused(Protocol::Wlr);
}

fn check_background_refused(protocol: Protocol) {
    let mut session = HeadlessSession::start_default();
    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let (mut terminal, _) =
        session.open_window_as(ProbeIdentity::new("seedterm", 2), "SeedTerm", (500, 400));
    let press = session.focus_window(&mut notepad, "Notepad");
    let secret = b"what the person copied";
    notepad.set_selection(&mut session, press, "text/plain", secret);
    session.wait_for_clipboard_backup(&mut notepad, "the desktop to retain the copy");

    let mut background = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let device = DataControl::bind(&mut session, &mut background, protocol);
    assert!(
        background.state.data_control.selection.is_none(),
        "a program in the background was offered the clipboard"
    );
    assert_eq!(
        background.state.data_control.selections, 1,
        "a new refused device should receive exactly one empty selection"
    );
    assert_eq!(
        DataControl::read(&mut session, &mut background, &mut notepad, "text/plain")
            .unwrap_or_default(),
        b"",
        "a program in the background read the person's copy"
    );
    device.copy(
        &mut session,
        &mut background,
        "text/plain",
        b"a swapped copy",
    );
    assert_eq!(background.state.data_control.cancelled, 1);
    assert!(background.state.data_control.requests.is_empty());
    session.roundtrip(&mut notepad);
    assert_eq!(
        notepad.read_selection(&mut session, &mut background),
        secret,
        "a program in the background replaced the person's copy"
    );

    let mut unlaunched = session.connect();
    let _unlaunched_device = DataControl::bind(&mut session, &mut unlaunched, protocol);
    assert!(
        unlaunched.state.data_control.selection.is_none(),
        "a connection of no launch was offered the clipboard"
    );
    assert_eq!(
        unlaunched.state.data_control.selections, 1,
        "a connection of no launch should receive exactly one empty selection"
    );
    assert_eq!(
        DataControl::read(&mut session, &mut unlaunched, &mut notepad, "text/plain")
            .unwrap_or_default(),
        b"",
        "a connection of no launch read the person's copy"
    );

    session.focus_window(&mut terminal, "SeedTerm");
    session.roundtrip(&mut background);
    assert_eq!(
        DataControl::paste(&mut session, &mut background, &mut notepad, "text/plain"),
        secret,
        "a program of the focused launch could not read the copy"
    );
    device.copy(
        &mut session,
        &mut background,
        "text/plain",
        b"the terminal's copy",
    );
    session.wait_for_clipboard_backup(&mut background, "the desktop to retain the terminal's copy");
    assert_eq!(background.state.data_control.cancelled, 1);
    session.focus_window(&mut notepad, "Notepad");
    assert_eq!(
        notepad.read_selection(&mut session, &mut background),
        b"the terminal's copy"
    );
}

#[test]
fn a_saved_command_uses_the_clipboard_without_a_focused_window() {
    seeddesk_test_seal::seal_test!();
    for protocol in [Protocol::Ext, Protocol::Wlr] {
        let mut session = HeadlessSession::start_default();
        let (mut notepad, _) =
            session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
        let press = session.focus_window(&mut notepad, "Notepad");
        notepad.set_selection(&mut session, press, "text/plain", b"to translate");
        session.wait_for_clipboard_backup(&mut notepad, "the desktop to retain the copy");

        let mut command = session.connect_as(ProbeIdentity {
            clipboard_without_focus: true,
            desktop_tools: false,
            ..ProbeIdentity::new("desktop-entry", 2)
        });
        let device = DataControl::bind(&mut session, &mut command, protocol);
        assert_eq!(
            DataControl::paste(&mut session, &mut command, &mut notepad, "text/plain"),
            b"to translate"
        );
        device.copy(&mut session, &mut command, "text/plain", b"translated");
        session.wait_for_clipboard_backup(&mut command, "the desktop to retain the command's copy");
        assert_eq!(command.state.data_control.cancelled, 0);
        session.roundtrip(&mut notepad);
        assert_eq!(
            notepad.read_selection(&mut session, &mut command),
            b"translated"
        );
    }
}

#[test]
fn a_saved_command_the_person_runs_reads_the_clipboard_another_program_holds() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(super::launches::StandIn::generation("desktop-entry"))
            .application(super::launches::StandIn::settings()),
    );
    session.tap(keys::LEFT_META);
    session.type_text("Settings");
    let point = session.start_menu_entry("Settings");
    let before = session.launches().len();
    session.click(point);
    let settings = match &session.launches()[before..] {
        [super::launches::HeadlessLaunch::Started(launch)] => launch.clone(),
        other => panic!("Settings launched {other:?}"),
    };
    session.keep_launch_running(&settings);
    let added: serde_json::Value = session.ask_desktop_service(
        &settings,
        &serde_json::json!({"service":"application_shortcuts","version":1,
            "operation":"add-command","application":"@desktop","id":"","offset":0,
            "name":"Translate","command":"translate-clipboard","terminal":false}),
    );
    assert!(added["reason"].is_null(), "{added}");

    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1000), "Notepad", (500, 400));
    let press = session.focus_window(&mut notepad, "Notepad");
    notepad.set_selection(&mut session, press, "text/plain", b"to translate");
    session.wait_for_clipboard_backup(&mut notepad, "the desktop to retain the copy");

    let before = session.launches().len();
    let ran: serde_json::Value = session.ask_desktop_service(
        &settings,
        &serde_json::json!({"service":"desktop_actions","version":1,"operation":"run","id":"command-1"}),
    );
    assert_eq!(ran["result"], "done", "{ran}");
    let command = match &session.launches()[before..] {
        [super::launches::HeadlessLaunch::Started(launch)] => launch.clone(),
        other => panic!("the saved command launched {other:?}"),
    };
    assert!(command.clipboard_without_focus);
    let mut program = session.connect_launch(&command);
    let _device = DataControl::bind(&mut session, &mut program, Protocol::Ext);
    assert_eq!(
        DataControl::paste(&mut session, &mut program, &mut notepad, "text/plain"),
        b"to translate"
    );
}

fn numbered_mime_types(count: usize, length: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            let name = format!("application/x-seeddesk-format-{index:05}-");
            assert!(name.len() <= length, "a numbered name needs more room");
            format!("{name}{}", "x".repeat(length - name.len()))
        })
        .collect()
}

fn offered_numbered_mime_types(watcher: &Probe) -> Vec<String> {
    watcher
        .state
        .data_control
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("the watcher was not offered the copy")
        .into_iter()
        .filter(|mime_type| mime_type.starts_with("application/x-seeddesk-format-"))
        .collect()
}

#[derive(Clone, Copy)]
enum Copier {
    DataDevice,
    DataControl(Protocol),
}

/// Bounds DoS/memory growth (1024 MIME names) since every offer broadcasts all names to each
/// receiver; oversized lists are silently truncated while keeping the copy valid and the source
/// connected.
#[test]
fn a_copy_offering_too_many_formats_keeps_its_first_1024() {
    seeddesk_test_seal::seal_test!();
    check_oversized_offer(Copier::DataDevice, 1100, 48, 1024);
}

#[test]
fn a_data_control_copy_offering_too_many_formats_keeps_its_first_1024() {
    seeddesk_test_seal::seal_test!();
    check_oversized_offer(Copier::DataControl(Protocol::Ext), 1100, 48, 1024);
    check_oversized_offer(Copier::DataControl(Protocol::Wlr), 1100, 48, 1024);
}

/// Enforces a 64 KiB MIME-name byte budget so an offer fits inside the desktop's unread Wayland
/// send budget for a receiving client that is not currently reading.
#[test]
fn a_copy_offering_too_many_bytes_of_formats_keeps_the_first_that_fit() {
    seeddesk_test_seal::seal_test!();
    // 32 names of 2000 bytes are 64000 bytes; a 33rd would pass 65536.
    check_oversized_offer(Copier::DataDevice, 40, 2000, 32);
    check_oversized_offer(Copier::DataControl(Protocol::Ext), 40, 2000, 32);
    check_oversized_offer(Copier::DataControl(Protocol::Wlr), 40, 2000, 32);
}

fn check_oversized_offer(copier: Copier, count: usize, length: usize, kept: usize) {
    let mut session = HeadlessSession::start_default();
    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let press = session.focus_window(&mut notepad, "Notepad");
    let mut watcher = session.connect_as(ProbeIdentity {
        clipboard_without_focus: true,
        desktop_tools: false,
        ..ProbeIdentity::new("clipboard-watcher", 2)
    });
    let _watching = DataControl::bind(&mut session, &mut watcher, Protocol::Ext);
    let before = watcher.state.data_control.selections;

    let mut stated = numbered_mime_types(count, length);
    // A short name after the limit is ignored too: what stands is exactly a
    // prefix of what the program stated.
    stated.push("text/plain;charset=utf-8".to_owned());
    let payload = b"one copy under many names";
    let mut copier_probe = match copier {
        Copier::DataDevice => {
            let names: Vec<&str> = stated.iter().map(String::as_str).collect();
            notepad.set_selection_types(&mut session, press, &names, payload);
            None
        }
        Copier::DataControl(protocol) => {
            let (mut window, _) =
                session.open_window_as(ProbeIdentity::new("seedterm", 3), "SeedTerm", (500, 400));
            session.focus_window(&mut window, "SeedTerm");
            let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 3));
            let copying = DataControl::bind(&mut session, &mut terminal, protocol);
            copying.copy_types(&mut session, &mut terminal, &stated, payload);
            assert_eq!(
                terminal.state.data_control.cancelled, 0,
                "the copying program was told it lost the clipboard"
            );
            Some(terminal)
        }
    };
    // Each probe's roundtrip fails on any protocol error or disconnection,
    // so reaching these lines is the copying program still being connected.
    session.roundtrip(&mut notepad);
    if let Some(terminal) = copier_probe.as_mut() {
        session.roundtrip(terminal);
    }
    session.roundtrip(&mut watcher);
    assert!(
        watcher.state.data_control.selections > before,
        "the oversized copy did not become the clipboard"
    );
    let offered = offered_numbered_mime_types(&watcher);
    assert_eq!(offered.len(), kept, "the copy was not cut to its limit");
    assert_eq!(
        offered,
        stated[..kept],
        "the copy did not keep its first names"
    );
    let offered_all = watcher
        .state
        .data_control
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .unwrap_or_default();
    assert!(
        !offered_all
            .iter()
            .any(|mime_type| mime_type == "text/plain;charset=utf-8"),
        "a name stated after the limit was offered"
    );
    assert!(session.broker_running());
}

/// A background program hears nothing when the person copies — including
/// copies carrying `x-kde-passwordManagerHint` — receives only the latest
/// clipboard once its launch is focused, is not told again on an unchanged
/// focus return, and hears nothing when it loses focus and another copy is
/// made while its earlier offer reads empty.
#[test]
fn a_background_data_control_device_learns_the_clipboard_only_on_focus() {
    seeddesk_test_seal::seal_test!();
    check_deferred_observation(Protocol::Ext);
}

/// The same deferred observation through the wlroots data-control protocol.
#[test]
fn a_background_wlroots_data_control_device_learns_the_clipboard_only_on_focus() {
    seeddesk_test_seal::seal_test!();
    check_deferred_observation(Protocol::Wlr);
}

fn check_deferred_observation(protocol: Protocol) {
    let mut session = HeadlessSession::start_default();
    let (mut notepad, _) =
        session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
    let (mut terminal, _) =
        session.open_window_as(ProbeIdentity::new("seedterm", 2), "SeedTerm", (500, 400));
    let press = session.focus_window(&mut notepad, "Notepad");

    let mut background = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let _device = DataControl::bind(&mut session, &mut background, protocol);
    assert_eq!(background.state.data_control.selections, 1);
    assert!(background.state.data_control.selection.is_none());

    // (1) Two copies in notepad, the second carrying a password hint.
    notepad.set_selection(&mut session, press, "text/plain", b"ordinary copy");
    session.wait_for_clipboard_backup(&mut notepad, "the desktop to retain the first copy");
    let press = session.focus_window(&mut notepad, "Notepad");
    notepad.set_selection_types(
        &mut session,
        press,
        &["text/plain", "x-kde-passwordManagerHint"],
        b"copied password",
    );
    session.roundtrip(&mut notepad);
    let offered_on_seat = session
        .runtime
        .wayland
        .clipboard_offer
        .as_ref()
        .expect("the second copy is on the seat");
    assert!(
        offered_on_seat
            .mime_types
            .iter()
            .any(|mime| mime == "x-kde-passwordManagerHint"),
        "the seat's offer did not carry the password hint: {:?}",
        offered_on_seat.mime_types
    );
    session.roundtrip(&mut background);
    assert_eq!(
        background.state.data_control.selections, 1,
        "a background device heard of copies while another launch had focus"
    );

    // (2) Focusing the terminal brings the second copy's offer alone.
    session.focus_window(&mut terminal, "SeedTerm");
    session.roundtrip(&mut background);
    assert_eq!(
        background.state.data_control.selections, 2,
        "focusing the terminal should deliver exactly one offer for the missed copies"
    );
    let offered = background
        .state
        .data_control
        .selection
        .as_ref()
        .map(|(_, mime_types)| mime_types.clone())
        .expect("the focused launch's device did not receive the current offer");
    assert_eq!(offered, ["text/plain", "x-kde-passwordManagerHint"]);

    // (3) Leaving and returning without copying sends no new selection event.
    session.focus_window(&mut notepad, "Notepad");
    session.focus_window(&mut terminal, "SeedTerm");
    session.roundtrip(&mut background);
    assert_eq!(
        background.state.data_control.selections, 2,
        "returning to the terminal with an unchanged clipboard sent another selection"
    );

    // (4) Copying again while unfocused sends nothing and the held offer reads empty.
    let press = session.focus_window(&mut notepad, "Notepad");
    notepad.set_selection(&mut session, press, "text/plain", b"later copy");
    session.wait_for_clipboard_backup(&mut notepad, "the desktop to retain the later copy");
    session.roundtrip(&mut background);
    assert_eq!(
        background.state.data_control.selections, 2,
        "losing focus or a later background copy sent a selection event"
    );
    assert_eq!(
        DataControl::read(&mut session, &mut background, &mut notepad, "text/plain"),
        Some(Vec::new()),
        "the previously held offer did not read empty while unfocused"
    );
}
