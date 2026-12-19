//! Public RemoteDesktop protocol and unprivileged transport only.
use super::*;
use seeddesk_core::input_stream::{self, Configuration, Frame, Input};

pub struct Control {
    pub endpoint: OwnedFd,
    pub configuration: Configuration,
    pub source: Option<DesktopCaptureSource>,
    pub node: Option<u32>,
    sequence: u64,
    legacy: BTreeMap<(u8, u32), Input>,
}

impl Control {
    pub fn send(&mut self, events: Vec<Input>) -> Result<()> {
        let sequence = self
            .sequence
            .checked_add(1)
            .context("input sequence exhausted")?;
        let frame = Frame { sequence, events };
        frame.validate(self.configuration.devices)?;
        input_stream::send(&self.endpoint, &frame)?;
        self.sequence = sequence;
        Ok(())
    }
    fn notify(&mut self, event: Input) -> Result<()> {
        let identity = match event {
            Input::Key { code, pressed } => Some(((0, code), pressed)),
            Input::KeySym { symbol, pressed } => Some(((1, symbol), pressed)),
            Input::Button { button, pressed } => Some(((2, button), pressed)),
            _ => None,
        };
        if let Some((key, pressed)) = identity {
            if self.legacy.contains_key(&key) == pressed {
                return Ok(());
            }
        }
        self.send(vec![event.clone()])?;
        if let Some((key, pressed)) = identity {
            if pressed {
                self.legacy.insert(key, event);
            } else {
                self.legacy.remove(&key);
            }
        }
        Ok(())
    }
    fn release_legacy(&mut self) -> Result<()> {
        let releases = std::mem::take(&mut self.legacy)
            .into_values()
            .map(|input| match input {
                Input::Key { code, .. } => Input::Key {
                    code,
                    pressed: false,
                },
                Input::KeySym { symbol, .. } => Input::KeySym {
                    symbol,
                    pressed: false,
                },
                Input::Button { button, .. } => Input::Button {
                    button,
                    pressed: false,
                },
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        for chunk in releases.chunks(input_stream::MAX_EVENTS) {
            self.send(chunk.to_vec())?;
        }
        Ok(())
    }
    pub fn refresh(&mut self) -> Result<()> {
        for _ in 0..8 {
            let Some(update) = input_stream::receive::<input_stream::Modifiers>(&self.endpoint)?
            else {
                break;
            };
            self.configuration.modifiers = update.modifiers;
        }
        Ok(())
    }
    pub fn ended(&mut self) -> bool {
        self.refresh().is_err()
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        seeddesk_core::socket_end::end_socket(&self.endpoint);
    }
}

pub struct StartedRemote {
    /// Absent for a remembered approval, which shares video and never input.
    pub control: Option<Control>,
    pub video: Option<StartedStream>,
}

impl PortalService {
    pub fn handle_remote(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        match call.member.as_deref() {
            Some("CreateSession") => self.create_session(call, caller_pid),
            Some("SelectDevices") => self.select_devices(call),
            Some("Start") => self.start(call),
            Some("ConnectToEIS") => self.connect_eis(call),
            Some("NotifyTouchDown" | "NotifyTouchMotion" | "NotifyTouchUp") => {
                not_allowed(call, "touchscreen input is not available")
            }
            Some(
                "NotifyKeyboardKeycode"
                | "NotifyKeyboardKeysym"
                | "NotifyPointerButton"
                | "NotifyPointerMotion"
                | "NotifyPointerMotionAbsolute"
                | "NotifyPointerAxis"
                | "NotifyPointerAxisDiscrete",
            ) => self.notify_input(call),
            _ => unknown_method(call),
        }
    }

    fn select_devices(&mut self, call: &Message) -> Message {
        if !has_signature(call, "oa{sv}") {
            return invalid(call, "SelectDevices requires a session and options");
        }
        let Some(owner) = call.sender.as_deref() else {
            return invalid(call, "the bus did not identify the caller");
        };
        let Some(path) = call.body.first().and_then(object_path) else {
            return invalid(call, "a session handle is required");
        };
        let Some(options) = exact_dictionary(call.body.get(1)) else {
            return invalid(call, "options must be a dictionary");
        };
        let Some(session) = self.sessions.get(path) else {
            return invalid(call, "the session does not exist");
        };
        if session.owner != owner {
            return not_allowed(call, "the caller does not own this session");
        }
        if !session.remote
            || !session.created
            || session.starting
            || session.control.is_some()
            || session.devices_selecting
            || session.devices_selected
        {
            return invalid(call, "devices cannot be selected in this state");
        }
        let devices = match option_u32(options, "types", 7) {
            Ok(n) if n != 0 && n & !7 == 0 && n & 3 != 0 => n,
            _ => {
                self.close_invalid_select(path, owner);
                return invalid(call, "unsupported input devices");
            }
        };
        let persist_mode = match option_u32(options, "persist_mode", 0) {
            Ok(n @ 0..=2) => n,
            _ => {
                self.close_invalid_select(path, owner);
                return invalid(call, "invalid persistence mode");
            }
        };
        let restore_token = match options.entry("restore_token") {
            None => None,
            // A key this desktop never issued is not an error: the session
            // simply asks the person afresh.
            Some(Value::Str(token)) => {
                Some(token.clone()).filter(|token| portal::valid_restore_token(token))
            }
            Some(_) => {
                self.close_invalid_select(path, owner);
                return invalid(call, "restore_token must be a string");
            }
        };
        let token = match option_token(options, "handle_token") {
            Ok(t) => t,
            _ => {
                self.close_invalid_select(path, owner);
                return invalid(call, "invalid request token");
            }
        };
        let request = handle_path(REQUEST_PREFIX, owner, &token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS
            || !self.handles_available([request.as_str()])
        {
            return not_allowed(call, "request limit or reused handle");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "portal worker limit");
        };
        let origin_pid = session.origin_pid;
        self.sessions.get_mut(path).unwrap().devices_selecting = true;
        self.remember_handles([request.as_str()]);
        self.spawn_policy_request(
            request.clone(),
            owner.to_owned(),
            RequestKind::Devices {
                session: path.to_owned(),
            },
            PolicyCall::SelectDevices {
                request_handle: request.clone(),
                session_handle: path.to_owned(),
                devices,
                persist_mode,
                restore_token,
            },
            origin_pid,
            worker,
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    fn connect_eis(&mut self, call: &Message) -> Message {
        if !has_signature(call, "oa{sv}") || exact_dictionary(call.body.get(1)).is_none() {
            return invalid(call, "ConnectToEIS requires a session and options");
        }
        let Some(path) = call.body.first().and_then(object_path) else {
            return invalid(call, "a session is required");
        };
        let Some(session) = self.sessions.get_mut(path) else {
            return invalid(call, "the session does not exist");
        };
        if call.sender.as_deref() != Some(session.owner.as_str()) {
            return not_allowed(call, "the caller does not own this session");
        }
        let Some(control) = session.control.as_mut().filter(|_| session.remote) else {
            return invalid(call, "the RemoteDesktop session has not started");
        };
        if session.eis.is_some() || control.ended() {
            return not_allowed(call, "the input endpoint is closed or already connected");
        }
        let (eis, fd) = match eis::Server::new(&control.configuration, control.source.as_ref()) {
            Ok(v) => v,
            Err(error) => {
                eprintln!("portal_eis_failed error={error:#}");
                return Message::error_to(
                    call,
                    "org.freedesktop.DBus.Error.Failed",
                    "the EIS endpoint could not be prepared",
                );
            }
        };
        if control.release_legacy().is_err() {
            let closed = self.end_session(path, call.sender.as_deref());
            self.deferred.extend(closed);
            return not_allowed(call, "the previous input transport could not be retired");
        }
        let mut reply = Message::reply_to(call, vec![]);
        match reply.attach_unix_fd(fd) {
            Ok(value) => {
                session.eis = Some(eis);
                reply.body.push(value);
                reply
            }
            Err(_) => Message::error_to(
                call,
                "org.freedesktop.DBus.Error.Failed",
                "the EIS descriptor could not be attached",
            ),
        }
    }

    fn notify_input(&mut self, call: &Message) -> Message {
        let Some(path) = call.body.first().and_then(object_path) else {
            return invalid(call, "a session is required");
        };
        let Some(session) = self.sessions.get_mut(path) else {
            return invalid(call, "the session does not exist");
        };
        if call.sender.as_deref() != Some(session.owner.as_str()) {
            return not_allowed(call, "the caller does not own this session");
        }
        if session.eis.is_some() {
            return not_allowed(call, "Notify methods are disabled after ConnectToEIS");
        }
        let Some(control) = session.control.as_mut().filter(|_| session.remote) else {
            return not_allowed(call, "input is not authorized");
        };
        if control.ended() {
            return not_allowed(call, "input was revoked");
        }
        let event = match parse_notify(call, control) {
            Ok(event) => event,
            Err(reason) => return invalid(call, reason),
        };
        if control.notify(event).is_err() {
            let closed = self.end_session(path, call.sender.as_deref());
            self.deferred.extend(closed);
            return not_allowed(call, "input endpoint closed or its bounded queue is full");
        }
        Message::reply_to(call, vec![])
    }

    pub fn poll_remote(&mut self) -> Vec<Message> {
        let ended = self
            .sessions
            .iter_mut()
            .filter_map(|(path, session)| {
                let control = session.control.as_mut()?;
                let failed = session
                    .eis
                    .as_mut()
                    .is_some_and(|eis| eis.dispatch(control).is_err());
                (failed || control.ended()).then(|| (path.clone(), session.owner.clone()))
            })
            .collect::<Vec<_>>();
        ended
            .into_iter()
            .flat_map(|(path, owner)| self.end_session(&path, Some(&owner)))
            .collect()
    }
}

fn parse_notify(call: &Message, control: &Control) -> std::result::Result<Input, &'static str> {
    let options = exact_dictionary(call.body.get(1)).ok_or("options must be a dictionary")?;
    let signed = |i| match call.body.get(i) {
        Some(Value::Int32(n)) => Ok(*n),
        _ => Err("expected a signed integer"),
    };
    let unsigned = |i| match call.body.get(i) {
        Some(Value::Uint32(n)) => Ok(*n),
        _ => Err("expected an unsigned integer"),
    };
    let double = |i| match call.body.get(i) {
        Some(Value::Double(n)) if n.is_finite() => Ok(*n),
        _ => Err("expected a finite coordinate"),
    };
    let state = |i| match unsigned(i)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("state must be released or pressed"),
    };
    let event = match call.member.as_deref() {
        Some("NotifyKeyboardKeycode") if has_signature(call, "oa{sv}iu") => {
            let code = signed(2)?;
            if code < 0 {
                return Err("keycode must be nonnegative");
            }
            Input::Key {
                code: code as u32,
                pressed: state(3)?,
            }
        }
        Some("NotifyKeyboardKeysym") if has_signature(call, "oa{sv}iu") => Input::KeySym {
            symbol: signed(2)? as u32,
            pressed: state(3)?,
        },
        Some("NotifyPointerButton") if has_signature(call, "oa{sv}iu") => {
            let button = signed(2)?;
            if button < 0 {
                return Err("button must be nonnegative");
            }
            Input::Button {
                button: button as u32,
                pressed: state(3)?,
            }
        }
        Some("NotifyPointerMotion") if has_signature(call, "oa{sv}dd") => Input::Motion {
            dx: double(2)?,
            dy: double(3)?,
        },
        Some("NotifyPointerMotionAbsolute") if has_signature(call, "oa{sv}udd") => {
            if control.node != Some(unsigned(2)?) {
                return Err("stream does not belong to this session");
            }
            let region = control
                .source
                .as_ref()
                .ok_or("absolute stream input requires video")?
                .region();
            let x = double(3)?;
            let y = double(4)?;
            if x < 0.0 || y < 0.0 || x >= f64::from(region.width) || y >= f64::from(region.height) {
                return Err("position is outside the stream");
            }
            Input::Absolute {
                x: x + f64::from(region.x),
                y: y + f64::from(region.y),
            }
        }
        Some("NotifyPointerAxis") if has_signature(call, "oa{sv}dd") => Input::Scroll {
            horizontal: double(2)?,
            vertical: double(3)?,
            discrete: false,
            finish: option_bool(options, "finish", false).map_err(|_| "finish must be boolean")?,
        },
        Some("NotifyPointerAxisDiscrete") if has_signature(call, "oa{sv}ui") => {
            let steps = f64::from(signed(3)?);
            let axis = unsigned(2)?;
            if axis > 1 {
                return Err("axis must be vertical or horizontal");
            }
            Input::Scroll {
                horizontal: if axis == 1 { steps } else { 0.0 },
                vertical: if axis == 0 { steps } else { 0.0 },
                discrete: true,
                finish: false,
            }
        }
        _ => return Err("unsupported input method or invalid signature"),
    };
    Frame {
        sequence: 1,
        events: vec![event.clone()],
    }
    .validate(control.configuration.devices)
    .map_err(|_| "input exceeds granted devices or bounds")?;
    Ok(event)
}

pub fn spawn_remote_worker(context: WorkerContext, session: String) {
    thread::spawn(move || {
        let WorkerContext {
            policy,
            answers,
            request,
            origin_pid,
            cancelled,
            worker,
            cleanup,
        } = context;
        let mut refusal = RESPONSE_OTHER;
        let mut parent_lease = None;
        let mut work = || -> Result<StartedRemote> {
            let approval = policy_call_cancellable(
                &policy,
                &PolicyCall::Start {
                    request_handle: request.clone(),
                    session_handle: session.clone(),
                },
                origin_pid,
                portal::PORTAL_POLICY_TIMEOUT,
                &cancelled,
            )?;
            let (input, devices, capture, restore_token) = match approval {
                PolicyReply::RemoteApproved {
                    input,
                    devices,
                    capture,
                } => (Some(input), devices, capture, None),
                // A remembered approval is video only: no input stream is
                // installed, so nothing here can be controlled remotely.
                PolicyReply::Remembered {
                    restore_token,
                    approval,
                } => (None, 0, Some(approval), Some(restore_token)),
                PolicyReply::Refused { reason } => {
                    if matches!(reason, Refusal::Cancelled | Refusal::Locked) {
                        refusal = RESPONSE_CANCELLED;
                    }
                    return Err(anyhow!("remote consent refused: {reason:?}"));
                }
                _ => return Err(anyhow!("unexpected remote consent answer")),
            };
            let video = if let Some(capture) = capture {
                let PolicyReply::CaptureApproved {
                    capture,
                    source,
                    scale_percent,
                    frames_per_second,
                    ..
                } = *capture
                else {
                    return Err(anyhow!("invalid video approval"));
                };
                let (width, height) = capture_device_size(source.region(), scale_percent);
                let width = u32::try_from(width).context("approved video width")?;
                let height = u32::try_from(height).context("approved video height")?;
                let (pending, output) =
                    portal::start_pipewire(capture, width, height, frames_per_second)?;
                match policy_call(
                    &policy,
                    &PolicyCall::BeginStream {
                        session_handle: session.clone(),
                        capture,
                    },
                    Some(&output),
                    origin_pid,
                )? {
                    PolicyReply::StreamStarted {
                        width: w,
                        height: h,
                    } if (w, h) == (width, height) => {}
                    _ => return Err(anyhow!("video stream was not installed")),
                }
                let (stream, lease) = pending.finish()?;
                // PDEATHSIG belongs to this spawning thread, which waits below.
                parent_lease = Some(lease);
                Some(StartedStream {
                    stream,
                    sources: vec![source],
                    restore_token,
                })
            } else {
                None
            };
            let Some(input) = input else {
                anyhow::ensure!(video.is_some(), "a remembered approval shares video");
                if cancelled.load(Ordering::Acquire) {
                    refusal = RESPONSE_CANCELLED;
                    return Err(anyhow!("remote session cancelled"));
                }
                return Ok(StartedRemote {
                    control: None,
                    video,
                });
            };
            let (endpoint, broker) = input_stream::pair()?;
            match policy_call(
                &policy,
                &PolicyCall::BeginInput {
                    session_handle: session.clone(),
                    input,
                },
                Some(&broker),
                origin_pid,
            )? {
                PolicyReply::Accepted => {}
                _ => return Err(anyhow!("input grant was not installed")),
            }
            drop(broker);
            let configuration = input_stream::receive::<Configuration>(&endpoint)?
                .context("input configuration missing")?;
            anyhow::ensure!(
                configuration.input == input && configuration.devices == devices,
                "input grant mismatch"
            );
            let mut control = Control {
                endpoint,
                configuration,
                source: None,
                node: None,
                sequence: 0,
                legacy: BTreeMap::new(),
            };
            if let Some(video) = video.as_ref() {
                control.node = Some(video.stream.nodes[0].id);
                control.source = Some(video.sources[0].clone());
            }
            if cancelled.load(Ordering::Acquire) {
                refusal = RESPONSE_CANCELLED;
                return Err(anyhow!("remote session cancelled"));
            }
            anyhow::ensure!(!control.ended(), "remote session revoked");
            Ok(StartedRemote {
                control: Some(control),
                video,
            })
        };
        let outcome = work().map(Box::new).map_err(|error| {
            eprintln!("portal_remote_start_failed error={error:#}");
            (refusal, format!("{error:#}"))
        });
        if outcome.is_err() {
            cleanup.submit(
                &policy,
                PolicyCall::CloseSession {
                    session_handle: session,
                },
                origin_pid,
            );
        }
        let delivered = answers.send(WorkerAnswer {
            request,
            outcome: WorkerOutcome::Remote(outcome),
            _worker: worker,
        });
        drop(delivered);
        if let Some(lease) = parent_lease {
            lease.wait();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(devices: u32) -> Control {
        let (endpoint, _peer) = input_stream::pair().unwrap();
        Control {
            endpoint,
            configuration: Configuration {
                input: 1,
                devices,
                keymap: String::new(),
                modifiers: [0; 4],
                regions: vec![],
            },
            source: None,
            node: None,
            sequence: 0,
            legacy: BTreeMap::new(),
        }
    }
    fn call(member: &str, values: Vec<Value>) -> Message {
        let mut body = vec![
            Value::ObjectPath("/org/freedesktop/portal/desktop/session/1_2/test".into()),
            dictionary(vec![]),
        ];
        body.extend(values);
        Message::call(
            "org.freedesktop.portal.Desktop",
            PORTAL_PATH,
            REMOTE_INTERFACE,
            member,
        )
        .with_body(body)
    }

    #[test]
    fn notification_shapes_enforce_devices_states_coordinates_and_owned_streams() {
        let control = control(1);
        let key = call(
            "NotifyKeyboardKeycode",
            vec![Value::Int32(30), Value::Uint32(1)],
        );
        assert_eq!(
            parse_notify(&key, &control).unwrap(),
            Input::Key {
                code: 30,
                pressed: true
            }
        );
        for bad in [
            call(
                "NotifyKeyboardKeycode",
                vec![Value::Int32(30), Value::Uint32(2)],
            ),
            call(
                "NotifyKeyboardKeycode",
                vec![Value::Int32(-1), Value::Uint32(1)],
            ),
            call(
                "NotifyKeyboardKeycode",
                vec![Value::Uint32(30), Value::Uint32(1)],
            ),
            call(
                "NotifyPointerMotion",
                vec![Value::Double(1.0), Value::Double(2.0)],
            ),
        ] {
            assert!(parse_notify(&bad, &control).is_err());
        }
        let pointer_control = self::control(3);
        for bad in [
            call(
                "NotifyPointerMotion",
                vec![Value::Double(f64::NAN), Value::Double(0.0)],
            ),
            call(
                "NotifyPointerMotion",
                vec![Value::Double(1_000_001.0), Value::Double(0.0)],
            ),
            call(
                "NotifyPointerMotionAbsolute",
                vec![Value::Uint32(99), Value::Double(0.0), Value::Double(0.0)],
            ),
            call(
                "NotifyPointerButton",
                vec![Value::Int32(30), Value::Uint32(1)],
            ),
        ] {
            assert!(parse_notify(&bad, &pointer_control).is_err());
        }
    }
}
