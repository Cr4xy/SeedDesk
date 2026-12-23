use super::*;
use seeddesk_core::authentication::NoDumpBytes;
use seeddesk_core::desktop_protocol::{
    ApplicationLaunchFailureKind, ClipboardPreservationFailureKind, DesktopTabletChange,
    InputRoutingEvent, ShellTouchChange, VirtualKeyOrigin, DESKTOP_PROTOCOL_RESTART_REQUIRED,
};
use seeddesk_core::performance::stall_watch;

pub(super) fn json_service_reply(request: u64, reply: impl Serialize) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(&reply).expect("bounded desktop service reply"),
    }
}

pub(super) fn decode_service_call<T: serde::de::DeserializeOwned>(
    body: &[u8],
    descriptor: bool,
    valid: impl FnOnce(&T) -> bool,
) -> Option<T> {
    if descriptor {
        return None;
    }
    serde_json::from_slice::<T>(body).ok().filter(valid)
}

pub(super) fn run() {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    match arguments.as_slice() {
        [argument] if argument == APPEARANCE_RECOVERY_ARGUMENT => {
            APPEARANCE_RECOVERY.with(|recovering| recovering.set(true));
            RECOVERY_REPLACEMENT.with(|replacement| replacement.set(true));
        }
        [argument, path, scratch] if argument == crate::appearance_import::ARGUMENT => {
            crate::appearance_import::run(path, Path::new(scratch));
            return;
        }
        #[cfg(feature = "fault-injection")]
        [argument, rest @ ..] if argument == "--seeddesk-gpu-reference" => {
            if let Err(error) = crate::gpu_scene_fixture::run_reference(rest) {
                eprintln!("GPU reference failed: {error:#}");
                std::process::exit(2);
            }
            return;
        }
        // One screen-share capture's PipeWire producer, started by this
        // desktop's portal with the broker's frame pipe on standard input.
        [argument, rest @ ..] if argument == crate::portal_media::PRODUCER_ARGUMENT => {
            crate::portal_media::serve(rest);
        }
        // This desktop's camera watcher over PipeWire, started with the
        // connected socket on standard input and JSON-line reports on stdout.
        [argument, rest @ ..] if argument == crate::camera::pipewire::ARGUMENT => {
            crate::camera::pipewire::run(rest);
        }
        [argument] if argument == "--seeddesk-desktop-contract-key" => {
            println!("{}", seeddesk_desktop_contract::current());
            return;
        }
        [argument] if argument == "--seeddesk-build-id" => {
            println!("{}", build_id());
            return;
        }
        [argument] if argument == "--seeddesk-manifest" => {
            let manifest = generation_manifest(desktop_policy());
            let mut encoded = serde_json::to_vec(&manifest)
                .expect("serialize the compile-time generation manifest");
            encoded.push(b'\n');
            if encoded.len() > MAX_PROTOCOL_MESSAGE_BYTES {
                eprintln!("SeedDesk desktop manifest exceeds the protocol message limit");
                std::process::exit(2);
            }
            io::stdout()
                .lock()
                .write_all(&encoded)
                .expect("write the bounded compile-time generation manifest");
            return;
        }
        // The desktop's own portal, started by a program's session bus rather
        // than by the broker, for appearance and user-authorized capture.
        [argument] if argument == appearance::PORTAL_ARGUMENT => {
            if appearance::serve().is_err() {
                // Omit raw portal error details from stderr because they can carry private runtime
                // paths.
                eprintln!("desktop_portal_failed failure=startup_or_protocol");
                std::process::exit(1);
            }
            return;
        }
        [argument] if argument == crate::file_manager::ARGUMENT => {
            if crate::file_manager::serve(opening_services::directory_handler).is_err() {
                eprintln!("file_manager_failed failure=startup_or_protocol");
                std::process::exit(1);
            }
            return;
        }
        [argument] if argument == appearance::SCREENSAVER_ARGUMENT => {
            if let Err(error) = appearance::serve_screensaver() {
                eprintln!("SeedDesk idle-inhibition service failed: {error:#}");
                std::process::exit(1);
            }
            return;
        }
        // The narrow bridge from a program's private session bus to the
        // Secret Service already unlocked by the user's login session.
        [argument] if argument == keyring::BRIDGE_ARGUMENT => {
            if let Err(error) = keyring::serve() {
                eprintln!("SeedDesk keyring bridge failed: {error:#}");
                std::process::exit(1);
            }
            return;
        }
        // The standard notification server, activated independently on each
        // application's private session bus. Its shell-facing half remains in
        // the ordinary generation process below.
        [argument] if argument == notifications::SERVICE_ARGUMENT => {
            if notifications::serve().is_err() {
                eprintln!("notification_service_failed class=service");
                std::process::exit(1);
            }
            return;
        }
        // The standard inhibitor and end-session participant service used by
        // unsandboxed GTK applications on this one application's private bus.
        [argument] if argument == session_manager::ARGUMENT => {
            if let Err(error) = session_manager::serve() {
                eprintln!("SeedDesk session manager failed: {error:#}");
                std::process::exit(1);
            }
            return;
        }
        [argument] if argument == accessibility::ARGUMENT => {
            if accessibility::serve().is_err() {
                eprintln!("accessibility_discovery_failed class=service");
                std::process::exit(1);
            }
            return;
        }
        [] => {}
        _ => {
            eprintln!(
                "SeedDesk desktop generation accepts only --seeddesk-build-id, \
                 --seeddesk-manifest, {}, {}, {}, {}, {}, {}, or {}",
                appearance::PORTAL_ARGUMENT,
                appearance::SCREENSAVER_ARGUMENT,
                crate::file_manager::ARGUMENT,
                keyring::BRIDGE_ARGUMENT,
                notifications::SERVICE_ARGUMENT,
                session_manager::ARGUMENT,
                accessibility::ARGUMENT,
            );
            std::process::exit(2);
        }
    }
    if let Err(error) = serve() {
        eprintln!("SeedDesk desktop generation failed: {error:#}");
        std::process::exit(1);
    }
}

pub(super) use seeddesk_shell_paint::metrics::{measured, take_samples};

/// Desktop and composed outputs held between requests; broker keeps the same state minus private
/// states so requests and answers exchange only deltas (see [`DesktopChanges`]).
pub(super) struct HeldDesktop {
    view: DesktopState,
    composed: ComposedOutputs,
    rollback: Option<ProposalCheckpoint>,
}

impl HeldDesktop {
    pub(super) fn of(answer: DesktopState) -> Self {
        let composed = ComposedOutputs::of(&answer);
        Self {
            view: answer.for_generation(),
            composed,
            rollback: None,
        }
    }

    #[cfg(test)]
    pub(super) fn view(&self) -> &DesktopState {
        &self.view
    }
}

/// Checkpoint for rolling back unadopted answers, including declaration memos that would otherwise
/// suppress future actions. Cloning `PrivateState` costs only a refcount because all writes (nested
/// requests included) replace rather than mutate it.
pub(super) struct ProposalCheckpoint {
    private: PrivateState<GenerationState>,
    keyboard: Option<super::keyboard_policy::KeyboardDeclaration>,
    clipboard_history: Option<seeddesk_core::desktop_protocol::ClipboardHistoryPolicy>,
    engine_started: bool,
    text_input: super::text_input::PublicationCheckpoint,
    retained_scene: super::retained_scene::RetainedCheckpoint,
}
impl ProposalCheckpoint {
    fn begin(private: &PrivateState<GenerationState>) -> Self {
        // A new request settles the answer before it: the broker took it,
        // and the answers to held Polls it carried.
        settle_appearance_answers();
        Self {
            private: private.clone(),
            keyboard: super::keyboard_policy::declaration_checkpoint(),
            clipboard_history: super::clipboard_history::clipboard_history_checkpoint(),
            engine_started: super::input_method::engine_checkpoint(),
            text_input: super::text_input::publication_checkpoint(),
            retained_scene: super::retained_scene::session_checkpoint(),
        }
    }
    fn restore(self, view: &mut DesktopState) {
        view.generation_state = self.private;
        super::keyboard_policy::restore_declaration(self.keyboard);
        super::clipboard_history::restore_clipboard_history_checkpoint(self.clipboard_history);
        super::input_method::restore_engine_checkpoint(self.engine_started);
        super::text_input::restore_publication(self.text_input);
        super::retained_scene::restore_session_checkpoint(self.retained_scene);
        discard_appearance_answers();
    }
}

pub(super) struct HandedDesktop {
    public: ProtocolDesktopState,
    persistent: PrivateState<PersistentState>,
}

impl HandedDesktop {
    fn of(state: &DesktopState) -> Self {
        Self {
            public: state.public().clone(),
            persistent: state.persistent_state.clone(),
        }
    }

    /// Leaves the settings as they were handed over when the new ones would
    /// be refused: a start refuses settings its check rejects, and the broker
    /// an answer above its size limit. Answers with the single encoded settings
    /// value when changed settings are kept, so changed settings are encoded
    /// only once.
    fn keep_settings_that_fit(&self, state: &mut DesktopState) -> Option<serde_json::Value> {
        if state.persistent_state == self.persistent {
            return None;
        }
        if state.persistent_state.is_null() {
            return Some(state.persistent_state.encode());
        }
        if let Err(error) = state
            .persistent_state
            .admitted()
            .and_then(|()| validate_saved_settings(&persistent_state(state)))
        {
            eprintln!("desktop_settings_not_kept reason={error:#}");
            state.persistent_state = self.persistent.clone();
            return None;
        }
        let encoded = state.persistent_state.encode();
        let fits = serde_json::to_vec(&encoded).is_ok_and(|bytes| {
            bytes.len() <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
        });
        if !fits {
            eprintln!("desktop_settings_not_kept reason=above the size limit");
            state.persistent_state = self.persistent.clone();
            return None;
        }
        Some(encoded)
    }

    /// What the answer changed. The durable settings travel, encoded, only
    /// when the answer really holds different ones that pass validation and
    /// fit within the broker's size limit.
    fn answer(&self, state: &mut DesktopState, composed: &ComposedOutputs) -> DesktopChanges {
        let persistent_state = self.keep_settings_that_fit(state);
        let mut changes = DesktopChanges::answer(&self.public, state.public(), composed);
        changes.persistent_state = persistent_state;
        changes
    }
}

/// Applies request changes to the held desktop for comparison. If no desktop was held, the broker
/// is out of sync; returning an error exits the loop so the broker spawns a replacement generation
/// with a full restore.
fn handed_desktop(
    held: &mut Option<HeldDesktop>,
    mut changes: DesktopChanges,
    pointer: Option<Point>,
    input: bool,
) -> Result<(
    DesktopState,
    HandedDesktop,
    ComposedOutputs,
    ProposalCheckpoint,
)> {
    let Some(HeldDesktop {
        mut view, composed, ..
    }) = held.take()
    else {
        bail!("the broker changed a desktop this generation was never handed");
    };
    view.apply_event_facts(pointer, input);
    // Durable settings the broker changed arrive as JSON and are decoded
    // here, once; validation refuses a value that could not be.
    let persistent = changes.persistent_state.take();
    view.apply_broker_changes(changes)?;
    if let Some(persistent) = persistent {
        view.persistent_state = PrivateState::received(persistent);
    }
    let rollback = ProposalCheckpoint::begin(&view.generation_state);
    let compared = HandedDesktop::of(&view);
    Ok((view, compared, composed, rollback))
}

pub(super) enum Completed {
    /// An export, answered with the private state this generation holds and
    /// without any desktop work.
    Exported(serde_json::Value),
    /// A healthy worker retains its state while an admitted operation finishes.
    ExportRefused(String),
    /// A one-way rejection is settled before the following request.
    Discarded,
    Request(Box<CompletedRequest>),
}

pub(super) struct CompletedRequest {
    pub(super) request: BrokerRequest,
    pub(super) answering: Option<(HandedDesktop, ComposedOutputs, ProposalCheckpoint)>,
}

/// Broker's shared sequence number for physical presses (mouse, key, touch, pen tip/button, or
/// mouse-keys keypad press) used by `consent_settle`. Remote-session presses are unnumbered.
pub(super) fn numbered_press(event: &DesktopEvent) -> Option<u64> {
    match event {
        DesktopEvent::PointerButton {
            origin: PointerButtonOrigin::Native,
            state: DesktopPointerButtonState::Pressed,
            press_sequence,
            ..
        } => Some(*press_sequence),
        DesktopEvent::PointerButton {
            origin: PointerButtonOrigin::MouseKeys { key_press },
            state: DesktopPointerButtonState::Pressed,
            ..
        } => *key_press,
        DesktopEvent::InputRouting {
            input: InputRoutingEvent::Touch { input },
        } if matches!(input.change, ShellTouchChange::Down { .. }) => input.press_sequence,
        DesktopEvent::InputRouting {
            input: InputRoutingEvent::Tablet { input, .. },
        } if matches!(
            input.change,
            DesktopTabletChange::Tip { down: true }
                | DesktopTabletChange::Button {
                    state: DesktopPointerButtonState::Pressed,
                    ..
                }
        ) =>
        {
            input.press_sequence
        }
        _ => None,
    }
}

pub(super) fn complete_request(
    held: &mut Option<HeldDesktop>,
    request: WireRequest,
) -> Result<Completed> {
    let (request, answering) = match request {
        WireRequest::Hello {
            api_version,
            session_home,
            session_user,
            seeddesk_checkout,
        } => (
            BrokerRequest::Hello {
                api_version,
                session_home,
                session_user,
                seeddesk_checkout,
            },
            None,
        ),
        WireRequest::BindContract { .. } | WireRequest::RuntimeExports { .. } => {
            bail!("contract binding bypassed the transport handshake")
        }
        WireRequest::Restore {
            state,
            repository_catalog,
        } => (
            BrokerRequest::Restore {
                state: state.into(),
                repository_catalog,
            },
            None,
        ),
        WireRequest::DiscardAnswer => {
            let held = held.as_mut().context("discard without a held desktop")?;
            held.rollback
                .take()
                .context("discard without an unsettled desktop answer")?
                .restore(&mut held.view);
            invalidate_validation_cache();
            invalidate_migration_cache();
            invalidate_scene_refresh_cache();
            return Ok(Completed::Discarded);
        }
        WireRequest::Export => {
            // Export implicitly accepts the last proposal, just like another
            // ordinary request. A preceding discard has already restored it.
            if let Some(held) = held.as_mut() {
                held.rollback = None;
            }
            settle_appearance_answers();
            let Some(held) = held
                .as_ref()
                .filter(|held| !held.view.generation_state.is_null())
            else {
                return Ok(Completed::Exported(serde_json::Value::Null));
            };
            let recall = match media::snapshot() {
                Ok(recall) => recall,
                Err(error) => return Ok(Completed::ExportRefused(error.to_string())),
            };
            let mut private = owned_generation_state(&held.view);
            private.media_recall = recall;
            let hand_off = appearance_hand_off(&held.view);
            private.held_appearance_polls = hand_off.requests;
            private.answered_appearance_polls = hand_off.answered;
            private.finished_appearance_jobs = hand_off.finished;
            private.held_appearance_polls_holder = Some(hand_off.holder);
            return Ok(Completed::Exported(encode_private(&private)));
        }
        WireRequest::Key {
            key,
            source,
            press_sequence,
            previous,
            changes,
        } => {
            source.validate()?;
            let numbered = (key.state == ShortcutKeyState::Pressed
                && !key.remote
                && matches!(source, KeyInputSource::Physical))
            .then_some(press_sequence)
            .flatten();
            request_began(previous.at_press, numbered);
            let (state, compared, composed, rollback) = handed_desktop(held, changes, None, true)?;
            (
                BrokerRequest::Key { state, key, source },
                Some((compared, composed, rollback)),
            )
        }
        WireRequest::Event {
            event,
            previous,
            changes,
        } => {
            request_began(previous.at_press, numbered_press(&event));
            let (state, compared, composed, rollback) =
                handed_desktop(held, changes, event_pointer(&event), is_input_event(&event))?;
            (
                BrokerRequest::Event { state, event },
                Some((compared, composed, rollback)),
            )
        }
        WireRequest::Motion {
            x,
            y,
            previous,
            changes,
        } => {
            request_began(previous.at_press, None);
            let position = Point { x, y };
            let (state, compared, composed, rollback) =
                handed_desktop(held, changes, Some(position), true)?;
            (
                BrokerRequest::Event {
                    state,
                    event: DesktopEvent::PointerMotion { position },
                },
                Some((compared, composed, rollback)),
            )
        }
    };
    Ok(Completed::Request(Box::new(CompletedRequest {
        request,
        answering,
    })))
}

pub(super) fn wire_response(
    held: &mut Option<HeldDesktop>,
    response: DesktopResponse,
    answering: Option<(HandedDesktop, ComposedOutputs, ProposalCheckpoint)>,
    samples: Vec<GenerationSample>,
) -> Result<WireResponse> {
    #[cfg(feature = "fault-injection")]
    let response = {
        let mut response = response;
        crate::gpu_scene_fixture::apply(&mut response)?;
        response
    };
    Ok(match (response, answering) {
        (DesktopResponse::Hello { manifest }, _) => WireResponse::Hello { manifest },
        (DesktopResponse::Restored { state }, _) => {
            let mut restored = state.clone();
            let keyboard = restored_keyboard(&restored);
            let clipboard_history = restored_clipboard_history(&restored);
            let _ = settle_shell_text_input(&restored);
            let text_input = shell_text_input_context();
            settle_magnification(&mut restored);
            // The generation's own state stays here; the broker asks for it
            // by name when a successor needs it. The durable settings travel,
            // as a restore hands over the whole desktop.
            let mut state = state.public().clone();
            state.persistent_state = restored.persistent_state.encode();
            state.appearance.zoom_anchor = restored.appearance.zoom_anchor;
            state.appearance.observe_target_geometry = restored.appearance.observe_target_geometry;
            state.appearance.unmagnified = restored.appearance.unmagnified.clone();
            *held = Some(HeldDesktop::of(restored));
            WireResponse::Restored {
                keyboard,
                clipboard_history,
                state,
                text_input,
                theme: Some(theme_tag()),
            }
        }
        (
            DesktopResponse::Key {
                mut state,
                action,
                consumed,
                ..
            },
            Some((compared, composed, rollback)),
        ) => {
            let changes = compared.answer(&mut state, &composed);
            let mut proposed = HeldDesktop::of(state);
            proposed.rollback = Some(rollback);
            *held = Some(proposed);
            WireResponse::Key {
                changes,
                action: super::runtime_exports::refresh_if_needed(action),
                consumed,
                samples,
                theme: None,
            }
        }
        (
            DesktopResponse::Updated {
                mut state, action, ..
            },
            Some((compared, composed, rollback)),
        ) => {
            let changes = compared.answer(&mut state, &composed);
            let mut proposed = HeldDesktop::of(state);
            proposed.rollback = Some(rollback);
            *held = Some(proposed);
            WireResponse::Updated {
                changes,
                action: super::runtime_exports::refresh_if_needed(action),
                samples,
                theme: None,
            }
        }
        (DesktopResponse::Rejected { reason }, _) => WireResponse::Rejected { reason },
        (DesktopResponse::Key { .. } | DesktopResponse::Updated { .. }, None) => {
            bail!("the desktop answered a request that handed it no desktop")
        }
    })
}

/// Attaches the active theme tag to `Key`/`Updated` answers carrying samples, keeping per-event
/// answers small while updating the broker's theme record within 1s.
pub(super) fn with_theme(response: &mut WireResponse) {
    if let WireResponse::Key { theme, .. } | WireResponse::Updated { theme, .. } = response {
        *theme = Some(theme_tag());
    }
}

/// Batches per-request timings until the 1s clock event so pointer-motion answers that changed
/// nothing avoid hundreds of extra bytes.
pub(super) fn samples_due(request: &BrokerRequest) -> bool {
    matches!(
        request,
        BrokerRequest::Event {
            event: DesktopEvent::Clock { .. },
            ..
        }
    )
}

/// Dup stdout's fd instead of using io::stdout() to avoid LineWriter's quadratic newline scanning
/// on large partial writes.
fn protocol_output() -> Result<fs::File> {
    Ok(fs::File::from(
        io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .context("duplicate the desktop protocol response pipe")?,
    ))
}

/// Own the only protocol read-ahead allocation. Consumed bytes are wiped
/// immediately; unread bytes belong to the following request until consumed.
pub(super) struct PrivateProtocolInput<R, B: AsRef<[u8]> + AsMut<[u8]> = [u8; 8192]> {
    source: R,
    buffer: B,
    start: usize,
    end: usize,
}

impl<R> PrivateProtocolInput<R> {
    pub(super) fn new(source: R) -> Self {
        Self {
            source,
            buffer: [0; 8192],
            start: 0,
            end: 0,
        }
    }
}

impl<R, B: AsRef<[u8]> + AsMut<[u8]>> PrivateProtocolInput<R, B> {
    pub(super) fn has_buffered_bytes(&self) -> bool {
        self.start < self.end
    }
}

impl<R: std::os::fd::AsRawFd, B: AsRef<[u8]> + AsMut<[u8]>> PrivateProtocolInput<R, B> {
    pub(super) fn has_waiting_request(&self) -> bool {
        if self.has_buffered_bytes() {
            return true;
        }
        let mut poll_fd = libc::pollfd {
            fd: self.source.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 0) };
        ready > 0 && (poll_fd.revents & libc::POLLIN) != 0
    }
}

impl<R: Read, B: AsRef<[u8]> + AsMut<[u8]>> Read for PrivateProtocolInput<R, B> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let available = self.fill_buf()?;
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl<R: Read, B: AsRef<[u8]> + AsMut<[u8]>> BufRead for PrivateProtocolInput<R, B> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
            loop {
                match self.source.read(self.buffer.as_mut()) {
                    Ok(count) => {
                        self.end = count;
                        break;
                    }
                    Err(error) => {
                        // Wipe buffer on read error too, since a failing reader may have written
                        // into it.
                        seeddesk_core::authentication::zero_bytes(self.buffer.as_mut());
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
            }
        }
        Ok(&self.buffer.as_ref()[self.start..self.end])
    }

    fn consume(&mut self, count: usize) {
        let next = self.start + count.min(self.end - self.start);
        seeddesk_core::authentication::zero_bytes(&mut self.buffer.as_mut()[self.start..next]);
        self.start = next;
    }
}

impl<R, B: AsRef<[u8]> + AsMut<[u8]>> Drop for PrivateProtocolInput<R, B> {
    fn drop(&mut self) {
        seeddesk_core::authentication::zero_bytes(self.buffer.as_mut());
    }
}

#[cfg(test)]
#[path = "private_protocol_input_tests.rs"]
mod private_protocol_input_tests;

/// Read into owned wiping bytes without leaving earlier private prefixes in
/// allocations freed by growth. The input's consumed read-ahead is wiped too.
pub(super) fn read_private_protocol_line(
    input: &mut impl BufRead,
) -> Result<seeddesk_core::authentication::PrivateBytes> {
    let mut line = seeddesk_core::authentication::PrivateBytes(Vec::new());
    while line.len() <= MAX_PROTOCOL_MESSAGE_BYTES {
        let available = input.fill_buf().context("read broker request")?;
        if available.is_empty() {
            break;
        }
        let count = available
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(available.len(), |at| at + 1)
            .min(MAX_PROTOCOL_MESSAGE_BYTES + 1 - line.len());
        let ended = available[count - 1] == b'\n';
        line.write_all(&available[..count])
            .context("retain broker request")?;
        input.consume(count);
        if ended {
            break;
        }
    }
    Ok(line)
}

/// Only a successfully bound peer may initialize live session services.
/// Hello remains decodable by old brokers and has no live-session effects.
#[derive(Default)]
struct DesktopHandshake {
    identity: Option<(String, String, Option<Vec<u8>>)>,
    bound: bool,
    initialized: bool,
    failed: bool,
}

impl DesktopHandshake {
    fn admit(&mut self, request: &WireRequest) -> Option<WireResponse> {
        self.admit_with(request, initialize_bound_session)
    }

    fn admit_with(
        &mut self,
        request: &WireRequest,
        initialize: impl FnOnce(&str, &str, Option<&[u8]>) -> Result<(), String>,
    ) -> Option<WireResponse> {
        if self.failed {
            return Some(WireResponse::Rejected {
                reason: DESKTOP_PROTOCOL_RESTART_REQUIRED.to_owned(),
            });
        }
        let response = self.admit_inner(request, initialize);
        self.failed |= matches!(response, Some(WireResponse::Rejected { .. }));
        response
    }

    fn admit_inner(
        &mut self,
        request: &WireRequest,
        initialize: impl FnOnce(&str, &str, Option<&[u8]>) -> Result<(), String>,
    ) -> Option<WireResponse> {
        let rejected = || WireResponse::Rejected {
            reason: DESKTOP_PROTOCOL_RESTART_REQUIRED.to_owned(),
        };
        match request {
            WireRequest::Hello {
                api_version,
                session_home,
                session_user,
                seeddesk_checkout,
            } => {
                if self.identity.is_some()
                    || *api_version != DESKTOP_API_VERSION
                    || !Path::new(session_home).is_absolute()
                    || session_user.is_empty()
                {
                    return Some(rejected());
                }
                self.identity = Some((
                    session_home.clone(),
                    session_user.clone(),
                    seeddesk_checkout.clone(),
                ));
                None
            }
            WireRequest::BindContract { key } => {
                if self.identity.is_none()
                    || self.bound
                    || *key != seeddesk_desktop_contract::current()
                {
                    return Some(rejected());
                }
                self.bound = true;
                Some(WireResponse::ContractBound)
            }
            WireRequest::Restore { state, .. }
                if self.bound && state.schema == DESKTOP_STATE_SCHEMA =>
            {
                if !self.initialized {
                    let (home, user, checkout) = self
                        .identity
                        .as_ref()
                        .expect("bound handshake has a session");
                    if let Err(reason) = initialize(home, user, checkout.as_deref()) {
                        return Some(WireResponse::Rejected { reason });
                    }
                    self.initialized = true;
                }
                None
            }
            WireRequest::Restore { .. } => Some(rejected()),
            _ if !self.initialized => Some(rejected()),
            _ => None,
        }
    }
}

fn initialize_bound_session(home: &str, user: &str, checkout: Option<&[u8]>) -> Result<(), String> {
    verify_shell_font().map_err(|error| format!("Desktop fonts could not be loaded: {error}"))?;
    prepare_password_fields()
        .map_err(|error| format!("The password fields could not be prepared: {error}"))?;
    warnings::on_publication(ring_doorbell);
    crate::sound::on_capture_change(ring_doorbell);
    warnings::start();
    crate::removable_media::start();
    adopt_session_home(home).map_err(|error| {
        format!("Application session services could not be prepared: {error:#}")
    })?;
    crate::low_space::start(Path::new(home));
    crate::printing_attention::start(user);
    adopt_session_user(user);
    adopt_seeddesk_checkout(checkout);
    if APPEARANCE_RECOVERY.with(Cell::get) {
        recover_appearance()?;
    }
    initialize_appearance()
        .map_err(|error| format!("Appearance preferences could not be loaded: {error}"))
}

pub(super) fn serve() -> Result<()> {
    // Every request is answered at one instant of the harness's clock, as a
    // fast machine would answer it; production reads the machine's clock.
    seeddesk_core::clock::pin_readings();
    crate::notifications::prepare_acceptance()?;
    adopt_doorbell();
    let _authentication_agent = crate::polkit::Lifetime;
    let _notification_host = crate::notifications::Lifetime;
    let _camera = crate::camera::Lifetime;
    let _wallpaper_workers = portal_wallpaper::WallpaperLifetime;
    let _transfer_mediations = TransferMediationLifetime;
    let _notification_sources = portal_notification_service::Lifetime;
    let _dynamic_launcher_sources = dynamic_launcher_service::Lifetime;
    let input = fs::File::from(
        io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .context("duplicate the desktop protocol request pipe")?,
    );
    let mut input = PrivateProtocolInput::new(input);
    let mut output = protocol_output()?;
    let policy = desktop_policy();
    validate_policy(&policy)?;
    validate_application_registry(&generation_manifest(policy.clone()).applications)?;
    eprintln!(
        "desktop_generation_ready build_id={} api_version={DESKTOP_API_VERSION}",
        build_id()
    );
    let mut stalls: Option<crate::stalls::Monitor> = None;
    let mut held: Option<HeldDesktop> = None;
    let mut handshake = DesktopHandshake::default();
    let mut reader_description = ReaderDescriptionCoalescer::default();
    let watch = stall_watch::Watch::start(stall_watch::Site::DesktopGeneration);

    loop {
        let mut line = read_private_protocol_line(&mut input)?;
        let bytes = line.len();
        if bytes == 0 {
            return Ok(());
        }
        if bytes > MAX_PROTOCOL_MESSAGE_BYTES || !line.ends_with(b"\n") {
            bail!("broker protocol request exceeded the exact message boundary");
        }
        let decoded = serde_json::from_slice(&line);
        seeddesk_core::authentication::zero_bytes(&mut line);
        line.clear();
        let decoded: WireRequest = decoded.context("decode broker request")?;
        seeddesk_core::clock::refresh_pinned_reading();
        if let Some(response) = handshake.admit(&decoded) {
            write_response(&mut output, &response)?;
            continue;
        }
        if let WireRequest::RuntimeExports { launcher } = &decoded {
            let response = match super::runtime_exports::declare(launcher) {
                Ok((publication, exports)) => WireResponse::RuntimeExports {
                    publication,
                    exports,
                },
                Err(error) => WireResponse::Rejected {
                    reason: format!("Session services could not be prepared: {error:#}"),
                },
            };
            write_response(&mut output, &response)?;
            continue;
        }
        let (request, answering) = match complete_request(&mut held, decoded)? {
            Completed::Discarded => {
                reader_description.note_discarded();
                if let Some(held) = held.as_ref() {
                    reader_description.work_while_idle(&held.view, || input.has_waiting_request());
                }
                continue;
            }
            Completed::Exported(generation_state) => {
                write_response(&mut output, &WireResponse::Exported { generation_state })?;
                continue;
            }
            Completed::ExportRefused(reason) => {
                write_response(&mut output, &WireResponse::Rejected { reason })?;
                continue;
            }
            Completed::Request(completed) => (completed.request, completed.answering),
        };
        // Keep this guard through response encoding and the pipe flush: the
        // shell has not produced its update until the broker can receive it.
        if handshake.initialized {
            stalls.get_or_insert_with(crate::stalls::Monitor::new);
        }
        let stall = stalls
            .as_ref()
            .and_then(|monitor| monitor.request(&request));
        let label = request_label(&request);
        let private = crate::stalls::private_request(&request);
        let samples_due = samples_due(&request);
        let reader_input = is_reader_input(&request);
        let started = seeddesk_core::clock::measurement();
        // Nothing is timed while a password may be typed.
        let observed = watch
            .as_ref()
            .filter(|_| !private)
            .map(stall_watch::Watch::begin);
        let response = {
            let _step = stall_watch::step(stall_watch::Step::Answer);
            let _stage = stall
                .as_ref()
                .map(|frame| frame.stage(crate::stall_client::FrameStage::Prepare));
            let _measured = measured(SAMPLE_REQUEST);
            let mut response = answer_with_reader(request, &policy);
            ask_for_shown_sleep_modes(&mut response);
            response
        };
        let encoded = {
            let _step = stall_watch::step(stall_watch::Step::Encode);
            let _stage = stall
                .as_ref()
                .map(|frame| frame.stage(crate::stall_client::FrameStage::Encode));
            // The generation hands its own timings over once a second with the
            // clock event (`samples_due`), so timings accumulated in the last
            // second before an unlock or prompt dismissal would otherwise arrive
            // in the next ordinary interval. Drain and discard them here.
            let samples = if private {
                let _ = take_samples();
                Vec::new()
            } else if samples_due {
                take_samples()
            } else {
                Vec::new()
            };
            let mut response = wire_response(&mut held, response, answering, samples)?;
            if samples_due {
                with_theme(&mut response);
            }
            encode_answer(&response)?
        };
        {
            let _step = stall_watch::step(stall_watch::Step::Send);
            let _stage = stall
                .as_ref()
                .map(|frame| frame.stage(crate::stall_client::FrameStage::Send));
            output.write_all(&encoded)?;
            output.flush()?;
        }
        // The broker has the answer; its pages are zeroed and unmapped now
        // rather than at the end of the loop.
        drop(encoded);
        // The broker has its answer now; close the frame stall guard and
        // request timer before any screen-reader description runs.
        drop(stall);
        drop(observed);
        // Broker replaces a generation after 10s of silence; log requests nearing that on stderr
        // for the journal (stall reports travel separately).
        let took = seeddesk_core::clock::measured_since(started);
        if took >= SLOW_REQUEST {
            eprintln!(
                "broker_request_slow request={label} millis={}",
                took.as_millis()
            );
        }
        // A screen reader hears what changed once the broker has its answer.
        // The description is collected in the gaps between requests and steps
        // aside after any probe for one that arrives, so no request waits on it.
        reader_description.note_answer(reader_input);
        if let Some(held) = held.as_ref() {
            reader_description.work_while_idle(&held.view, || input.has_waiting_request());
        }
    }
}

fn write_response(output: &mut fs::File, response: &WireResponse) -> Result<()> {
    let encoded = encode_answer(response)?;
    output.write_all(&encoded)?;
    output.flush()?;
    Ok(())
}

/// Encode every response into a fresh NoDumpBytes (never heap or reused) so typed passwords never
/// land in core dumps.
fn encode_answer(response: &WireResponse) -> Result<NoDumpBytes> {
    let mut encoded = NoDumpBytes::new().context("map a page for a desktop response")?;
    serde_json::to_writer(&mut encoded, response).context("encode desktop response")?;
    encoded.write_all(b"\n")?;
    if encoded.len() > MAX_PROTOCOL_MESSAGE_BYTES {
        bail!("desktop response exceeded the exact message boundary");
    }
    Ok(encoded)
}

const SLOW_REQUEST: std::time::Duration = std::time::Duration::from_secs(1);

/// The kind of a broker request, for a log line: the variant and, for an
/// event, the event's own name. Never its contents.
fn request_label(request: &BrokerRequest) -> String {
    match request {
        BrokerRequest::Hello { .. } => "hello".to_owned(),
        BrokerRequest::Restore { .. } => "restore".to_owned(),
        BrokerRequest::Key { .. } => "key".to_owned(),
        BrokerRequest::Event { event, .. } => format!("event:{}", event.kind()),
    }
}

/// Compacts compositions against `held` (full resend on mismatch): identical lists send only an ID,
/// partial edits send a splice (25k runs/~1MB dropped a 4K 144Hz Start menu to 1/3 refresh on the
/// broker's display thread), and held rasters (e.g. 30MB wallpapers shifting index on lockscreen
/// typing) send content IDs.
fn settle_state_in_place(state: &mut DesktopState, held: HeldComposition) {
    settle_direct_input(state);
    // Clock may defer the scene, but color policy responds to its new civil
    // reading in this answer. Inventory/restore use this same cached policy.
    settle_color_policy(state);
    let output_colors = color_output_declarations(state);
    if state.appearance.output_colors != output_colors {
        state.appearance.output_colors = output_colors;
    }
    settle_keyboard_capture(state);
    desktop_mutation_wake(state);
    recording_workers_wake(state);
    printing_attention_wake(state);
    portal_wallpaper::wake(state);
    opening_services::schedule_resources(state);
    // Restore is the first state of a generation, and keys and events can
    // change its lock curtain. Announce the final state on every response,
    // without waiting for another ordinary event to carry the change.
    crate::removable_media::session_unlocked(!generation_state(state).locked());
    if !COMPOSITION_PUBLICATION_DEFERRED.with(Cell::get) {
        state.mutate_composition_outputs(|protocol| settle_compositions_in_place(protocol, held));
    }
}

/// Compact only after the enclosing answer's finalizers have finished. An
/// internal synthetic press/release is not a broker publication and must not
/// change the remembered base against which that enclosing answer is sent.
fn settle_compositions_in_place(state: &mut ProtocolDesktopState, held: HeldComposition) {
    REMEMBERED_COMPOSITIONS.with(|remembered| {
        let remembered = &mut *remembered.borrow_mut();
        let scene_splices = settle_composition(
            &mut state.scene,
            &mut state.scene_rasters,
            state.scene_id,
            held.scene,
            &mut remembered.scene,
        );
        state.scene_splice = scene_splices.solids;
        state.scene_raster_splice = scene_splices.rasters;
        let background_splices = settle_composition(
            &mut state.background,
            &mut state.background_rasters,
            state.background_id,
            held.background,
            &mut remembered.background,
        );
        state.background_splice = background_splices.solids;
        state.background_raster_splice = background_splices.rasters;
        let capture_scene_splices = settle_composition(
            &mut state.capture_scene,
            &mut state.capture_scene_rasters,
            state.capture_scene_id,
            held.capture_scene,
            &mut remembered.capture_scene,
        );
        state.capture_scene_splice = capture_scene_splices.solids;
        state.capture_scene_raster_splice = capture_scene_splices.rasters;
    });
}

#[derive(Default)]
pub(super) struct RememberedCompositions {
    pub(super) scene: Option<RememberedComposition>,
    pub(super) background: Option<RememberedComposition>,
    pub(super) capture_scene: Option<RememberedComposition>,
}

pub(super) struct RememberedComposition {
    pub(super) identity: u64,
    pub(super) solids: Vec<SolidSceneElement>,
    pub(super) rasters: Vec<RasterSceneElement>,
}

#[derive(Default)]
pub(super) struct CompositionSplices {
    pub(super) solids: Option<CompositionSplice>,
    pub(super) rasters: Option<CompositionSplice>,
}

thread_local! {
    pub(super) static REMEMBERED_COMPOSITIONS: RefCell<RememberedCompositions> =
        RefCell::new(RememberedCompositions::default());
    static COMPOSITION_PUBLICATION_DEFERRED: Cell<bool> = const { Cell::new(false) };
}

/// Defers composition compaction across nested requests and finalizers without cloning so only the
/// outer answer publishes against the broker's three names; unwinding restores scope without
/// publishing.
pub(super) struct CompositionPublication {
    held: Option<HeldComposition>,
    previous: bool,
}

impl CompositionPublication {
    pub(super) fn defer(request: &BrokerRequest) -> Self {
        let held = match request {
            BrokerRequest::Hello { .. } => None,
            BrokerRequest::Restore { state, .. }
            | BrokerRequest::Key { state, .. }
            | BrokerRequest::Event { state, .. } => Some(HeldComposition::of(state)),
        };
        Self {
            held,
            previous: COMPOSITION_PUBLICATION_DEFERRED.with(|held| held.replace(true)),
        }
    }

    pub(super) fn finish(self, mut response: DesktopResponse) -> DesktopResponse {
        let held = self.held;
        let outer = !self.previous;
        drop(self);
        if let Some(held) = held.filter(|_| outer) {
            match &mut response {
                DesktopResponse::Restored { state }
                | DesktopResponse::Key { state, .. }
                | DesktopResponse::Updated { state, .. } => {
                    state.mutate_composition_outputs(|protocol| {
                        settle_compositions_in_place(protocol, held);
                    });
                }
                DesktopResponse::Hello { .. } | DesktopResponse::Rejected { .. } => {}
            }
        }
        response
    }
}

impl Drop for CompositionPublication {
    fn drop(&mut self) {
        COMPOSITION_PUBLICATION_DEFERRED.with(|held| held.set(self.previous));
    }
}

/// Mutates `composed` in place: empties it if `identity` matches `held_identity`, slices to the
/// changed stretch if remembered matches `held_identity`, or leaves it whole.
pub(super) fn settle_composition(
    composed: &mut Vec<SolidSceneElement>,
    composed_rasters: &mut Vec<RasterSceneElement>,
    identity: u64,
    held_identity: u64,
    remembered: &mut Option<RememberedComposition>,
) -> CompositionSplices {
    let elements = std::mem::take(composed);
    let rasters = std::mem::take(composed_rasters);
    // Taken before the composition is remembered under its own name, because
    // what a splice is measured against is what the *broker* holds, which is
    // the composition this generation answered the previous request with.
    let previous = remembered
        .take()
        .filter(|remembered| remembered.identity == held_identity);
    if identity == held_identity {
        if elements.is_empty() && rasters.is_empty() && previous.is_some() {
            *remembered = previous;
        } else {
            *remembered = Some(RememberedComposition {
                identity,
                solids: elements,
                rasters,
            });
        }
        return CompositionSplices::default();
    }
    let splices = if let Some(held) = previous {
        let splices = CompositionSplices {
            solids: settle_composition_list(composed, &held.solids, &elements),
            rasters: settle_composition_list(composed_rasters, &held.rasters, &rasters),
        };
        name_held_images(composed_rasters, &held.rasters);
        splices
    } else {
        composed.clone_from(&elements);
        composed_rasters.clone_from(&rasters);
        CompositionSplices::default()
    };
    *remembered = Some(RememberedComposition {
        identity,
        solids: elements,
        rasters,
    });
    splices
}

/// Whether the generation currently remembers the exact full compositions the
/// broker holds for `held`, so skipping recomposition on an unchanged request
/// preserves future splice bases.
pub(super) fn remembered_compositions_match(held: HeldComposition) -> bool {
    REMEMBERED_COMPOSITIONS.with(|remembered| {
        let remembered = remembered.borrow();
        remembered
            .scene
            .as_ref()
            .is_some_and(|remembered| remembered.identity == held.scene)
            && remembered
                .capture_scene
                .as_ref()
                .is_some_and(|remembered| remembered.identity == held.capture_scene)
            && remembered
                .background
                .as_ref()
                .is_some_and(|remembered| remembered.identity == held.background)
    })
}

/// Replaces pixels in `carried` with content IDs for images in `held`. Safe across turns because
/// any previously named image in `held` was resolved back to pixels by the broker.
fn name_held_images(carried: &mut [RasterSceneElement], held: &[RasterSceneElement]) {
    if carried.is_empty() || held.is_empty() {
        return;
    }
    for element in carried.iter_mut() {
        if held
            .iter()
            .any(|holding| holding.image.id == element.image.id)
        {
            element.image = Arc::new(RasterImage::held(
                element.image.id.clone(),
                element.image.width,
                element.image.height,
            ));
        }
    }
}

pub(super) fn settle_composition_list<T: Clone + PartialEq>(
    carried: &mut Vec<T>,
    held: &[T],
    composed: &[T],
) -> Option<CompositionSplice> {
    let (prefix, suffix) = shared_composition_ends(held, composed);
    carried.extend_from_slice(&composed[prefix..composed.len() - suffix]);
    Some(CompositionSplice {
        kept_prefix: u32::try_from(prefix).expect("a composition is bounded well below 4G"),
        kept_suffix: u32::try_from(suffix).expect("a composition is bounded well below 4G"),
    })
}

#[derive(Clone, Copy)]
pub(super) struct HeldComposition {
    pub(super) scene: u64,
    pub(super) background: u64,
    pub(super) capture_scene: u64,
}

impl HeldComposition {
    pub(super) fn of(state: &DesktopState) -> Self {
        Self {
            scene: state.scene_id,
            background: state.background_id,
            capture_scene: state.capture_scene_id,
        }
    }
}

fn poll_fingerprint_invitation(state: &mut DesktopState) {
    if persistent_state(state).fingerprint_invitation_done {
        return;
    }
    crate::fingerprint_reader::request();
    match crate::fingerprint_reader::take() {
        Some(crate::fingerprint_reader::Reading::NoReader) | None => {}
        Some(reading) => settle_fingerprint_reading(state, reading),
    }
}

/// Offers fingerprint unlock once ever when fprintd first reports a reader; a "no reader" reply
/// ends the invitation so later-attached readers use Settings → Fingerprints instead.
pub(super) fn settle_fingerprint_reading(
    state: &mut DesktopState,
    reading: crate::fingerprint_reader::Reading,
) {
    use crate::fingerprint_reader::Reading;
    match reading {
        // Nothing final: fprintd may answer at the next desktop start.
        Reading::NoReader => return,
        Reading::NothingEnrolled => {
            if !report_fingerprint_invitation(state) {
                return;
            }
        }
        Reading::Enrolled | Reading::NoDevice => {}
    }
    update_persistent_state(state, |persistent| {
        persistent.fingerprint_invitation_done = true;
    });
}

fn poll_printing_attention(state: &mut DesktopState) -> (bool, DesktopAction) {
    let mut changed = false;
    let mut replies = Vec::new();
    let now = keyboard_now();
    let reading = crate::printing_attention::poll(now, &generation_state(state).printing_attention);
    if let Some(reading) = reading {
        let mut events = Vec::new();
        update_generation_state(state, |generation| {
            events = generation.printing_attention.accept(reading);
        });
        changed = !events.is_empty();
        for event in events {
            match event {
                crate::printing_attention::Event::Registration {
                    request,
                    registered,
                } => {
                    replies.push(DesktopAction::AnswerDesktopServiceRequest {
                        request,
                        body: crate::printing_attention::registration_reply(registered),
                    });
                }
                crate::printing_attention::Event::Attention(attention) => {
                    let language = locale_preferences().language;
                    let name = crate::printing_attention::display_name(
                        &attention.name,
                        attention.identity.id,
                        language,
                    );
                    let status =
                        crate::printing_attention::attention_status(attention.state, language);
                    report_print_job_attention(
                        state,
                        &attention.identity.destination,
                        attention.identity.id,
                        &name,
                        &status,
                    );
                }
                crate::printing_attention::Event::ProviderUnavailable { identity, .. } => {
                    let generation = generation_state(state);
                    let language = locale_preferences().language;
                    let name = crate::printing_attention::display_name(
                        generation.printing_attention.known_name(&identity),
                        identity.id,
                        language,
                    );
                    let status = crate::printing_attention::unavailable_status(language);
                    report_print_job_attention(
                        state,
                        &identity.destination,
                        identity.id,
                        &name,
                        &status,
                    );
                }
                crate::printing_attention::Event::ProviderRecovered { .. }
                | crate::printing_attention::Event::Retired { .. } => {}
            }
        }
    }
    (changed, desktop_actions(replies))
}

fn printing_attention_wake(state: &mut DesktopState) {
    if let Some(wait) = crate::printing_attention::wake_after(
        keyboard_now(),
        &generation_state(state).printing_attention,
    ) {
        let micros = u64::try_from(wait.as_micros()).unwrap_or(u64::MAX);
        request_wake(state, micros.max(MIN_DESKTOP_WAKE_MICROS));
    }
}

fn poll_low_space(state: &mut DesktopState) {
    let mut warnings = generation_state(state).low_space.clone();
    let events = crate::low_space::poll(keyboard_now(), &mut warnings);
    if warnings != generation_state(state).low_space {
        update_generation_state(state, |generation| generation.low_space = warnings);
    }
    for event in events {
        match event {
            crate::low_space::Event::Warning {
                scope,
                capacity,
                severity,
            } => {
                let scope = match scope {
                    crate::low_space::Scope::Home => LowSpaceNoticeScope::Home,
                    crate::low_space::Scope::State => LowSpaceNoticeScope::State,
                };
                report_low_space(
                    state,
                    scope,
                    &capacity.directory,
                    capacity.device,
                    capacity.available,
                    capacity.total,
                    severity == crate::low_space::Severity::Critical,
                );
            }
            crate::low_space::Event::Unavailable { scope } => {
                let (summary, body) =
                    crate::low_space::unavailable_notice(scope, locale_preferences().language);
                report_operational_notice(state, summary, body, None);
            }
        }
    }
}

pub(super) fn handle_request(request: BrokerRequest, policy: &DesktopPolicy) -> DesktopResponse {
    match request {
        BrokerRequest::Hello {
            api_version,
            session_home: _,
            session_user: _,
            seeddesk_checkout: _,
        } if api_version == DESKTOP_API_VERSION => DesktopResponse::Hello {
            manifest: generation_manifest(policy.clone()),
        },
        BrokerRequest::Hello { .. } => DesktopResponse::Rejected {
            reason: seeddesk_core::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED.to_owned(),
        },
        request => {
            let appearance_changed = poll_appearance();
            if appearance_changed {
                retry_background_failures();
                DESKTOP_COMPOSITION.with(|held| *held.borrow_mut() = None);
                GLYPHS.with(|held| held.borrow_mut().clear());
                TEXT_RASTERS.with(|held| held.borrow_mut().clear());
                TEXT_WIDTHS.with(|held| held.borrow_mut().clear());
            }
            let (mut state, request) = match request {
                BrokerRequest::Restore {
                    state,
                    repository_catalog,
                } => (state, StateRequest::Restore { repository_catalog }),
                BrokerRequest::Key { state, key, source } => {
                    (state, StateRequest::Key { key, source })
                }
                BrokerRequest::Event { state, event } => (state, StateRequest::Event { event }),
                BrokerRequest::Hello { .. } => unreachable!("hello was handled above"),
            };
            super::chrome_slots::begin_event(&mut state);
            let reply = process_state_request(&mut state, request, appearance_changed);
            // A desktop refused for a private state it could not take in has
            // no state to settle the theme's sounds against.
            if state.generation_state.admitted().is_ok()
                && state.persistent_state.admitted().is_ok()
            {
                settle_theme_audio(&state);
            }
            match reply {
                Ok(StateReply::Restored) => DesktopResponse::Restored { state },
                Ok(StateReply::Key { action, consumed }) => DesktopResponse::Key {
                    state,
                    action,
                    consumed,
                    samples: Vec::new(),
                },
                Ok(StateReply::Updated { action }) => DesktopResponse::Updated {
                    state,
                    action,
                    samples: Vec::new(),
                },
                Err(reason) => DesktopResponse::Rejected { reason },
            }
        }
    }
}

enum StateRequest {
    Restore {
        repository_catalog: Option<seeddesk_core::desktop_protocol::RepositoryCatalog>,
    },
    Key {
        key: KeyPress,
        source: KeyInputSource,
    },
    Event {
        event: DesktopEvent,
    },
}

enum StateReply {
    Restored,
    Key {
        action: DesktopAction,
        consumed: bool,
    },
    Updated {
        action: DesktopAction,
    },
}

/// Merge fields independently; missing members count as values too, so an
/// explicit deletion is a session edit and untouched file fields recover.
fn merge_saved_preferences(
    base: &serde_json::Value,
    mine: &serde_json::Value,
    file: &serde_json::Value,
) -> serde_json::Value {
    fn merge(
        base: Option<&serde_json::Value>,
        mine: Option<&serde_json::Value>,
        file: Option<&serde_json::Value>,
    ) -> Option<serde_json::Value> {
        if mine == base {
            return file.cloned();
        }
        if let (
            Some(serde_json::Value::Object(base)),
            Some(serde_json::Value::Object(mine)),
            Some(serde_json::Value::Object(file)),
        ) = (base, mine, file)
        {
            let keys: BTreeSet<_> = base.keys().chain(mine.keys()).chain(file.keys()).collect();
            let mut merged = serde_json::Map::new();
            for key in keys {
                if let Some(value) = merge(base.get(key), mine.get(key), file.get(key)) {
                    merged.insert(key.clone(), value);
                }
            }
            Some(serde_json::Value::Object(merged))
        } else {
            mine.cloned()
        }
    }
    merge(Some(base), Some(mine), Some(file)).unwrap_or(serde_json::Value::Null)
}

/// Validates both the on-disk JSON and the 3-way merged snapshot before adopting or re-encoding
/// either.
fn recovered_preferences(
    state: &DesktopState,
    file: &serde_json::Value,
) -> Result<PrivateState<PersistentState>> {
    let fits = |value: &serde_json::Value| -> Result<()> {
        anyhow::ensure!(
            serde_json::to_vec(value)?.len()
                <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES,
            "damaged saved settings exceed the persistent-state protocol bound"
        );
        Ok(())
    };
    fits(file)?;
    let mut checked = state.clone();
    checked.persistent_state = PrivateState::received(file.clone());
    checked
        .persistent_state
        .admitted()
        .context("damaged saved settings")?;
    validate_private_state_for_live_update(&checked)?;
    let base = generation_state(state)
        .preferences_recovery_base
        .clone()
        .unwrap_or_else(|| state.persistent_state.encode());
    let mine = encode_private(&*persistent_state(state));
    let merged = merge_saved_preferences(&base, &mine, file);
    fits(&merged)?;
    checked.persistent_state = PrivateState::received(merged);
    validate_private_state_for_live_update(&checked)?;
    Ok(checked.persistent_state)
}

struct ValidatedSnapshot {
    persistent_version: u64,
    persistent_is_null: bool,
    generation_policy_version: u64,
    generation_is_null: bool,
    held_desktop_frame: Option<HeldDesktopFrame>,
    service_sockets: Option<Vec<seeddesk_core::desktop_protocol::DesktopServiceSocketLease>>,
    captures: Option<Vec<seeddesk_core::desktop_protocol::DesktopCapture>>,
    windows: Option<Vec<DesktopWindow>>,
}

fn validation_cross_checks(state: &DesktopState) -> (bool, bool, bool) {
    if state.generation_state.is_null() {
        return (false, false, false);
    }
    let generation = generation_state(state);
    let checks_sockets = generation.camera.remote_claims().next().is_some();
    let checks_captures = generation.recording.is_some()
        || generation
            .portal_sessions
            .iter()
            .any(|session| session.running_captures().next().is_some());
    let checks_windows = generation.portal_print.is_some()
        || generation.portal_file_chooser.is_some()
        || !generation.portal_questions.is_empty();
    (checks_sockets, checks_captures, checks_windows)
}

impl ValidatedSnapshot {
    fn capture(state: &DesktopState) -> Self {
        let (checks_sockets, checks_captures, checks_windows) = validation_cross_checks(state);
        Self {
            persistent_version: state.persistent_state.version(),
            persistent_is_null: state.persistent_state.is_null(),
            generation_policy_version: state.generation_state.policy_version(),
            generation_is_null: state.generation_state.is_null(),
            held_desktop_frame: state.appearance.held_desktop_frame,
            service_sockets: checks_sockets.then(|| state.service_sockets.clone()),
            captures: checks_captures.then(|| state.captures.clone()),
            windows: checks_windows.then(|| state.windows.clone()),
        }
    }

    fn matches(&self, state: &DesktopState) -> bool {
        if self.persistent_version != state.persistent_state.version()
            || self.persistent_is_null != state.persistent_state.is_null()
            || self.generation_policy_version != state.generation_state.policy_version()
            || self.generation_is_null != state.generation_state.is_null()
            || self.held_desktop_frame != state.appearance.held_desktop_frame
        {
            return false;
        }
        if let Some(sockets) = self.service_sockets.as_ref() {
            if sockets != &state.service_sockets {
                return false;
            }
        }
        if let Some(captures) = self.captures.as_ref() {
            if captures != &state.captures {
                return false;
            }
        }
        if let Some(windows) = self.windows.as_ref() {
            if windows != &state.windows {
                return false;
            }
        }
        true
    }
}

thread_local! {
    static LAST_VALIDATED: RefCell<Option<ValidatedSnapshot>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static VALIDATION_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static VALIDATION_SKIPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CHECK_AFTER_REQUEST: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
pub(super) struct PostRequestValidationGuard(bool);

#[cfg(test)]
impl Drop for PostRequestValidationGuard {
    fn drop(&mut self) {
        CHECK_AFTER_REQUEST.with(|enabled| enabled.set(self.0));
    }
}

#[cfg(test)]
pub(super) fn suspend_post_request_validation() -> PostRequestValidationGuard {
    let previous = CHECK_AFTER_REQUEST.with(|enabled| enabled.replace(false));
    PostRequestValidationGuard(previous)
}

pub(super) fn invalidate_validation_cache() {
    LAST_VALIDATED.with(|last| *last.borrow_mut() = None);
}

fn record_validated_state(state: &DesktopState) {
    // The check is skipped while nothing outside changes, so a test is the
    // place that notices a request leaving a state the next reload refuses.
    #[cfg(test)]
    if CHECK_AFTER_REQUEST.with(std::cell::Cell::get) {
        if let Err(error) = validate_private_state_for_live_update(state) {
            panic!("this request leaves a state the desktop's own check refuses: {error:#}");
        }
    }
    if state.schema == DESKTOP_STATE_SCHEMA
        && state.persistent_state.admitted().is_ok()
        && state.generation_state.admitted().is_ok()
    {
        LAST_VALIDATED.with(|last| *last.borrow_mut() = Some(ValidatedSnapshot::capture(state)));
    }
}

#[cfg(test)]
pub(super) fn reset_validation_counters() {
    VALIDATION_RUNS.with(|runs| runs.set(0));
    VALIDATION_SKIPS.with(|skips| skips.set(0));
}

#[cfg(test)]
pub(super) fn validation_runs() -> u64 {
    VALIDATION_RUNS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn validation_skips() -> u64 {
    VALIDATION_SKIPS.with(std::cell::Cell::get)
}

fn validate_private_state_if_needed(state: &DesktopState, restore: bool) -> Result<()> {
    if restore {
        invalidate_validation_cache();
        #[cfg(test)]
        VALIDATION_RUNS.with(|runs| runs.set(runs.get() + 1));
        return validate_private_state(state);
    }
    if LAST_VALIDATED.with(|last| last.borrow().as_ref().is_some_and(|v| v.matches(state))) {
        #[cfg(test)]
        VALIDATION_SKIPS.with(|skips| skips.set(skips.get() + 1));
        return Ok(());
    }
    #[cfg(test)]
    VALIDATION_RUNS.with(|runs| runs.set(runs.get() + 1));
    validate_private_state_for_live_update(state)?;
    record_validated_state(state);
    Ok(())
}

fn process_state_request(
    state: &mut DesktopState,
    request: StateRequest,
    appearance_changed: bool,
) -> Result<StateReply, String> {
    if let StateRequest::Key { source, .. } = &request {
        source.validate().map_err(|error| error.to_string())?;
    }
    if matches!(request, StateRequest::Restore { .. }) && state.schema != DESKTOP_STATE_SCHEMA {
        return Err(format!(
            "state schema {} does not equal required schema {DESKTOP_STATE_SCHEMA}",
            state.schema
        ));
    }
    // A private state that could not be decoded where it entered is refused
    // before anything below reads it.
    if let Err(error) = state
        .persistent_state
        .admitted()
        .and_then(|()| state.generation_state.admitted())
    {
        return Err(format!(
            "desktop private state is not in the current format: {error:#}"
        ));
    }
    restore_current_modifiers(state);
    // Whatever moves by being composed again steps at the fastest display's
    // refresh, never at a rate assumed for every display.
    seeddesk_ui::appearance::motion::adopt_refresh(
        state
            .displays
            .iter()
            .filter_map(|display| u32::try_from(display.mode.refresh_mhz).ok())
            .max(),
    );
    if state.schema == DESKTOP_STATE_SCHEMA {
        let validation = validate_private_state_if_needed(
            state,
            matches!(request, StateRequest::Restore { .. }),
        );
        if let Err(error) = validation {
            return Err(format!(
                "desktop private state is not in the current format: {error:#}"
            ));
        }
    }
    let initialized_region =
        matches!(request, StateRequest::Restore { .. }) && initialize_profile_region(state);
    // Capture broker-owned focus before any generation policy asks to move it.
    let layout_observation = observe_keyboard_layout_memory(state);
    let layout_feedback = matches!(
        &request,
        StateRequest::Event {
            event: DesktopEvent::KeyboardChanged
        }
    );
    poll_desktop_mutations(state);
    poll_account_profile();
    refresh_locale(state);
    let status_presence_change = refresh_status(state);
    let mut external_change = appearance_changed || status_presence_change.is_some();
    if !matches!(request, StateRequest::Restore { .. }) {
        start_x_cursor_theme();
        let home = session_home();
        // Both run every time: each samples its own installation.
        let gtk_theme = crate::appearance::gtk_theme::refresh(home);
        let fonts = crate::appearance::theme_fonts::refresh(home);
        if gtk_theme || fonts {
            external_change = true;
            DESKTOP_COMPOSITION.with(|held| *held.borrow_mut() = None);
        }
    }
    let catalog = match &request {
        StateRequest::Restore { repository_catalog } => repository_catalog.as_ref(),
        _ => None,
    };
    let catalog_changed = match select_repository_catalog(&state.repository_catalog_id, catalog) {
        Ok(changed) => changed,
        Err(error) => return Err(format!("repository app catalog is unavailable: {error:#}")),
    };
    if state.schema == DESKTOP_STATE_SCHEMA
        && (catalog_changed || !state.repository_catalog_id.is_empty())
    {
        prune_removed_own_files_apps(state);
    }
    match request {
        StateRequest::Restore { .. } => {
            name_unnamed_choices(state);
            invalidate_migration_cache();
            invalidate_scene_refresh_cache();
            super::retained_scene::reset_session();
            state.appearance.gpu_scene.retained_scene = None;
            state.appearance.gpu_scene.capture_retained_scene = None;
            media::restore(generation_state(state).media_recall.clone())
                .map_err(|error| format!("Media controls could not be restored: {error:#}"))?;
            adopt_reloaded_appearance_polls(state);
            restore_color_policy(state);
            reset_switcher_presentation();
            reset_bar_projection_input();
            reset_onscreen_keyboard();
            reset_direct_input();
            // Start the process-local worker now that the broker handshake is
            // complete. Its relay probe is what prevents a candidate from
            // registering before the broker actually makes it active.
            crate::polkit::start();
            start_account_profile();
            // Read before anything materializes generation_state, as null identifies a
            // first-session restore.
            let session_begins = state.generation_state.is_null();
            place_the_pointer_a_session_starts_with(state);
            begin_startup_session(state, session_begins);
            // The save record must not materialize generation state before
            // the initial pointer placement has seen that it was absent.
            if initialized_region {
                note_untagged_locale_change(state, &seeddesk_locale::Preferences::default());
            }
            reset_restored_power(state);
            // Must run after the is_null() check because reading the optional auth field
            // materializes generation_state.
            discard_restored_polkit_prompt(state);
            reset_capture_reconciliation(state);
            reset_camera_awareness();
            reset_camera_awareness_view();
            reset_restored_shortcuts(state);
            reset_portal_cards();
            reset_portal_indicators();
            // A pick checked before the reload walks again in this process;
            // its walk thread did not cross the reload.
            restart_chooser_walks(state);
            resource_open::restart_resource_open_walks(state);
            clear_orphaned_own_files_transfers(state);
            reset_notification_presentation();
            tray_menu_button(false);
            set_tray_menu(None);
            reset_panel_scroll();
            update_generation_state(state, |generation| {
                generation.portal_pointer_buttons.clear()
            });
            reset_restored_status_selection(state);
            initialize_background(state);
            initialize_autostart_scans_on_restore(state);
            // Drop active drag, resize, and held-modifier state on restore because the prior
            // generation may have missed their release events.
            let generation = generation_state(state);
            if generation.drag.is_some()
                || generation.pending_drag.is_some()
                || generation.resize.is_some()
                || generation.bar_drag.is_some()
                || generation.super_tap
                || generation.switcher.is_some()
                || generation.settings.as_ref().is_some_and(|settings| {
                    settings.drag.is_some() || settings.scale_drag.is_some()
                })
                || generation
                    .snip
                    .as_ref()
                    .is_some_and(|snip| snip.drag.is_some())
            {
                retire_input_gestures(state);
            }
            // Clears any in-flight lock conversation from the previous generation: its typed
            // passphrase died with that process, so an incoming broker reply matches no local
            // attempt and the screen resets empty.
            clear_lock_conversation();
            let generation = generation_state(state);
            if generation.lock.is_some() {
                update_generation_state(state, |generation| {
                    if let Some(lock) = generation.lock.as_mut() {
                        lock.checking = None;
                        lock.typed = 0;
                        lock.keyboard_open = false;
                        lock.keyboard_settle_micros = SWITCH_USER_SETTLE_MICROS;
                    }
                });
            }
            // Ends any restored window peek from the prior process's list; recomposing re-queries
            // the pointer so hovering the row re-opens it and moving elsewhere restores normal
            // windows.
            if let Some(peek) = generation_state(state).peek.as_ref() {
                end_window_peek(state, peek, true);
            }
            // The live canonical drag survives reload, but a pending dwell
            // belongs to a strip the replacement has not drawn. Re-arm it
            // against the new strip; an already exposed window stays shown.
            update_generation_state(state, |generation| generation.task_drag_hover = None);
            safely_restore_shutdown(state);
            if APPEARANCE_RECOVERY.with(|recovering| recovering.replace(false)) {
                if let Some(theme) = ABANDONED_THEME.with(RefCell::take) {
                    report_operational_notice(
                        state,
                        "Original appearance restored".to_owned(),
                        "The selected appearance stopped working. SeedDesk restored Original and kept your applications open. You can choose another appearance in Settings.".to_owned(),
                        None,
                    );
                    queue_appearance_crash_report(state, &theme);
                } else {
                    report_operational_notice(
                        state,
                        "Desktop controls restarted".to_owned(),
                        "The desktop stopped unexpectedly. SeedDesk restarted desktop controls and kept your applications open.".to_owned(),
                        None,
                    );
                }
            }
            // Recovery replacements lost the predecessor's idle deadline; seed it from last
            // physical input so crash/restart never resets the lock timer.
            if RECOVERY_REPLACEMENT.with(Cell::get)
                && !generation_state(state).idle_lock.initialized
            {
                start_idle_lock_from_last_input(state);
            }
            // Before migration raises the same lock again: only here is it
            // known that a lock the state does not carry predates this process.
            restore_power_lock(state, true);
            let held = HeldComposition::of(state);
            poll_fingerprint_invitation(state);
            settle_parent_stacking(state);
            migrate_state_in_place(state, Composition::Now);
            restore_keyboard_layout_memory(state);
            settle_state_in_place(state, held);
            record_validated_state(state);
            Ok(StateReply::Restored)
        }
        StateRequest::Key { key, source } => {
            let held = HeldComposition::of(state);
            migrate_state_if_needed(state, Composition::Deferred, external_change, held);
            reconcile_status_selection(state, status_presence_change);
            // Settles the idle-lock deadline before handling a key: restore responses cannot carry
            // broker actions to close portal streams, so overdue locks must raise the curtain here
            // first.
            let idle_action = settle_idle_lock(state, true);
            let power_action = settle_power(state);
            let repeat = key_repeat_schedule(effective_key_repeat(state))
                .expect("the desktop and the chosen repeat were validated before serving requests");
            let color_before = settle_color(state, 0);
            let shortcut_before = settle_application_shortcuts(state, 0, false);
            let (action, consumed) = handle_key_from_source(state, key, source, repeat);
            sound_keystroke(state, &key, &source, consumed);
            note_typed_key(state, &key, &source, consumed);
            let action = desktop_actions([
                color_before,
                shortcut_before,
                action,
                settle_application_shortcuts(state, 0, false),
            ]);
            let action = drive_shutdown(state, action);
            // Restore already declared the keyboard; changes to the choice
            // are applied before this response resumes ordinary input.
            let action = desktop_actions([
                idle_action,
                power_action,
                settle_color(state, 0),
                settle_keyboard(state),
                settle_clipboard_history(state),
                settle_input_method(state),
                settle_onscreen_keyboard(state),
                settle_activation(state),
                desktop_access::settle(state),
                close_arrived_question_windows(state),
                action,
                drive_lock_devices(state),
            ]);
            let action = drive_chip_close(state, action);
            let action = hold_window_closes(state, action);
            // Before this answer's own launches are given their frames, so a
            // frame is never settled against the desktop it was made from.
            let action = settle_automatic_display_action(state, action);
            let mut action = desktop_actions([
                settle_launches(state),
                action,
                poll_pending_menu_activation(state),
            ]);
            action = desktop_actions([
                action,
                poll_transfer_mediations(state),
                poll_chooser_walks(state),
                resource_open::poll_resource_open_walks(state),
            ]);
            let question_action = advance_portal_questions(state);
            let question_changed = question_action.is_some();
            if let Some(question_action) = question_action {
                action = desktop_actions([action, question_action]);
            }
            action = desktop_actions([
                observe_camera_backend(state),
                settle_camera_activity(state),
                settle_background(state),
                settle_startup_tool_answers(state),
                action,
            ]);
            tag_application_launches(state, &mut action);
            if question_changed {
                remember_promoted_question_launches(state, &action, None);
            }
            background_startup_launch_registered(state, &action);
            refresh_locale(state);
            let (_, printing_action) = poll_printing_attention(state);
            action = desktop_actions([action, printing_action]);
            poll_fingerprint_invitation(state);
            refresh_scene_for_request(state, held);
            action = desktop_actions([
                action,
                settle_onscreen_keyboard_region(state),
                settle_shell_text_input(state),
            ]);
            settle_magnification(state);
            if let Some(observation) = layout_observation {
                action = desktop_actions([
                    action,
                    settle_keyboard_layout_memory(state, observation, layout_feedback),
                ]);
            }
            withdraw_cursor_from_capture(state, &action);
            settle_state_in_place(state, held);
            action = desktop_actions([action, publish_mouse_buttons(state)]);
            action = track_window_closes(state, action);
            settle_window_recovery(state);
            record_validated_state(state);
            Ok(StateReply::Key { action, consumed })
        }
        StateRequest::Event { event } => {
            // Capture provenance while the trusted envelope still exists. The
            // allowlist below is deliberately unchanged and refuses nesting.
            let pointer_origin = match &event {
                DesktopEvent::RemoteInput { input, .. } => {
                    VirtualKeyOrigin::Remote { input: *input }
                }
                _ => VirtualKeyOrigin::Local,
            };
            // End closed OSK tokens synchronously, before migration or later
            // payload processing could admit a delayed translated callback.
            let ended_action = if let DesktopEvent::InputStreamEnded { input } = &event {
                let action = keyboard_input_stream_ended(state, *input);
                pointer_input_stream_ended(state, *input);
                action
            } else {
                DesktopAction::None
            };
            let event = match event {
                DesktopEvent::RemoteInput { input, payload }
                    if input != 0 && !InteractionRoute::of(state).local_only() =>
                {
                    match *payload {
                        event @ (DesktopEvent::PointerMotion { .. }
                        | DesktopEvent::PointerButton { .. }
                        | DesktopEvent::PointerAxis { .. }) => event,
                        _ => {
                            settle_magnification(state);
                            return Ok(StateReply::Updated {
                                action: DesktopAction::None,
                            });
                        }
                    }
                }
                DesktopEvent::RemoteInput { .. } => {
                    settle_magnification(state);
                    return Ok(StateReply::Updated {
                        action: DesktopAction::None,
                    });
                }
                event => event,
            };
            // An ended data-device grab cannot leave its attached move
            // following the next pointer event, even after resynchronization.
            let current_drag = state.active_drag.map(|drag| drag.id);
            if generation_state(state)
                .drag
                .is_some_and(|moving| moving.drag_id.is_some() && moving.drag_id != current_drag)
            {
                update_generation_state(state, |generation| generation.drag = None);
            }
            let held = HeldComposition::of(state);
            // Broker sends Frames right after Clock; defer scene composition to Frames to avoid
            // double-painting every output per second.
            let defer_scene_to_frame_statistics = matches!(event, DesktopEvent::Clock { .. });
            // The pointer moving at a locked screen means somebody is there,
            // and a keyboard-class device arriving may be a security key.
            let wakes_lock_devices = matches!(
                event,
                DesktopEvent::PointerMotion { .. }
                    | DesktopEvent::PointerButton { .. }
                    | DesktopEvent::PointerAxis { .. }
            );
            let keyboards_changed = matches!(event, DesktopEvent::KeyboardChanged);
            // Other events mutate the desktop and compose afterward, so composing here would draw
            // and discard the full shell; Clock instead answers with the prior composition before
            // its own update runs.
            let force_migrate = matches!(
                event,
                DesktopEvent::Wake { .. }
                    | DesktopEvent::SessionSuspending
                    | DesktopEvent::PersistentStateRead { .. }
                    | DesktopEvent::PersistentStateSaved { .. }
            );
            migrate_state_if_needed(
                state,
                if defer_scene_to_frame_statistics {
                    Composition::Now
                } else {
                    Composition::Deferred
                },
                external_change || force_migrate,
                held,
            );
            reconcile_status_selection(state, status_presence_change);
            let was_locked = generation_state(state).locked();
            // See the key path above. Events can carry the teardown action an
            // automatic lock needs, including the otherwise scene-deferred
            // Clock event used to drive the exact idle deadline.
            let idle_action = settle_idle_lock(state, true);
            let power_action = settle_power(state);
            let locked_by_idle = !was_locked && generation_state(state).locked();
            let shortcut_elapsed = match &event {
                DesktopEvent::Wake { elapsed_micros } => *elapsed_micros,
                _ => 0,
            };
            let shortcut_reset = matches!(&event, DesktopEvent::SessionSuspending);
            // Only print dialogs close when their parent unmaps; file choosers stay open (e.g. X11
            // clients iconifying).
            let stale_dialog_action = if generation_state(state)
                .portal_print
                .as_ref()
                .is_some_and(|p| !print_parent_live(state, p))
            {
                close_print_dialog(state, portal::Refusal::SourceGone)
            } else {
                DesktopAction::None
            };
            let color_before = settle_color(state, shortcut_elapsed);
            let removable_media_action = poll_removable_media(state);
            let transfer_action = desktop_actions([
                poll_transfer_mediations(state),
                poll_chooser_walks(state),
                resource_open::poll_resource_open_walks(state),
            ]);
            for notice in crate::system_status::take_peripheral_battery_notices() {
                let (summary, body) = notice.text();
                report_operational_notice(
                    state,
                    summary,
                    body,
                    Some(SETTINGS_APPLICATION_ID.to_owned()),
                );
            }
            let mut action = DesktopAction::None;
            let mut foreground_request = None;
            // Idle settling may have raised a local-only curtain since unwrap.
            let event = if matches!(pointer_origin, VirtualKeyOrigin::Remote { .. })
                && InteractionRoute::of(state).local_only()
            {
                DesktopEvent::StateChanged
            } else {
                event
            };
            if pointer_origin == VirtualKeyOrigin::Local {
                note_mouse_buttons(state, &event);
                if let DesktopEvent::PointerButton { source_time, .. } = &event {
                    note_pointer_source(*source_time);
                }
                if let DesktopEvent::PointerButton {
                    position,
                    state: DesktopPointerButtonState::Pressed,
                    target_window,
                    ..
                } = &event
                {
                    note_layer_press(state, *position, *target_window);
                }
            }
            match event {
                DesktopEvent::DesktopIntentRetained { request, intent } => {
                    action = dynamic_launcher_service::intent_ready(state, request, intent)
                        .unwrap_or_else(|| {
                            portal_notification_clicks::intent_ready(state, request, intent)
                        });
                }
                DesktopEvent::ActivationTokenReady {
                    request,
                    target,
                    token,
                } => {
                    finish_tray_activation(state, request, target, token);
                }
                DesktopEvent::OperationalNotice { summary, body } => {
                    report_operational_notice(state, summary, body, None);
                }
                DesktopEvent::TextInput {
                    transaction,
                    sequence,
                } => apply_shell_transaction(state, transaction, sequence),
                DesktopEvent::TextInputReset {
                    target,
                    after_transaction,
                } => reset_shell_transaction(target, after_transaction),
                DesktopEvent::TextInputKey {
                    target,
                    key,
                    after_transaction,
                } => {
                    action = shell_reinjected_key(state, target, key, after_transaction);
                }
                DesktopEvent::StateChanged => settle_parent_stacking(state),
                DesktopEvent::KeyboardChanged | DesktopEvent::TargetGeometryChanged => {}
                DesktopEvent::InputRouting { input } => {
                    action = receive_input_routing(state, input);
                }
                DesktopEvent::TabletDevices { event } => {
                    action = receive_tablet_devices(state, event);
                }
                DesktopEvent::PointerMotion { position } if seeddesk_ui::appearance::settling() => {
                    state.set_pointer(position);
                    synchronize_desktop_grid(state);
                    synchronize_portal_indicators(state);
                    synchronize_notification_center(state);
                    synchronize_tray_menu(state);
                    synchronize_bar_projections(state);
                    synchronize_window_menu(state);
                }
                DesktopEvent::PointerButton {
                    position,
                    state: button_state,
                    ..
                } if !seeddesk_ui::appearance::pointer_input(Some(
                    button_state == DesktopPointerButtonState::Pressed,
                )) =>
                {
                    state.set_pointer(position);
                    cancel_pending_window_drag(state, None);
                    release_desktop_grid_press(state);
                }
                DesktopEvent::PointerAxis { .. } if seeddesk_ui::appearance::settling() => {}
                DesktopEvent::PointerMotion { position }
                    if color_claims_pointer(state, position) =>
                {
                    state.set_pointer(position);
                    color_pointer_motion(state);
                }
                DesktopEvent::PointerButton {
                    origin,
                    position,
                    button,
                    state: button_state,
                    ..
                } if color_claims_pointer(state, position) => {
                    state.set_pointer(position);
                    action = color_pointer_button(
                        state,
                        button,
                        button_state == DesktopPointerButtonState::Pressed,
                        origin,
                    );
                }
                DesktopEvent::PointerMotion { position } => {
                    if !direct_input_has_owner() && pointer_source_admitted(pointer_origin) {
                        action = pointer_motion_policy_at(
                            state,
                            position,
                            pointer_origin == VirtualKeyOrigin::Local,
                        );
                    }
                    state.set_pointer(position);
                    if pointer_origin == VirtualKeyOrigin::Local {
                        launcher_name_motion(state);
                        note_motion(state, position);
                    }
                }
                DesktopEvent::PointerButton {
                    position,
                    button,
                    state: button_state,
                    target_window,
                    ..
                } => {
                    state.set_pointer(position);
                    if pointer_origin == VirtualKeyOrigin::Local
                        && button_state == DesktopPointerButtonState::Pressed
                    {
                        note_press(state, position);
                    }
                    // A press anywhere keeps the size resize mode reached and
                    // ends it, so the arrows typed next reach the program.
                    if button_state == DesktopPointerButtonState::Pressed {
                        end_keyboard_resize(state, false);
                    }
                    let keyboard_answer = match pointer_origin {
                        VirtualKeyOrigin::Local => {
                            keyboard_pointer_button(state, button, button_state)
                        }
                        origin @ VirtualKeyOrigin::Remote { .. } => {
                            keyboard_pointer_button_from(state, button, button_state, origin)
                        }
                    };
                    if let Some(answer) = keyboard_answer {
                        action = answer;
                    } else if pointer_source_button(state, pointer_origin, button, button_state) {
                        action = pointer_button_policy_at(
                            state,
                            position,
                            button,
                            button_state,
                            target_window,
                            pointer_origin == VirtualKeyOrigin::Local,
                        );
                    }
                }
                DesktopEvent::TouchpadSwipe { stage, source_time } => {
                    action = touchpad_swipe(state, stage, source_time);
                }
                DesktopEvent::PointerAxis { vertical } => {
                    match InteractionRoute::of(state).pointer() {
                        InteractionOwner::Lock => {
                            if !scroll_lock_cards(state, vertical) {
                                scroll_lock_forecast(state, vertical);
                            }
                        }
                        InteractionOwner::Print => {
                            scroll_print_dialog(state, vertical);
                        }
                        InteractionOwner::PortalConsent => {
                            if !background_consent_scroll(state, vertical)
                                && !launcher_consent_scroll(state, vertical)
                            {
                                step_portal_picker(state, !vertical.is_sign_negative());
                            }
                        }
                        InteractionOwner::WidgetPicker => {
                            step_widget_picker(state, vertical.is_sign_negative())
                        }
                        InteractionOwner::Shell if dwell_controller_panel_at(state).is_some() => {}
                        InteractionOwner::Shell
                            if !portal_indicator_claims(state, state.pointer)
                                && !scroll_camera_awareness(
                                    state,
                                    !vertical.is_sign_negative(),
                                )
                                && !scroll_print_dialog(state, vertical)
                                && !scroll_warning_window(state, vertical)
                                && !scroll_tray_overflow(state, vertical)
                                && !scroll_notification_detail(state, vertical)
                                && !scroll_notification_center(state, vertical)
                                && !scroll_panel_menus(state, vertical)
                                && !scroll_window_bar(state, vertical) =>
                        {
                            scroll_start_menu(state, vertical);
                        }
                        _ => {}
                    }
                }

                // The complete identity-only account already arrived in the
                // state. Settling the scene below observes its transition and
                // either suppresses automatic lock or starts fresh grace.
                DesktopEvent::IdleInhibitorsChanged => {}
                // Intentional no-op: the cursor appearance is already in state for composing below,
                // and cursor shape changes do not count as user activity.
                DesktopEvent::PointerCursorChanged => {}
                DesktopEvent::PointerAssistanceChanged { .. }
                | DesktopEvent::PointerAssistResult { .. } => {}
                DesktopEvent::WidgetPickRequested { picker } => {
                    action = begin_widget_picker(state, picker);
                }
                DesktopEvent::WidgetPickCancelled { picker } => {
                    if generation_state(state)
                        .widget_picker
                        .as_ref()
                        .is_some_and(|active| {
                            active.picker == picker
                                && active.purpose == DesktopPickerPurpose::Widget
                        })
                    {
                        update_generation_state(state, |generation| {
                            generation.widget_picker = None;
                        });
                    }
                }
                DesktopEvent::WindowProcessPickRequested { picker, purpose } => {
                    action = begin_window_process_picker(state, picker, purpose);
                }
                DesktopEvent::WindowProcessPickCancelled { picker } => {
                    if generation_state(state)
                        .widget_picker
                        .as_ref()
                        .is_some_and(|active| {
                            active.picker == picker && active.purpose.picks_whole_window()
                        })
                    {
                        update_generation_state(state, |generation| {
                            generation.widget_picker = None;
                        });
                    }
                }
                DesktopEvent::WidgetInspection {
                    picker,
                    query,
                    window,
                    inspection,
                } => {
                    action = accept_widget_inspection(state, picker, query, window, inspection);
                }
                DesktopEvent::UiInventoryRequested { request } => {
                    action = begin_ui_inventory(state, request);
                }
                DesktopEvent::WidgetInventory {
                    request,
                    query,
                    window,
                    reply,
                } => {
                    action = accept_ui_inventory(state, request, query, window, reply);
                }
                // What the clipboard was holding, for the paste that asked.
                // It belongs to the field that asked for it alone, exactly as
                // a credential answer belongs to the lock screen.
                DesktopEvent::ClipboardRead { request, content } => {
                    if polkit_paste_read_owned(request) {
                        accept_polkit_paste(state, request, content);
                    } else if !accept_print_range_paste(state, request, content.as_ref())
                        && !accept_launcher_name_paste(state, request, content.as_ref())
                    {
                        accept_menu_paste(state, request, content);
                    }
                }
                DesktopEvent::Clock { time } => {
                    // The following Frames event composes these new facts.
                    // Consume only the existing observer's coalesced mailbox;
                    // this adds no graph query, timer or second composition.
                    refresh_camera_awareness();
                    poll_low_space(state);
                    action = desktop_actions([
                        settle_mouse(),
                        settle_tablets(state),
                        settle_screen_reader(state),
                        settle_dictation(state),
                    ]);
                    let clock_only = {
                        let held = generation_state(state);
                        let calendar_advances = matches!(
                            (held.clock, held.calendar.as_ref()),
                            (Some(old), Some(calendar))
                                if held.calendar_follows_today
                                    && (calendar.year, calendar.month) == (old.year, old.month)
                                    && (time.year, time.month) != (old.year, old.month)
                        );
                        held.clock.is_some() && !calendar_advances
                    };
                    if clock_only {
                        update_generation_clock_or_frame_rates(state, |generation| {
                            generation.clock = Some(time);
                        });
                    } else {
                        update_generation_state(state, |generation| {
                            if let (Some(old), Some(calendar)) =
                                (generation.clock, generation.calendar.as_mut())
                            {
                                if generation.calendar_follows_today
                                    && (calendar.year, calendar.month) == (old.year, old.month)
                                {
                                    calendar.year = time.year;
                                    calendar.month = time.month;
                                }
                            }
                            generation.clock = Some(time);
                        });
                    }
                    follow_daylight(time);
                    // Wayland lacks desktop-directory creation notifications, so Clock polls here
                    // (1s granularity, a single stat unless changed) rather than adding another
                    // timer.
                    synchronize_desktop_grid(state);
                    synchronize_portal_indicators(state);
                    synchronize_notification_center(state);
                    synchronize_tray_menu(state);
                    synchronize_bar_projections(state);
                    synchronize_window_menu(state);
                    refresh_desktop_directory();
                    // Clock defers composition to Frames, but a completed
                    // read withdraws its missing menu target in this answer.
                    retire_unavailable_desktop_menu(state);
                    synchronize_desktop_grid(state);
                    synchronize_portal_indicators(state);
                    synchronize_notification_center(state);
                    synchronize_tray_menu(state);
                    synchronize_bar_projections(state);
                    synchronize_window_menu(state);
                    program::poll_catalog_prefetch();
                    // Recording and screenshot notice timers count down 1s of wall time, so they
                    // run on Clock rather than frame wakes.
                    age_recording_notice(state);
                    age_screenshot_popup(state);
                    action = desktop_actions([
                        action,
                        poll_network_monitor(state),
                        poll_recording_metadata(state),
                        reconcile_capture_ownership(state),
                        poll_recording_recovery(state),
                    ]);
                    // Admitted recording audio tracks stay bound to their original source
                    // regardless of default changes (track loss arrives via
                    // DesktopCaptureAudioLost).
                    // settle_cursor_growth runs here as a 1s fallback if the broker reports a
                    // wake-up was never armed.
                    settle_cursor_growth(state);
                    action = desktop_actions([action, poll_dependency_updates(state)]);
                }
                DesktopEvent::Frames {
                    interval_micros,
                    displays,
                } => {
                    let rates = frame_rates(interval_micros, &displays);
                    record_display_activity(&rates, &state.displays);
                    update_generation_clock_or_frame_rates(state, |generation| {
                        generation.frame_rates = rates;
                    });
                }
                DesktopEvent::DisplayConfigurationChanged => {}
                DesktopEvent::Wake { elapsed_micros } => {
                    let keyboard_repeat_action = advance_onscreen_keyboard(state, elapsed_micros);
                    let closing = advance_motion(state, elapsed_micros);
                    advance_session_scenes(elapsed_micros);
                    advance_title_sweep(elapsed_micros);
                    advance_float(state, elapsed_micros);
                    settle_cursor_growth(state);
                    // A retry wait that has just run out opens the transaction
                    // for whatever was typed into the field while it ran.
                    let unlocking = advance_lock(state, elapsed_micros);
                    advance_power(state, elapsed_micros);
                    advance_automatic_display(state, elapsed_micros);
                    advance_volume_notice(state, elapsed_micros);
                    advance_feedback_notice(state, elapsed_micros);
                    advance_activation(state, elapsed_micros);
                    advance_foreground(state, elapsed_micros);
                    advance_print_dialog(state, elapsed_micros);
                    let unclaimed_question = advance_portal_file_chooser(state, elapsed_micros);
                    advance_shutdown(state, elapsed_micros);
                    action = desktop_actions([
                        keyboard_repeat_action,
                        closing,
                        unlocking,
                        unclaimed_question,
                        opening_services::advance_resources(state, elapsed_micros, false),
                        drive_autostart(state),
                        drive_startup(state),
                        display_expiry_action(state),
                        try_imported_color_profile(state),
                        advance_key_repeat(state, elapsed_micros),
                        advance_ui_inventory(state, elapsed_micros),
                        advance_autoscroll(state, elapsed_micros),
                    ]);
                }
                DesktopEvent::SessionAuthenticationPrompt { attempt, prompt } => {
                    action = receive_lock_prompt(state, attempt, prompt);
                }
                DesktopEvent::SessionAuthenticated { attempt, outcome } => {
                    action = resolve_lock_attempt(state, attempt, outcome);
                }
                DesktopEvent::SessionSuspending => {
                    cancel_direct_input(state);
                    reset_keyboard_capture(state);
                    // The buttons are let go while the session is away, so no
                    // gesture they were making carries on when it comes back.
                    cancel_autoscroll(state);
                    // Consent capabilities belong to the active login session; the broker waits for
                    // this reply before releasing input or scanout so no prompt, screenshot, or
                    // stream survives a VT switch.
                    action = desktop_actions([
                        suspend_onscreen_keyboard(),
                        cancel_polkit_prompt(state),
                        stop_all_portal_work(state, portal::Refusal::Transport),
                        camera_session_suspending(state),
                    ]);
                }
                DesktopEvent::PowerChanged => {
                    action = answer_machine_unlock(state);
                }
                DesktopEvent::BackgroundWorkChanged => {
                    refresh_background_work_warning(state);
                    let outputs = shell_outputs(state);
                    settle_warning_window(state, &outputs, true);
                }
                DesktopEvent::PowerCompleted { result } => {
                    complete_automatic_display(state, result);
                    action = complete_power_request(state, result);
                }
                DesktopEvent::SessionDirectiveRefused => {
                    update_generation_state(state, |g| {
                        g.power.notice = Some(PowerNotice::Failed);
                    });
                }
                DesktopEvent::ApplicationSessionControlChanged => {}
                DesktopEvent::DesktopCaptureAudioLost { capture, loss } => {
                    recording_audio_lost(state, capture, loss);
                }
                // A window's program caught up with the rectangle a
                // transition moved it to, which a morph holding it waits for.
                DesktopEvent::WindowRedrawn {
                    window,
                    width,
                    height,
                } => window_redrawn(window, [width, height]),
                DesktopEvent::WindowFrameUnavailable { window } => {
                    let window = state
                        .windows
                        .iter()
                        .find(|candidate| candidate.id == window);
                    let output = window
                        .and_then(|window| {
                            state
                                .outputs
                                .iter()
                                .position(|output| overlaps(*output, window.rectangle))
                        })
                        .unwrap_or(0);
                    let title = window
                        .map(|window| window.title.clone())
                        .unwrap_or_else(|| "An app window".into());
                    update_generation_state(state, |generation| {
                        queue_media_warning(
                            generation,
                            output,
                            None,
                            vec![
                                format!("{title} cannot update after a graphics card was removed."),
                                "The app still runs and keeps its last complete picture.".into(),
                                "It can update again using a remaining graphics card.".into(),
                            ],
                        )
                    });
                }
                DesktopEvent::RemoteInput { .. } => {}
                DesktopEvent::InputStreamEnded { input } => {
                    action = desktop_actions([ended_action, portal_input_ended(state, input)]);
                }
                DesktopEvent::DesktopCaptureEnded {
                    capture,
                    frames,
                    outcome,
                    audio_lost,
                } => {
                    action = desktop_actions([
                        finish_recording(state, capture, frames, outcome, audio_lost),
                        portal_capture_ended(state, capture),
                    ]);
                }
                DesktopEvent::ClipboardPreservationFailed { reason } => {
                    let explanation = match reason {
                        ClipboardPreservationFailureKind::MemoryUnavailable => {
                            "There is not enough memory to keep this copy."
                        }
                        ClipboardPreservationFailureKind::StorageFull => {
                            "There is not enough free space to keep this copy."
                        }
                        ClipboardPreservationFailureKind::StorageUnavailable => {
                            "SeedDesk could not use private storage for this copy."
                        }
                        ClipboardPreservationFailureKind::SourceStopped => {
                            "The source stopped sending this copy."
                        }
                        ClipboardPreservationFailureKind::SourceUnreadable => {
                            "SeedDesk could not read this copy from its source."
                        }
                        ClipboardPreservationFailureKind::TooManyFormats => {
                            "The source offers too many formats to keep this copy."
                        }
                        ClipboardPreservationFailureKind::Busy => {
                            "SeedDesk is already keeping too many copies. Try again in a moment."
                        }
                    };
                    report_direct_notice(state, "Copied content could not be kept".to_owned(), format!("This copy will be lost when its source closes. {explanation} Keep its source open and copy again."), None);
                }
                // The history travels in the state itself, so a change needs
                // nothing more than the answer this event already gets.
                DesktopEvent::ClipboardHistoryChanged => {}
                DesktopEvent::ThemeSynthVoices { voices } => sound_synth_voices(state, &voices),
                DesktopEvent::ClipboardHistoryFailed { reason } => {
                    report_clipboard_history_failure(state, reason);
                }
                DesktopEvent::ClipboardConverted {
                    target_mime_type,
                    outcome,
                    ..
                } => {
                    report_clipboard_conversion(state, &target_mime_type, outcome);
                }
                DesktopEvent::BackgroundJobEnded { job, outcome } => {
                    dependency_scan_ended(state, job, outcome);
                    action = desktop_actions([
                        finish_recording_job(state, job, outcome),
                        finish_application_crash_report(state, job, outcome),
                        finish_appearance_crash_report(state, job, outcome),
                    ]);
                }
                DesktopEvent::PreparedExecutablesChanged => {
                    // The immutable snapshot is already in state. Consumers
                    // follow their own retained request and original deadline.
                }
                DesktopEvent::PersistentStateRead { state: file, error }
                    if generation_state(state).preferences_read_error.is_some() =>
                {
                    let read_error = error.clone();
                    let recovered = (|| -> Result<()> {
                        if let Some(error) = error {
                            bail!(error);
                        }
                        if let Some(file) = file {
                            state.persistent_state = recovered_preferences(state, &file)?;
                        }
                        Ok(())
                    })();
                    let accepted = recovered.is_ok();
                    update_generation_state(state, |generation| {
                        generation.preferences_read_error = recovered.err().map(|_| {
                            read_error.unwrap_or_else(|| "The file is damaged.".to_owned())
                        });
                        if accepted {
                            generation.preferences_recovery_base = None;
                            generation.preferences_recovery_complete = true;
                        }
                    });
                    action = if accepted {
                        desktop_actions([
                            DesktopAction::FinishPersistentStateRead { accepted: true },
                            if notification_preferences_unsaved(state) {
                                save_recovered_notification_preferences(state)
                            } else {
                                DesktopAction::SavePersistentState { request: None }
                            },
                            reconcile_mouse_preferences(state),
                            reconcile_screen_reader(state),
                            reconcile_dictation(state),
                            settle_power(state),
                            settle_idle_lock(state, true),
                        ])
                    } else {
                        DesktopAction::FinishPersistentStateRead { accepted: false }
                    };
                    refresh_saved_settings_warning(state);
                }
                DesktopEvent::PersistentStateRead { .. } => {}
                DesktopEvent::PersistentStateSaved {
                    request: None,
                    error: Some(ref error),
                    ..
                } if error.starts_with("Saved desktop settings could not be read. ")
                    && generation_state(state).preferences_recovery_complete => {}
                DesktopEvent::PersistentStateSaved {
                    request,
                    state: saved,
                    error,
                } => {
                    if let Some(reason) = error.as_deref().and_then(|error| {
                        error.strip_prefix("Saved desktop settings could not be read. ")
                    }) {
                        update_generation_state(state, |generation| {
                            if generation.preferences_recovery_base.is_none() {
                                generation.preferences_recovery_base = Some(
                                    serde_json::to_value(
                                        serde_json::from_value::<PersistentState>(saved.clone())
                                            .unwrap_or_default(),
                                    )
                                    .expect("serialize startup preferences"),
                                );
                            }
                            generation.preferences_read_error = Some(reason.to_owned());
                        });
                        refresh_saved_settings_warning(state);
                    }
                    notification_preferences_saved(state, request, &saved, error.as_deref());
                    power_service::preferences_saved(state, &saved, error.as_deref());
                    desktop_shortcut_preferences_saved(state, request, &saved, error.as_deref());
                    autostart_preferences_saved(state, request, &saved, error.as_deref());
                    let background =
                        background_preferences_saved(state, request, &saved, error.as_deref());
                    let camera = camera_preferences_saved(state, request, &saved, error.as_deref());
                    let locale = locale_preferences_saved(state, request, &saved, error.as_deref());
                    action = desktop_actions([
                        background,
                        camera,
                        locale,
                        mouse_preferences_saved(state, &saved, error.clone()),
                        tablet_preferences_saved(state, &saved, error),
                    ]);
                }
                DesktopEvent::PointerDevices {
                    request,
                    inventory,
                    error,
                } => {
                    action = receive_pointer_devices(state, request, inventory, error);
                }
                DesktopEvent::TransferMediationRequested { mediation } => {
                    action = begin_transfer_mediation(state, *mediation);
                }
                DesktopEvent::TransferMediationDelivery { request, outcome } => {
                    action = transfer_mediation_delivered(request, outcome);
                }
                DesktopEvent::TransferMediationEnded { request, .. } => {
                    end_transfer_mediation(state, request);
                }
                DesktopEvent::ServiceSocketAdopted {
                    request,
                    application_instance,
                    outcome,
                } => {
                    action = camera_socket_adopted(state, request, application_instance, outcome);
                }
                DesktopEvent::ServiceSocketRevoked { lease, .. } => {
                    action = camera_socket_revoked(state, lease);
                }
                DesktopEvent::DesktopServiceRequest {
                    request,
                    principal,
                    authenticated_relay,
                    authenticated_image,
                    source,
                    confined_network,
                    application_id,
                    application_instance,
                    origin,
                    body,
                    descriptor,
                } => {
                    let authenticated_image = authenticated_image.map(|image| *image);
                    let service =
                        crate::portal_dbus::desktop_service_relay::requested_service(&body);
                    let camera_service = service.as_deref().is_some_and(|service| {
                        matches!(
                            service,
                            seeddesk_core::camera_portal::CAMERA_SERVICE
                                | seeddesk_core::camera_portal::CAMERA_SETTINGS_SERVICE
                        )
                    });
                    let background_service = service.as_deref()
                        == Some(seeddesk_core::background_portal::BACKGROUND_SERVICE);
                    let notification_service =
                        service.as_deref() == Some(crate::notification_portal::wire::SERVICE);
                    let activation_service =
                        service.as_deref() == Some(seeddesk_core::application_activation::SERVICE);
                    let email_admission = portal_notification_service::Admission {
                        source,
                        application: application_id.clone(),
                        instance: application_instance,
                        origin: origin.clone(),
                        relay: authenticated_relay,
                        image: authenticated_image.clone(),
                    };
                    let dynamic_launcher_service =
                        service.as_deref() == Some(crate::dynamic_launcher::wire::SERVICE);
                    // An app held to no network or to its own domains makes
                    // no other program send for it, whatever service it asks.
                    let outward_refused =
                        outward::refused(confined_network.as_deref(), service.as_deref(), &body);
                    action = if outward_refused {
                        outward::notify(
                            state,
                            &application_id,
                            application_instance,
                            confined_network.as_deref(),
                            &origin,
                        );
                        outward::refusal(request, confined_network.as_deref(), service.as_deref())
                    } else if dynamic_launcher_service {
                        dynamic_launcher_service::handle(
                            state,
                            request,
                            dynamic_launcher_source::RequestFacts {
                                source,
                                application: application_id.clone(),
                                instance: application_instance,
                                origin: origin.clone(),
                                principal,
                                relay: authenticated_relay,
                                image: authenticated_image.clone(),
                            },
                            &body,
                            descriptor,
                        )
                    } else if service.as_deref()
                        == Some(crate::dynamic_launcher::invocation::SERVICE)
                    {
                        dynamic_launcher_service::frontend(state, request, &body, descriptor)
                    } else if service.as_deref()
                        == Some(crate::portal_dbus::email_compose::wire::SERVICE)
                    {
                        email_compose::service::handle(
                            state,
                            request,
                            &email_admission,
                            principal.as_ref(),
                            &body,
                            descriptor,
                        )
                    } else if service.as_deref() == Some(crate::application_handoff::SERVICE) {
                        email_compose::service::observation(
                            state,
                            request,
                            &email_admission,
                            &body,
                            descriptor,
                        )
                    } else if activation_service
                        && origin
                            .service_context
                            .contains_key(email_compose::service::CONTEXT_KEY)
                    {
                        email_compose::service::preflight(
                            state,
                            request,
                            &email_admission,
                            &body,
                            descriptor,
                        )
                    } else if activation_service {
                        portal_notification_clicks::preflight(
                            state,
                            request,
                            &portal_notification_service::Admission {
                                source,
                                application: application_id.clone(),
                                instance: application_instance,
                                origin: origin.clone(),
                                relay: authenticated_relay,
                                image: authenticated_image,
                            },
                            &body,
                            descriptor,
                        )
                    } else if notification_service {
                        portal_notification_service::handle(
                            state,
                            request,
                            portal_notification_service::Admission {
                                source,
                                application: application_id.clone(),
                                instance: application_instance,
                                origin: origin.clone(),
                                relay: authenticated_relay,
                                image: authenticated_image,
                            },
                            &body,
                            descriptor,
                        )
                    } else if background_service
                        && source == DesktopServiceRequestSource::Application
                    {
                        handle_background_service(
                            state,
                            request,
                            BackgroundServiceAdmission {
                                application_id: &application_id,
                                instance: application_instance,
                                origin: &origin,
                                principal: principal.as_ref(),
                                authenticated_relay,
                            },
                            &body,
                            descriptor,
                        )
                    } else if camera_service && source == DesktopServiceRequestSource::Application {
                        handle_camera_service(
                            state,
                            request,
                            CameraServiceAdmission {
                                application_id: &application_id,
                                instance: application_instance,
                                origin: &origin,
                                principal: principal
                                    .as_ref()
                                    .and_then(camera_verified_principal)
                                    .as_ref(),
                                authenticated_relay,
                            },
                            &body,
                            descriptor,
                        )
                    } else {
                        handle_authenticated_desktop_service_request(
                            state,
                            request,
                            source,
                            application_id,
                            application_instance,
                            origin,
                            principal.as_ref(),
                            body,
                            descriptor,
                        )
                    };
                    if service_request_is_in_use(state, application_instance) {
                        foreground_request = Some(request);
                    }
                }
                DesktopEvent::DesktopServiceSubscriptionRestored { request } => {
                    action = desktop_actions([
                        network_subscription_restored(state, request),
                        restore_mouse_buttons(state, request),
                        application_shortcut_subscription_restored(state, request),
                        activation_subscription_restored(state, request),
                        screen_reader_subscription_restored(state, request),
                        portal_notification_service::subscription_restored(state, request),
                        dynamic_launcher_service::subscription_restored(state, request),
                        desktop_access::restore(state, request),
                        dictation_subscription_restored(state, request),
                        startup_watch_restored(state, request),
                    ]);
                }
                DesktopEvent::DesktopServiceRequestClosed { request } => {
                    crate::printing_attention::request_closed(request);
                    appearance_request_closed(request);
                    close_mouse_buttons(state, request);
                    startup_watch_closed(state, request);
                    tablet_service_closed(request);
                    email_compose::service::request_closed(state, request);
                    portal_notification_service::request_closed(state, request);
                    dynamic_launcher_service::request_closed(state, request);
                    action = desktop_actions([
                        polkit_service_request_closed(state, request),
                        portal_service_request_closed(state, request),
                        opening_services::resource_request_closed(state, request),
                        camera_request_closed(state, request),
                        background_request_closed(state, request),
                        application_shortcut_request_closed(state, request),
                        desktop_access::closed(state, request),
                        activation_request_closed(state, request),
                        screen_reader_request_closed(state, request),
                        dictation_request_closed(state, request),
                    ]);
                }
                DesktopEvent::LaunchWaitsForAnswer { launch_context, .. } => {
                    launch_exited(state, launch_context);
                }
                DesktopEvent::ApplicationLaunchFailed {
                    application_id,
                    launch_context,
                    reason,
                    detail,
                } => {
                    launch_exited(state, launch_context);
                    portal_notification_clicks::launch_ended(launch_context);
                    picture_saver_ended(state, &application_id, false);
                    background_startup_launch_failed(state, launch_context, reason);
                    if application_id == FILE_EXPLORER_APPLICATION_ID {
                        file_manager::launch_failed(state, launch_context);
                    }
                    let title = catalog_applications()
                        .iter()
                        .find(|application| application.id == application_id)
                        .map(|application| application.title.clone())
                        .unwrap_or_else(|| "The application".to_owned());
                    let summary = if title.chars().count() <= 239 {
                        format!("{title} could not open")
                    } else {
                        "Application could not open".to_owned()
                    };
                    let network = match detail.as_deref() {
                        Some(said) if !said.is_empty() => format!(
                            "Its internet connection could not be set up, so SeedDesk did not start it. The network tool said: {said}"
                        ),
                        _ => "Its internet connection could not be set up, so SeedDesk did not start it."
                            .to_owned(),
                    };
                    let explanation = match reason {
                        ApplicationLaunchFailureKind::NetworkUnavailable => network.as_str(),
                        ApplicationLaunchFailureKind::UnknownApplication => {
                            "SeedDesk does not know this application."
                        }
                        ApplicationLaunchFailureKind::ProgramUnavailable => {
                            "Its program file is missing or cannot be read."
                        }
                        ApplicationLaunchFailureKind::Busy => {
                            "Too many programs are starting at once. Try again in a moment."
                        }
                        ApplicationLaunchFailureKind::PreparationFailed => {
                            "SeedDesk could not prepare a place for it to run."
                        }
                        ApplicationLaunchFailureKind::StartFailed => "SeedDesk could not start it.",
                    };
                    report_direct_notice(
                        state,
                        summary,
                        format!("{title} could not open. {explanation}"),
                        Some(application_id),
                    );
                }
                DesktopEvent::ApplicationExited {
                    application_id,
                    application_instance,
                    launch_context,
                    outcome,
                    process_role,
                    build_id,
                    incident_id,
                    occurred_unix_ms,
                    lifetime_millis,
                } => {
                    let crash_request = build_id.zip(incident_id).map(|(build_id, incident_id)| {
                        ApplicationCrashChatRequest {
                            incident_id,
                            application_id: application_id.clone(),
                            build_id,
                            process_role,
                            outcome,
                            occurred_unix_ms,
                            lifetime_millis,
                        }
                    });
                    // A launch that ended before its window showed leaves a
                    // frame with nothing to wait for.
                    launch_exited(state, launch_context);
                    update_generation_state(state, |generation| {
                        generation
                            .outward_refusals
                            .launch_ended(application_instance);
                    });
                    portal_notification_clicks::launch_ended(launch_context);
                    picture_saver_ended(
                        state,
                        &application_id,
                        matches!(
                            outcome,
                            seeddesk_core::application_crash::ApplicationExitOutcome::Success {}
                        ),
                    );
                    if application_id == FILE_EXPLORER_APPLICATION_ID {
                        file_manager::launch_failed(state, launch_context);
                    }
                    appearance_owner_exited(application_instance);
                    notification_application_exited(state, application_instance);
                    portal_notification_service::application_exited(state, application_instance);
                    action = desktop_actions([
                        stop_portal_application(state, &application_id, application_instance),
                        opening_services::resource_application_exited(
                            state,
                            &application_id,
                            application_instance,
                        ),
                        camera_instance_lost(state, application_instance),
                        background_instance_lost(state, application_instance),
                        application_shortcuts_exited(state, application_instance),
                        activation_application_exited(state, &application_id, application_instance),
                        start_application_crash_report(state, crash_request),
                    ]);
                }
                DesktopEvent::DesktopCaptureStarted { capture } => {
                    action = portal_capture_started(state, capture);
                }
                DesktopEvent::DesktopImageCaptured {
                    capture,
                    width,
                    height,
                    outcome,
                } => {
                    action = portal_image_captured(state, capture, width, height, outcome);
                }
                DesktopEvent::DragStateChanged {
                    drag,
                    active,
                    dropped_window,
                } => {
                    // Snapshot/delta is the current truth. The event identifies
                    // the ended gesture even if a newer one already began.
                    if !active {
                        update_generation_state(state, |generation| {
                            if generation
                                .drag
                                .is_some_and(|moving| moving.drag_id == Some(drag.id))
                            {
                                generation.drag = None;
                            }
                        });
                        if let Some(target) = dropped_window {
                            focus_drag_drop_target(state, target);
                        }
                    }
                }
                DesktopEvent::WindowMoveRequested {
                    window,
                    button,
                    grab_offset,
                    move_origin,
                    drag_id,
                } => {
                    let carryable = {
                        let generation = generation_state(state);
                        !generation.locked()
                            && generation.resize.is_none()
                            && !state
                                .remote_input
                                .iter()
                                .any(|input| input.window == window && !input.paused)
                    };
                    // Clients on independent pointers cannot hijack held physical buttons, and
                    // grab_offset.is_none() is required for client title-bar double-presses because
                    // an explicit grab move is positioning, not a title-bar click.
                    let paired = carryable
                        && grab_offset.is_none()
                        && answer_client_title_bar_pair(state, window, button, move_origin);
                    let current_drag = drag_id
                        .is_none_or(|id| state.active_drag.is_some_and(|drag| drag.id == id));
                    if carryable && !paired && current_drag {
                        begin_window_drag(state, window, button, grab_offset, drag_id);
                    }
                }
                DesktopEvent::WindowProbe {
                    window,
                    client_connection,
                    token,
                    outcome,
                } => {
                    note_window_probe(state, window, client_connection, token, outcome);
                }
                DesktopEvent::WindowForceQuit {
                    window,
                    client_connection,
                    outcome,
                } => {
                    note_window_force_quit(state, window, client_connection, outcome);
                }
                DesktopEvent::WindowStateRequested { window, request } => {
                    let generation = generation_state(state);
                    // A curtained desktop answers no window request, and a
                    // window the pointer is carrying or sizing is being placed
                    // by that grab until it ends.
                    let held = generation.locked()
                        || generation.drag.is_some_and(|drag| drag.window == window)
                        || generation
                            .pending_drag
                            .is_some_and(|drag| drag.window == window)
                        || generation
                            .resize
                            .is_some_and(|resize| resize.window == window);
                    if !held {
                        match request {
                            WindowStateRequest::Minimize => minimize_window(state, window),
                            WindowStateRequest::Maximize => maximize_window(state, window),
                            WindowStateRequest::Unmaximize => unmaximize_window(state, window),
                            WindowStateRequest::Fullscreen => {
                                present_window_fullscreen(state, window);
                            }
                            WindowStateRequest::Unfullscreen => {
                                unfullscreen_window(state, window);
                            }
                        }
                    }
                }
                DesktopEvent::WindowOverlayInput { overlay, input } => {
                    action = handle_window_overlay_input(state, overlay, input);
                }
                DesktopEvent::WindowArrived {
                    window,
                    desktop_initiated,
                } => {
                    handle_window_arrival(state, window, desktop_initiated);
                }
                DesktopEvent::WindowActivationRequested { window } => {
                    activate_window(state, window);
                }
                DesktopEvent::WindowAttentionRequested { window } => {
                    request_window_attention(state, window);
                    settle_window_attention(state);
                }
            }
            action = drive_shutdown(state, action);
            action = settle_automatic_display_action(state, action);
            if wakes_lock_devices {
                arm_lock_devices(state);
            }
            if keyboards_changed {
                lock_keyboards_changed(state);
            }
            action = desktop_actions([
                idle_action,
                power_action,
                stale_dialog_action,
                removable_media_action,
                transfer_action,
                color_before,
                settle_color(state, 0),
                poll_trash_helpers(state, shortcut_elapsed),
                settle_application_shortcuts(state, shortcut_elapsed, shortcut_reset),
                settle_keyboard(state),
                settle_clipboard_history(state),
                settle_input_method(state),
                settle_onscreen_keyboard(state),
                settle_activation(state),
                desktop_access::settle(state),
                close_arrived_question_windows(state),
                action,
                drive_lock_devices(state),
            ]);
            action = drive_chip_close(state, action);
            action = hold_window_closes(state, action);
            let menu_action = poll_pending_menu_activation(state);
            let menu_changed = menu_action != DesktopAction::None;
            action = desktop_actions([
                settle_launches(state),
                action,
                menu_action,
                portal_wallpaper::poll(state),
                answer_held_appearance_polls(state),
                start_appearance_crash_report(state),
            ]);
            portal_notification_clicks::poll(state);
            action = desktop_actions([
                action,
                poll_transfer_mediations(state),
                poll_chooser_walks(state),
                resource_open::poll_resource_open_walks(state),
                portal_notification_service::poll(state),
                dynamic_launcher_service::poll(state),
                email_compose::service::poll(state),
            ]);
            let question_action = advance_portal_questions(state);
            let question_changed = question_action.is_some();
            if let Some(question_action) = question_action {
                action = desktop_actions([action, question_action]);
            }
            action = desktop_actions([
                observe_camera_backend(state),
                settle_camera_activity(state),
                settle_background(state),
                settle_startup_tool_answers(state),
                action,
            ]);
            tag_application_launches(state, &mut action);
            background_startup_launch_registered(state, &action);
            if let Some(request) = foreground_request {
                remember_service_launches(state, request, &action);
            }
            if question_changed {
                remember_promoted_question_launches(state, &action, foreground_request);
            }
            let (printing_changed, printing_action) = poll_printing_attention(state);
            action = desktop_actions([action, printing_action]);
            poll_fingerprint_invitation(state);
            // Compose immediately even on Clock if a held still frame changed; next request's
            // validate_snip_state requires held frames to match.
            if !defer_scene_to_frame_statistics
                || locked_by_idle
                || menu_changed
                || question_changed
                || printing_changed
                || held_still(&generation_state(state)) != state.appearance.held_desktop_frame
            {
                refresh_locale(state);
                refresh_scene_for_request(state, held);
            }
            if let Some(observation) = layout_observation {
                action = desktop_actions([
                    action,
                    settle_keyboard_layout_memory(state, observation, layout_feedback),
                ]);
            }
            withdraw_cursor_from_capture(state, &action);
            settle_state_in_place(state, held);
            action = desktop_actions([
                action,
                settle_onscreen_keyboard_region(state),
                settle_shell_text_input(state),
                publish_mouse_buttons(state),
            ]);
            action = track_window_closes(state, action);
            settle_window_recovery(state);
            settle_magnification(state);
            record_validated_state(state);
            Ok(StateReply::Updated { action })
        }
    }
}

/// Hides the cursor during capture with a 1px near-transparent cursor because the broker rejects
/// states with no cursor.
pub(super) fn withdraw_cursor_from_capture(state: &mut DesktopState, action: &DesktopAction) {
    if !captures_the_screen(action) {
        return;
    }
    invalidate_scene_refresh_cache();
    let grid = OutputGrid::under(state, state.pointer);
    let pixel = device_pixel_scene_units(1, grid.scale_percent);
    state.appearance.cursor = vec![CursorSpan {
        dx: 0,
        dy: 0,
        width: pixel,
        height: pixel,
        rgba: HIDDEN_CURSOR_RGBA,
    }];
}

/// Returns (action, consumed): consumed=true stops the focused app from seeing the key.
/// broker_owned keys (reload/VT escapes) are already handled by the broker and delivered read-only
/// for keyboard state tracking.
pub(super) fn handle_key(
    state: &mut DesktopState,
    key: KeyPress,
    repeat: Option<KeyRepeatSchedule>,
) -> (DesktopAction, bool) {
    with_key_snapshot(state, key, |state| {
        with_source_gestures(state, |state| handle_key_policy(state, key, repeat, false))
    })
}

pub(super) fn handle_key_policy(
    state: &mut DesktopState,
    key: KeyPress,
    repeat: Option<KeyRepeatSchedule>,
    client_destination: bool,
) -> (DesktopAction, bool) {
    if key.state == ShortcutKeyState::Pressed && !client_destination && !key.remote {
        note_desktop_keyboard_action();
    }
    // Letting go of the hold-to-talk key finishes listening wherever the
    // release goes on to, and changes nothing else about it.
    if key.state == ShortcutKeyState::Released {
        if let Some(finished) = dictation_key_released(state, key.evdev_code) {
            let (action, consumed) = handle_key_policy(state, key, repeat, client_destination);
            return (desktop_actions([finished, action]), consumed);
        }
    }
    let route = InteractionRoute::of(state);
    if let Some(answer) = answer_power_button(state, key) {
        return answer;
    }
    if key.remote && route.local_only() {
        return (DesktopAction::None, true);
    }
    // Modifiers describe the seat even when an ordinary stroke is rejected.
    // Pending holds must retire if that effective context changes meanwhile.
    track_held_modifiers(key);
    // A bounce of the finger is no key at all: it starts no repeat and is
    // told to nobody.
    if !key.remote && virtual_key_source().is_none() && bounced(state, &key) {
        return (DesktopAction::None, true);
    }
    // Both observers see every stroke, even when the other surface absorbs it.
    let question_shielded = question_shield_key(state, &key);
    let authentication_shielded = polkit_shield_key(state, &key);
    if question_shielded || authentication_shielded {
        return (DesktopAction::None, true);
    }
    if !key.remote && virtual_key_source().is_none() && !color_claims_keyboard(state) {
        if let Some(answer) = slow_key(state, &key, repeat) {
            return answer;
        }
    }
    let accepted = accepted_local_key(key);
    let (action, consumed) = handle_accepted_key(state, key, repeat, client_destination);
    // A key the focused app is given while it waits for its question goes
    // unanswered; the desktop says why.
    if !consumed && key.state == ShortcutKeyState::Pressed && !key.broker_owned {
        remind_waiting_question_typed(state);
    }
    (desktop_actions([accepted, action]), consumed)
}

fn handle_accepted_key(
    state: &mut DesktopState,
    key: KeyPress,
    repeat: Option<KeyRepeatSchedule>,
    client_destination: bool,
) -> (DesktopAction, bool) {
    // A slow-key acceptance may arrive after the previous question closed.
    if question_shield_key(state, &key) {
        return (DesktopAction::None, true);
    }
    let modifiers = key.modifiers;
    let route = InteractionRoute::of(state);
    let declaration = effective_shortcut_declaration(state, key);
    let fixed = declaration.map(|declaration| declaration.action);
    if !key.remote && virtual_key_source().is_none() && !color_claims_keyboard(state) {
        if let Some(answer) = mouse_key(state, &key) {
            return answer;
        }
    }
    // Must run before shortcut dispatch on all local keys (including broker_owned) so any other
    // press/release stops active repeats and pointer-press modifiers reflect the latest key.
    if !key.remote && virtual_key_source().is_none() {
        track_held_key(key);
    }
    // The screen reader's switch is answered from wherever the desktop is,
    // the lock screen included: someone who cannot see the screen turns the
    // reader on in order to unlock it.
    if !key.broker_owned && is_screen_reader_switch(&key) {
        super_tapped(state, key);
        if key.state != ShortcutKeyState::Pressed {
            return (DesktopAction::None, true);
        }
        return (toggle_screen_reader(state), true);
    }
    // Magnification answers from wherever the desktop is too, for the same
    // reason.
    if !key.broker_owned {
        if let Some(
            shortcut @ (FixedShortcut::ZoomToggle | FixedShortcut::ZoomIn | FixedShortcut::ZoomOut),
        ) = fixed
        {
            super_tapped(state, key);
            if key.state == ShortcutKeyState::Pressed {
                apply_zoom_shortcut(state, shortcut);
            }
            return (DesktopAction::None, true);
        }
    }
    // A key the screen reader took for one of its own commands reaches
    // nothing else, the desktop's own shortcuts included.
    if screen_reader_takes_key(state, &key) {
        super_tapped(state, key);
        return (DesktopAction::None, true);
    }
    if !key.broker_owned && !color_claims_keyboard(state) && is_focus_bar_key(&key) {
        super_tapped(state, key);
        if key.state == ShortcutKeyState::Pressed {
            begin_shell_focus(state);
        }
        return (DesktopAction::None, true);
    }
    if !key.broker_owned && !client_destination && !color_claims_keyboard(state) {
        if let Some(answered) = handle_shell_focus_key(state, key) {
            return answered;
        }
    }
    let shortcut_already_down = track_application_shortcut_key(state, key);
    if shortcut_already_down
        && key.state == ShortcutKeyState::Pressed
        && fixed.is_some_and(|action| {
            action.once_per_press()
                && shortcut_declarations()
                    .iter()
                    .any(|d| d.editable && d.action == action)
        })
    {
        return (DesktopAction::None, true);
    }
    // Volume keys bypass the lock screen and modal routing because audio level is already audible
    // in the room and needs immediate control when walking away.
    if let Some(answered) = handle_volume_key(state, key, repeat) {
        // Any key that is not a Super ends the tap a held Super may have
        // begun. Every other key has that measured for it below; this one is
        // answered in front of that, so it says so itself.
        super_tapped(state, key);
        return answered;
    }
    // Media keys bypass the lock screen and modal routing; browsers ignore raw media keys and rely
    // on the media host call anyway.
    if let Some(answered) = handle_media_key(key) {
        super_tapped(state, key);
        return answered;
    }
    // Microphone mute bypasses the lock screen and modal routing because it controls machine
    // hardware rather than the focused client.
    if key.evdev_code == MICROPHONE_MUTE_EVDEV_CODE && !key.broker_owned {
        super_tapped(state, key);
        if key.state != ShortcutKeyState::Pressed {
            return (DesktopAction::None, true);
        }
        return (handle_microphone_mute_key(state), true);
    }
    // Super+Escape (PowerOff) bypasses lock, modals, menus, and (when set to immediate power-off)
    // inhibitors so emergency shutdown always works; even set to ask/nothing it is consumed so
    // Escape never leaks to apps.
    if !key.broker_owned
        && key.state == ShortcutKeyState::Pressed
        && fixed == Some(FixedShortcut::PowerOff)
    {
        // Answered before the lock-screen route, so call super_tapped here so holding Super for
        // PowerOff is not misread as a standalone Menu tap.
        super_tapped(state, key);
        return (answer_shutdown_shortcut(state, route.keyboard()), true);
    }
    if key.state == ShortcutKeyState::Pressed && !key.broker_owned {
        match key.evdev_code {
            code if is_keyboard_brightness_key(code) => {
                return (
                    refresh_power_brightness(
                        state,
                        seeddesk_core::desktop_protocol::BrightnessKind::Keyboard,
                    ),
                    true,
                );
            }
            BRIGHTNESS_DOWN_EVDEV_CODE | BRIGHTNESS_UP_EVDEV_CODE => {
                let action = change_brightness(state, key.evdev_code == BRIGHTNESS_UP_EVDEV_CODE);
                // One overlay, set back to its full time by every further
                // press, so holding the key walks one panel up and down
                // instead of stacking a notification per step.
                show_brightness(state, &action);
                return (action, true);
            }
            _ => {}
        }
    }
    // These ordinary modal owners keep navigation but permit the existing
    // lock shortcut. Inspection additionally completes its outstanding reply.
    if !key.broker_owned
        && key.state == ShortcutKeyState::Pressed
        && fixed == Some(FixedShortcut::Lock)
        && matches!(
            route.keyboard(),
            InteractionOwner::Print
                | InteractionOwner::PortalConsent
                | InteractionOwner::WidgetPicker
                | InteractionOwner::ShortcutPrompt
        )
    {
        super_tapped(state, key);
        let inspection = if route.keyboard() == InteractionOwner::WidgetPicker {
            finish_widget_picker(state, false)
        } else {
            DesktopAction::None
        };
        let lock = lock_desktop(state);
        return (desktop_actions([inspection, lock]), true);
    }
    // Swallow new local presses while appearance::settling() to avoid misdirected clicks on
    // replaced layouts; releases, broker_owned escapes, and machine keys above pass through.
    if seeddesk_ui::appearance::settling()
        && key.state == ShortcutKeyState::Pressed
        && !key.broker_owned
        && !key.modifiers.logo
    {
        return (DesktopAction::None, true);
    }
    if let Some(answer) = keyboard_capture_key(
        state,
        key,
        !key.remote,
        fixed.is_some_and(|action| {
            shortcut_capture_disposition(action) == CaptureDisposition::HostRequired
        }),
    ) {
        return answer;
    }
    let application_answer = if client_destination {
        application_shortcut_key_for_destination(state, key, shortcut_already_down, true)
    } else {
        application_shortcut_key(state, key, shortcut_already_down)
    };
    if let Some(answer) = application_answer {
        return answer;
    }
    // Lock screen owns the entire keyboard and returns before super_tapped or switcher handling;
    // locking terminates both and nothing behind the curtain may start one.
    if route.keyboard() == InteractionOwner::Lock {
        hold_key_for_repeat(RepeatPlace::LockScreen, key, repeat);
        return handle_lock_key(state, key);
    }
    // The shell's text selection, made by the press that went before, has
    // Ctrl+C ahead of whatever holds the keyboard.
    if let Some(answer) = shown_text::key(key) {
        return answer;
    }
    if route.keyboard() == InteractionOwner::DisplayConfirmation
        && fixed != Some(FixedShortcut::Lock)
    {
        return handle_display_confirmation_key(state, key);
    }
    if route.keyboard() == InteractionOwner::Authentication {
        if generation_state(state)
            .authentication
            .as_ref()
            .is_some_and(|prompt| polkit_settle_wait(prompt).is_none())
        {
            hold_key_for_repeat(RepeatPlace::Authentication, key, repeat);
        }
        return handle_polkit_key(state, key)
            .expect("the authentication prompt was present immediately above");
    }
    // Initial ShutdownConfirmation owns the keyboard modally, whereas the running shutdown
    // transaction must not so clients' save/discard dialogs keep normal focus.
    if route.keyboard() == InteractionOwner::ShutdownConfirmation {
        return handle_shutdown_confirmation_key(state, key);
    }
    // Standalone Super tap opens the Menu, which cannot be distinguished from a Super-modified
    // chord until release, so super_tapped must inspect every key before downstream dispatch.
    let tapped = super_tapped(state, key);
    // Check !modifiers.alt before broker_owned so releasing either Alt (even on broker-owned
    // events) closes the switcher.
    if switcher_state(state).is_some() && !modifiers.alt && switcher_source_is_current() {
        close_switcher(state, SwitcherEnd::Switch);
    }
    // broker_owned keys are notification-only here (already acted upon by the broker); returning
    // false after state tracking prevents double-handling shortcuts.
    if key.broker_owned {
        return (DesktopAction::None, false);
    }
    if color_claims_keyboard(state) {
        let pressed = key.state == ShortcutKeyState::Pressed;
        // Target-scoped WindowOverlayInput is handled separately and cannot
        // approve a color through this dispatcher.
        return (
            color_key(
                state,
                key,
                key.physical_modifiers.is_some() && virtual_key_source().is_none(),
            ),
            pressed,
        );
    }
    if key.state != ShortcutKeyState::Pressed {
        if tapped {
            toggle_menu(state);
        }
        // Never swallow key releases; clients saw the press and would otherwise think the key is
        // stuck held.
        return (DesktopAction::None, false);
    }
    if !client_destination {
        if route.keyboard() == InteractionOwner::Print {
            return (print_key(state, &key), true);
        }
        if route.keyboard() == InteractionOwner::PortalConsent {
            if let Some(action) = portal_wallpaper::consent_key(state, &key) {
                return (action, true);
            }
            if camera_consent_shown(state) {
                return (camera_consent_key(state, &key), true);
            }
            if background_consent_shown(state) {
                return (background_consent_key(state, &key), true);
            }
            if launcher_consent_shown(state) {
                if launcher_name_field(state).is_some() {
                    hold_key_for_repeat(RepeatPlace::Launcher, key, repeat);
                }
                return (launcher_consent_key(state, key), true);
            }
            // Return alone grants nothing; permission requires clicking Allow or Enter held on the
            // focus ring.
            let action = match key.evdev_code {
                ESCAPE_EVDEV_CODE => cancel_portal_picker(state),
                UP_EVDEV_CODE | PAGE_UP_EVDEV_CODE => {
                    step_portal_picker(state, false);
                    DesktopAction::None
                }
                DOWN_EVDEV_CODE | PAGE_DOWN_EVDEV_CODE => {
                    step_portal_picker(state, true);
                    DesktopAction::None
                }
                _ => DesktopAction::None,
            };
            return (action, true);
        }
        if route.keyboard() == InteractionOwner::WidgetPicker {
            return (handle_widget_picker_key(state, key.evdev_code), true);
        }
        if !generation_state(state).media_warnings.is_empty() && key.evdev_code == ESCAPE_EVDEV_CODE
        {
            update_generation_state(state, |generation| {
                generation.media_warnings.remove(0);
                generation.media_warning_press = None;
            });
            return (DesktopAction::None, true);
        }
        // The snipping tool owns every key while it stands. Its handler decides
        // which keys mean something; the rest are swallowed.
        if route.keyboard() == InteractionOwner::Snip {
            let snip = snip_state(state).expect("the route owns the snipping tool");
            return (handle_snip_key(state, &snip, key), true);
        }
        if let Some(answer) = time_settings_key(state, key).or_else(|| calendar_key(state, key)) {
            return answer;
        }
        // Resize mode answers the arrows, Tab, Return and Escape while it
        // stands; every other key ends it and travels on.
        if let Some(answer) = handle_keyboard_resize_key(state, key, repeat, fixed) {
            return answer;
        }

        // The center is not a focus-taking window, but its navigation keys belong
        // to its own newest-first list while it stands. Other keys and desktop
        // shortcuts remain available to the focused application and shell.
        if let Some(answered) = handle_tray_overflow_key(state, key) {
            return answered;
        }
        if let Some(answered) = handle_notification_detail_key(state, key) {
            return answered;
        }
        if let Some(answered) = handle_notification_center_key(state, key) {
            return answered;
        }
        // Grid rename editing intercepts editing keys before shortcuts, while letting unhandled
        // keys fall through so desktop shortcuts still work during rename.
        if let Some(answered) = manual_shell_text_key(state, key) {
            return answered;
        }
        if virtual_key_source().is_none() && shell_engine_takes_key(state, &key) {
            return (DesktopAction::None, false);
        }
        if desktop_rename_has_keys(state) {
            if let Some(answered) = handle_desktop_rename_key(state, key) {
                // A field where a held key erases one character is a broken field.
                hold_key_for_repeat(RepeatPlace::Rename, key, repeat);
                return answered;
            }
        }
        // Desktop menu handles arrows/Return/Escape; any other key dismisses it and falls through
        // so shortcuts pressed over an open menu still execute.
        if desktop_menu_state(state).is_some() {
            if let Some(answered) = handle_desktop_menu_key(state, key) {
                return answered;
            }
            update_generation_state(state, |generation| generation.desktop_menu = None);
        }
        if bar_menu_state(state).is_some() {
            if let Some(answered) = handle_bar_menu_key(state, key) {
                return answered;
            }
            update_generation_state(state, |generation| generation.bar_menu = None);
        }
        if status_menu_state(state).is_some() {
            if let Some(answered) = handle_status_menu_key(state, key) {
                return answered;
            }
            update_generation_state(state, |generation| generation.status_menu = None);
        }
        // Start menu intercepts text-editing and list-navigation keys before shortcuts, while
        // unhandled keys (such as reload escape or Alt+Tab) still fall through.
        if open_menu_output(state).is_some() {
            if let Some(answered) = handle_start_menu_key(state, key) {
                // Only keys consumed by the Start menu repeat (so held backspace/arrows work);
                // desktop shortcuts below intentionally do not repeat when held.
                hold_key_for_repeat(RepeatPlace::Menu, key, repeat);
                return answered;
            }
        }
        // Escape dismisses an active autoscroll gesture and is consumed without forwarding, because
        // the scrolled client never saw the gesture begin.
        if key.evdev_code == ESCAPE_EVDEV_CODE
            && key.state == ShortcutKeyState::Pressed
            && !key.broker_owned
            && escape_autoscroll(state)
        {
            return (DesktopAction::None, true);
        }
        if tray_menu_state().is_some() && key.evdev_code == ESCAPE_EVDEV_CODE {
            set_tray_menu(None);
            return (DesktopAction::None, true);
        }
        if generation_state(state).warning_window.is_some() && key.evdev_code == ESCAPE_EVDEV_CODE {
            update_generation_state(state, |generation| generation.warning_window = None);
            return (DesktopAction::None, true);
        }
    }
    if let Some(answer) = desktop_launch_shortcut(state, key, shortcut_already_down) {
        return answer;
    }
    if let Some(answer) = desktop_action_shortcut(state, key, shortcut_already_down) {
        return answer;
    }
    // Desktop shortcuts use the declaration's catalog action even when rebound, always consume the
    // key even with no target window/menu, and yield to modal capture/inspection tools while
    // closing ordinary menus.
    if matches!(
        fixed,
        Some(
            FixedShortcut::Desktop
                | FixedShortcut::MoveDesktop
                | FixedShortcut::Arrange
                | FixedShortcut::FocusDirection
                | FixedShortcut::SwapDirection
                | FixedShortcut::Resize
                | FixedShortcut::Float
                | FixedShortcut::Scratchpad
                | FixedShortcut::ScratchpadSend
                | FixedShortcut::TabGroup
                | FixedShortcut::NextTab
                | FixedShortcut::Arrangement
                | FixedShortcut::Bar
                | FixedShortcut::ClipboardHistory
                | FixedShortcut::Emoji
                | FixedShortcut::ShortcutSheet
                | FixedShortcut::CameraInset
                | FixedShortcut::CameraSmaller
                | FixedShortcut::CameraLarger
        )
    ) {
        if let Some(command) = declaration.and_then(|declaration| builtin_command(&declaration.id))
        {
            // A bar position is the desktop's whether or not a place stands
            // there, exactly as the launches below are: a strip of three
            // programs must not type a 5 into whatever holds the keyboard.
            return (run_desktop_command(state, command, None), true);
        }
    }
    // Super+Space turns typing through the chosen input method on and off.
    // The combination is the desktop's whether or not one was chosen, so the
    // focused application never types a space it was not meant to.
    if fixed == Some(FixedShortcut::InputMethod) {
        toggle_input_method(state);
        return (DesktopAction::None, true);
    }
    // Consumed even when dictation is disabled so 'h' never leaks to apps; key release for held
    // Super+H is handled in handle_key_policy.
    if matches!(
        fixed,
        Some(FixedShortcut::DictationHold | FixedShortcut::DictationToggle)
    ) {
        if shortcut_already_down {
            return (DesktopAction::None, true);
        }
        let hold = (fixed == Some(FixedShortcut::DictationHold)).then_some(key.evdev_code);
        return (dictation_shortcut(state, hold), true);
    }
    // Switcher only consumes Tab/Shift-Tab and lets all other keys reach the focused client so an
    // open switcher cannot wedge keyboard input.
    if fixed == Some(FixedShortcut::Switcher) {
        step_switcher(state, modifiers.shift);
        if modifiers.ctrl {
            let outgoing = state.focused_window;
            update_generation_state(state, |generation| {
                if let Some(switcher) = &mut generation.switcher {
                    switcher.retain_window = outgoing;
                }
            });
            if switcher_state(state).is_some() {
                if let Some(window) = state
                    .windows
                    .iter_mut()
                    .find(|window| Some(window.id) == outgoing)
                {
                    window.presentation.retain_focus =
                        window.mapped && window.presentation.shown && window.client_connection != 0;
                }
            }
        }
        return (DesktopAction::None, true);
    }
    if switcher_state(state).is_some() && key.evdev_code == ESCAPE_EVDEV_CODE {
        close_switcher(state, SwitcherEnd::Cancel);
        return (DesktopAction::None, true);
    }
    // Alt+F4 requests close cooperatively so apps can show unsaved-work prompts; extra modifiers
    // (Shift/Ctrl/Super) are excluded so clients keep their own F4 bindings.
    if fixed == Some(FixedShortcut::Close) {
        // Consumed even when no window is open to close so F4 never leaks to the focused app.
        let asked = window_to_close(state).map_or(DesktopAction::None, |window| {
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            }
        });
        return (asked, true);
    }
    // Ctrl+Shift+Escape launches the task manager directly (bypassing menus in case the shell is
    // unresponsive); exact modifiers prevent colliding with Super+Escape or app Escape chords.
    if fixed == Some(FixedShortcut::TaskManager) {
        // Consumed even when the task manager is absent from the catalog or no output exists, so
        // Escape never leaks to clients.
        return (launch_task_manager(state), true);
    }
    if fixed == Some(FixedShortcut::Lock) {
        let recording = stop_recording(state);
        return (desktop_actions([recording, lock_desktop(state)]), true);
    }
    if matches!(
        fixed,
        Some(FixedShortcut::Terminal | FixedShortcut::Files | FixedShortcut::Mutator)
    ) {
        // Super+Q opens SeedTerm from the repository catalog. As with every
        // catalog shortcut, its own manifest supplies the size and removing it
        // from a generation leaves the combination consumed but opens nothing.
        if fixed == Some(FixedShortcut::Terminal) {
            return (launch_seedterm(state), true);
        }
        if fixed == Some(FixedShortcut::Files) {
            return (launch_file_explorer(state), true);
        }
        let application = match fixed {
            Some(FixedShortcut::Mutator) => {
                Some((MUTATOR_APPLICATION_ID, MUTATOR_WIDTH, MUTATOR_HEIGHT))
            }
            _ => None,
        };
        if let Some((application_id, width, height)) = application {
            let launched =
                application_placement(state.pointer, &sized_outputs(state), width, height)
                    .map_or(DesktopAction::None, |rectangle| {
                        launch_registered_application(application_id, rectangle)
                    });
            return (launched, true);
        }
    }
    if fixed == Some(FixedShortcut::DropdownTerminal) {
        return (toggle_dropdown_terminal(state), true);
    }
    // Print alone opens the snipping tool. Held together with a modifier it
    // stays the application's own key, because a client may well have its own
    // meaning for it.
    if fixed == Some(FixedShortcut::Print) {
        // While a recording runs, the key that started it is the key that
        // stops it: the tool closed itself to stay out of the recording, so
        // Print is the only thing left holding the two ends of it together.
        if generation_state(state).recording.is_some() {
            return (stop_recording(state), true);
        }
        return (open_snip(state), true);
    }
    (DesktopAction::None, false)
}

pub(super) fn handle_shutdown_confirmation_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> (DesktopAction, bool) {
    if key.broker_owned || key.state != ShortcutKeyState::Pressed {
        return (DesktopAction::None, false);
    }
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => {
            cancel_shutdown_confirmation(state);
            (DesktopAction::None, true)
        }
        LEFT_EVDEV_CODE | RIGHT_EVDEV_CODE | UP_EVDEV_CODE | DOWN_EVDEV_CODE | TAB_EVDEV_CODE => {
            update_generation_state(state, |generation| {
                if let Some(ShutdownState::Confirmation(confirmation)) =
                    generation.shutdown.as_mut()
                {
                    confirmation.choice = match confirmation.choice {
                        ShutdownConfirmationChoice::Cancel => ShutdownConfirmationChoice::ShutDown,
                        ShutdownConfirmationChoice::ShutDown => ShutdownConfirmationChoice::Cancel,
                    };
                }
            });
            (DesktopAction::None, true)
        }
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE | SPACE_EVDEV_CODE => {
            match generation_state(state).shutdown {
                Some(ShutdownState::Confirmation(ShutdownConfirmation {
                    choice: ShutdownConfirmationChoice::ShutDown,
                    ..
                })) => confirm_shutdown(state),
                Some(ShutdownState::Confirmation(_)) => cancel_shutdown_confirmation(state),
                _ => {}
            }
            (DesktopAction::None, true)
        }
        _ => (DesktopAction::None, true),
    }
}

/// Alt+F4 targets the highlighted switcher entry without closing the switcher (settle_switcher
/// removes it only if the client actually closes); minimized entries can also be closed directly.
pub(super) fn window_to_close(state: &DesktopState) -> Option<u64> {
    match switcher_state(state) {
        Some(switcher) => switcher.order.get(switcher.index).copied(),
        None => state.focused_window,
    }
}

// sound runs on a background thread never awaited by frames; the volume OSD renders the state
// recorded from key presses rather than querying the server during composition so frame composition
// stays pure.

/// Cap key-driven volume at 100% to avoid software distortion on hold, while preserving any higher
/// level set directly in the sound server without clamping it down.
pub(super) const MAX_VOLUME_PERCENT: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VolumeKey {
    Raise,
    Lower,
    Mute,
}

pub(super) fn volume_key(evdev_code: u32) -> Option<VolumeKey> {
    match evdev_code {
        VOLUME_UP_EVDEV_CODE => Some(VolumeKey::Raise),
        VOLUME_DOWN_EVDEV_CODE => Some(VolumeKey::Lower),
        MUTE_EVDEV_CODE => Some(VolumeKey::Mute),
        _ => None,
    }
}

/// Consumed even before a sound server starts so volume keys never leak into the focused
/// application.
pub(super) fn handle_volume_key(
    state: &mut DesktopState,
    key: KeyPress,
    repeat: Option<KeyRepeatSchedule>,
) -> Option<(DesktopAction, bool)> {
    let asked = volume_key(key.evdev_code)?;
    // A key the broker has taken has been answered already, and a key being
    // let go has nothing left to do: the press it belongs to was answered when
    // it went down, and `track_held_key` has already ended its repeat.
    if key.broker_owned || key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, false));
    }
    let Some(now) = sound::reading() else {
        // Without a sound reading, return early without arming key repeat (avoiding 40 Hz wake-ups
        // on no-op) while still consuming the key.
        return Some((DesktopAction::None, true));
    };
    let wanted = match asked {
        // Raising unmutes automatically, whereas lowering keeps the muted state intact so unmuting
        // later restores the lowered level.
        VolumeKey::Raise => sound::ask_for(raised_volume(now.percent), false),
        VolumeKey::Lower => sound::ask_for(lowered_volume(now.percent), now.muted),
        VolumeKey::Mute => sound::ask_for(now.percent, !now.muted),
    };
    if let Some(reading) = wanted {
        if !reading.muted
            && reading.percent > 0
            && (reading.percent != now.percent || reading.muted != now.muted)
        {
            crate::cue::play_event(crate::cue::Event::VolumeStep);
            react_to(Happening::Volume, None);
        }
        show_the_volume(state, reading);
    }
    // Rely on key_repeats to allow repeat only for Raise/Lower and not Mute, preventing held Mute
    // from toggling repeatedly.
    hold_key_for_repeat(RepeatPlace::Volume, key, repeat);
    Some((DesktopAction::None, true))
}

pub(super) fn media_key(evdev_code: u32) -> Option<media::Transport> {
    match evdev_code {
        PLAY_PAUSE_EVDEV_CODE => Some(media::Transport::PlayPause),
        PLAY_EVDEV_CODE | PLAY_CD_EVDEV_CODE => Some(media::Transport::Play),
        PAUSE_CD_EVDEV_CODE => Some(media::Transport::Pause),
        STOP_CD_EVDEV_CODE => Some(media::Transport::Stop),
        NEXT_SONG_EVDEV_CODE => Some(media::Transport::Next),
        PREVIOUS_SONG_EVDEV_CODE => Some(media::Transport::Previous),
        _ => None,
    }
}

/// Consumed even when no media player is running; intentionally shows no OSD and dispatches
/// asynchronously to media without waiting.
pub(super) fn handle_media_key(key: KeyPress) -> Option<(DesktopAction, bool)> {
    let asked = media_key(key.evdev_code)?;
    if key.broker_owned || key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, false));
    }
    media::ask_for(asked);
    Some((DesktopAction::None, true))
}

/// The next volume up from `percent`: the first multiple of the step above it,
/// and never past the ceiling — or, on a machine already above the ceiling,
/// exactly where it is, because a key that raises must never lower.
pub(super) fn raised_volume(percent: u32) -> u32 {
    let next = (percent / VOLUME_STEP_PERCENT + 1) * VOLUME_STEP_PERCENT;
    if next > MAX_VOLUME_PERCENT {
        percent.max(MAX_VOLUME_PERCENT)
    } else {
        next
    }
}

pub(super) fn lowered_volume(percent: u32) -> u32 {
    percent.saturating_sub(1) / VOLUME_STEP_PERCENT * VOLUME_STEP_PERCENT
}

/// Place the volume OSD on the pointer's output (the best proxy for user attention), and no-op the
/// OSD when outputs are empty without dropping the volume change.
pub(super) fn show_the_volume(state: &mut DesktopState, reading: sound::Reading) {
    if state.outputs.is_empty() {
        return;
    }
    let output = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0);
    update_generation_state(state, |generation| {
        generation.volume = Some(VolumeNotice {
            output,
            percent: reading.percent,
            muted: reading.muted,
            remaining_micros: VOLUME_NOTICE_MICROS,
        });
    });
}

pub(super) fn advance_volume_notice(state: &mut DesktopState, elapsed_micros: u64) {
    let Some(notice) = generation_state(state).volume else {
        return;
    };
    let left = notice.remaining_micros.saturating_sub(elapsed_micros);
    update_generation_state(state, |generation| {
        generation.volume = (left > 0).then_some(VolumeNotice {
            remaining_micros: left,
            ..notice
        });
    });
}

/// Asks to be woken while the volume panel still has time to stand, so that it
/// leaves the screen on its own rather than at whatever the next event
/// happens to be.
pub(super) fn settle_volume_notice(state: &mut DesktopState) {
    if let Some(notice) = generation_state(state).volume {
        request_wake(state, notice.remaining_micros.max(MIN_DESKTOP_WAKE_MICROS));
    }
}

// A lost source has no remaining release edge. Retire every shell gesture
// which could otherwise follow motion from a different source.
fn retire_input_gestures(state: &mut DesktopState) {
    update_generation_state(state, |generation| {
        generation.drag = None;
        generation.pending_drag = None;
        generation.resize = None;
        generation.bar_drag = None;
        generation.super_tap = false;
        generation.switcher = None;
        if let Some(settings) = generation.settings.as_mut() {
            settings.drag = None;
            settings.scale_drag = None;
        }
        if let Some(snip) = generation.snip.as_mut() {
            snip.drag = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_is_encoded_unchanged_in_memory_no_core_dump_contains() {
        let typed = DesktopAction::Batch {
            actions: vec![
                DesktopAction::None,
                DesktopAction::RespondSession {
                    attempt: 3,
                    prompt: 1,
                    response: SessionResponse::copy_of("kept-out-of-cores").unwrap(),
                },
            ],
        };
        let answers = [
            WireResponse::Updated {
                changes: DesktopChanges::default(),
                action: typed,
                samples: Vec::new(),
                theme: None,
            },
            WireResponse::Rejected {
                reason: "fixture refusal".to_owned(),
            },
        ];
        for answer in answers {
            let encoded = encode_answer(&answer).unwrap();
            let mut expected = serde_json::to_vec(&answer).unwrap();
            expected.push(b'\n');
            assert_eq!(&encoded[..], &expected[..]);
            assert!(seeddesk_core::authentication::excluded_from_core_dumps(
                encoded.as_ptr()
            ));
            assert!(seeddesk_core::authentication::excluded_from_core_dumps(
                &encoded[encoded.len() - 1]
            ));
        }
    }

    fn photo(width: u32, height: u32) -> Arc<RasterImage> {
        let pixels: Arc<[u8]> = vec![9_u8; width as usize * height as usize * 4].into();
        Arc::new(RasterImage {
            id: raster_image_identity(width, height, &pixels),
            width,
            height,
            pixels,
        })
    }

    fn curtain(index: i32) -> SolidSceneElement {
        SolidSceneElement {
            rectangle: SceneRect::from_logical(Rect {
                x: index,
                y: 0,
                width: 1,
                height: 1,
            }),
            rgba: [0, 0, 0, 255],
            pointer_opaque: true,
        }
    }

    /// Typing password dots adds solid elements before the background raster and shifts its 40-byte
    /// solid-list index; the raster splice cache must tolerate that shift instead of re-serializing
    /// and revalidating full photo pixels on every keystroke.
    #[test]
    fn a_picture_behind_a_password_field_travels_once_however_much_is_typed() {
        let image = photo(64, 64);
        let placement = |solids_before: u32| RasterSceneElement {
            solid_elements_before: solids_before,
            rectangle: SceneRect::from_logical(Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            }),
            image: Arc::clone(&image),
            pointer_opaque: false,
        };
        let mut remembered = None;
        let mut identity = 0;
        let mut carried_pixels = Vec::new();
        for typed in 0..6_u32 {
            let solids: Vec<_> = (0..=typed as i32).map(curtain).collect();
            let rasters = vec![placement(typed + 1)];
            let composed = composition_identity(&solids, &rasters);
            let (mut carried_solids, mut carried_rasters) = (solids, rasters);
            settle_composition(
                &mut carried_solids,
                &mut carried_rasters,
                composed,
                identity,
                &mut remembered,
            );
            identity = composed;
            carried_pixels.push(
                carried_rasters
                    .iter()
                    .map(|element| element.image.pixels.len())
                    .sum::<usize>(),
            );
        }
        assert_eq!(
            carried_pixels[0],
            image.pixels.len(),
            "the first composition carrying this picture carries all of it"
        );
        assert!(
            carried_pixels[1..].iter().all(|bytes| *bytes == 0),
            "every later keystroke carried the picture again: {carried_pixels:?}"
        );
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn retry_merges_nested_fields_and_preserves_session_edits_and_deletions() {
        let base = serde_json::json!({"nested":{"edited":0,"untouched":0,"deleted":1},"array":[0],"untouched":0});
        let mine = serde_json::json!({"nested":{"edited":2,"untouched":0},"array":[2],"untouched":0,"new":true});
        let file = serde_json::json!({"nested":{"edited":1,"untouched":3,"deleted":2,"recovered":4},"array":[1],"untouched":5,"file_only":6});
        assert_eq!(
            merge_saved_preferences(&base, &mine, &file),
            serde_json::json!({"nested":{"edited":2,"untouched":3,"recovered":4},"array":[2],"untouched":5,"new":true,"file_only":6})
        );
        assert_eq!(
            merge_saved_preferences(&base, &base, &serde_json::Value::Null),
            serde_json::Value::Null
        );
    }
}

#[cfg(test)]
mod handshake_tests {
    use super::*;
    #[test]
    fn session_initialization_requires_binding_and_a_matching_first_restore() {
        let hello = WireRequest::Hello {
            api_version: DESKTOP_API_VERSION,
            session_home: "/fixture/session".to_owned(),
            session_user: "fixture".to_owned(),
            seeddesk_checkout: None,
        };
        let bind = WireRequest::BindContract {
            key: seeddesk_desktop_contract::current(),
        };
        let state = crate::desktop::tests::click_focus_state().into_protocol();
        let restore = WireRequest::Restore {
            state: state.clone(),
            repository_catalog: None,
        };
        let mut candidate = DesktopHandshake::default();
        let calls = Cell::new(0);
        let init = |home: &str, user: &str, _checkout: Option<&[u8]>| {
            assert_eq!((home, user), ("/fixture/session", "fixture"));
            calls.set(calls.get() + 1);
            Ok(())
        };
        assert!(candidate.admit_inner(&hello, init).is_none());
        assert_eq!(
            candidate.admit_inner(&bind, init),
            Some(WireResponse::ContractBound)
        );
        assert_eq!(calls.get(), 0);
        assert!(candidate.admit_inner(&restore, init).is_none());
        assert!(candidate.admit_inner(&restore, init).is_none());
        assert_eq!(calls.get(), 1, "initialization occurs exactly once");
        for bound in [false, true] {
            let mut candidate = DesktopHandshake::default();
            assert!(candidate.admit_inner(&hello, init).is_none());
            if bound {
                assert_eq!(
                    candidate.admit_inner(&bind, init),
                    Some(WireResponse::ContractBound)
                );
            }
            let mut bad_state = state.clone();
            bad_state.schema += 1;
            let premature = if bound {
                WireRequest::Restore {
                    state: bad_state,
                    repository_catalog: None,
                }
            } else {
                restore.clone()
            };
            assert!(matches!(
                candidate.admit_inner(&premature, init),
                Some(WireResponse::Rejected { .. })
            ));
            assert_eq!(calls.get(), 1, "a refused Restore never initializes");
        }
        let mut candidate = DesktopHandshake::default();
        assert!(candidate.admit_with(&hello, init).is_none());
        assert_eq!(
            candidate.admit_with(&bind, init),
            Some(WireResponse::ContractBound)
        );
        let reason = "Application session services could not be prepared: fixture bus.conf failure";
        assert_eq!(
            candidate.admit_with(&restore, |_, _, _| Err(reason.to_owned())),
            Some(WireResponse::Rejected {
                reason: reason.to_owned()
            })
        );
        assert!(!candidate.initialized);
        assert_eq!(
            candidate.admit_with(&restore, init),
            Some(WireResponse::Rejected {
                reason: DESKTOP_PROTOCOL_RESTART_REQUIRED.to_owned()
            })
        );
        assert_eq!(calls.get(), 1, "failed initialization cannot be retried");
    }
}

#[cfg(test)]
mod camera_lifecycle_tests {
    use super::*;
    use seeddesk_core::camera_portal::{
        camera_request_path, CameraBackendStatus, CameraPermission, CameraPermissionEntry,
        CameraPreferences,
    };
    use seeddesk_core::desktop_protocol::DesktopServiceSocketLease;

    fn granted() -> (DesktopState, DesktopServiceSocketLease) {
        let mut state = super::super::tests::desk_state();
        state.power.session_active = true;
        state.power.preparing = false;
        state.power.lock_required = false;
        let owner = CameraOwner {
            instance: DesktopApplicationInstance::Launch { serial: 701 },
            bus_pid: 700,
            bus_start: 70,
            caller_pid: 701,
            caller_start: 71,
            sender: ":1.7".into(),
        };
        let principal = CameraVerifiedPrincipal {
            id: "registered:camera-fixture".into(),
            label: "Camera fixture".into(),
        };
        let prefs = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: principal.id.clone(),
                label: principal.label.clone(),
                permission: CameraPermission::Allow,
            }],
        };
        update_persistent_state(&mut state, |p| p.camera = prefs.clone());
        let mut authority = CameraAuthority::default();
        authority.set_backend(CameraBackendStatus::Ready, 1);
        authority
            .access(
                &prefs,
                70,
                camera_request_path(&owner.sender, "retained").unwrap(),
                owner.clone(),
                Some(principal),
                "Camera fixture".into(),
            )
            .unwrap()
            .unwrap();
        let ticket = authority.authorize_open(71, &prefs, &owner).unwrap();
        authority.commit_remote(&prefs, &owner, ticket, 72).unwrap();
        let lease = DesktopServiceSocketLease {
            id: 73,
            request: 72,
            application_instance: owner.instance,
        };
        authority.adopted(72, owner.instance, Some(lease.id));
        state.service_sockets.push(lease);
        update_generation_state(&mut state, |generation| generation.camera = authority);
        (state, lease)
    }

    fn revokes(action: &DesktopAction, lease: DesktopServiceSocketLease) -> bool {
        match action {
            DesktopAction::RevokeServiceSockets { leases } => leases.contains(&lease),
            DesktopAction::Batch { actions } => actions.iter().any(|a| revokes(a, lease)),
            _ => false,
        }
    }

    #[test]
    fn camera_event_responses_revoke_on_lock_suspend_and_exact_application_exit() {
        for cause in 0..3 {
            let (mut state, lease) = granted();
            let event = match cause {
                0 => {
                    state.power.lock_required = true;
                    DesktopEvent::StateChanged
                }
                1 => DesktopEvent::SessionSuspending,
                _ => DesktopEvent::ApplicationExited {
                    application_id: "camera-fixture".into(),
                    application_instance: lease.application_instance,
                    launch_context: 0,
                    outcome: seeddesk_core::application_crash::ApplicationExitOutcome::Success {},
                    process_role: seeddesk_core::application_crash::ApplicationProcessRole::Window,
                    build_id: None,
                    incident_id: None,
                    occurred_unix_ms: 0,
                    lifetime_millis: 0,
                },
            };
            let reply =
                process_state_request(&mut state, StateRequest::Event { event }, false).unwrap();
            let StateReply::Updated { action } = reply else {
                panic!("an event must return its teardown actions")
            };
            assert!(
                revokes(&action, lease),
                "missing revocation for cause {cause}"
            );
            assert!(generation_state(&state)
                .camera
                .snapshot(&persistent_state(&state).camera)
                .grants
                .is_empty());
        }
    }

    #[test]
    fn camera_restore_requires_exact_lease_owner_and_retains_valid_authority() {
        let (state, lease) = granted();
        assert!(validate_private_state(&state).is_ok());
        let before = generation_state(&state).camera.clone();
        let restored = migrate_state(state.clone());
        assert_eq!(generation_state(&restored).camera, before);
        assert_eq!(restored.service_sockets, state.service_sockets);
        let mut missing = state.clone();
        missing.service_sockets.clear();
        assert!(validate_private_state(&missing).is_err());
        assert!(validate_private_state_for_live_update(&missing).is_ok());
        let mut wrong_owner = state;
        wrong_owner.service_sockets[0].application_instance =
            DesktopApplicationInstance::Launch { serial: 999 };
        assert!(validate_private_state(&wrong_owner).is_err());
        assert!(validate_private_state_for_live_update(&wrong_owner).is_err());
        assert_eq!(wrong_owner.service_sockets[0].id, lease.id);
    }
}
