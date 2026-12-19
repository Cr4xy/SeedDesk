//! Authenticated service-scoped input. Policy and public protocols live outside
//! the broker; native delivery and synchronous revocation live here.
use super::*;
use seeddesk_core::input_stream::{self, Configuration, Frame, Input};
use seeddesk_core::model::Point;
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

struct InputReadWatch {
    handle: LoopHandle<'static, Runtime>,
    token: smithay::reexports::calloop::RegistrationToken,
    disabled: Rc<Cell<bool>>,
}

impl InputReadWatch {
    fn new(handle: &LoopHandle<'static, Runtime>, endpoint: &impl AsFd) -> Option<Self> {
        let disabled = Rc::new(Cell::new(false));
        let triggered = disabled.clone();
        let token = handle
            .insert_source(
                Generic::new(
                    endpoint.as_fd().try_clone_to_owned().ok()?,
                    Interest::READ,
                    Mode::Level,
                ),
                move |_, _, _| {
                    triggered.set(true);
                    Ok(PostAction::Disable)
                },
            )
            .ok()?;
        Some(Self {
            handle: handle.clone(),
            token,
            disabled,
        })
    }

    fn set_enabled(&self, enabled: bool) -> bool {
        if self.disabled.get() != enabled {
            return true;
        }
        let result = if enabled {
            self.handle.enable(&self.token)
        } else {
            self.handle.disable(&self.token)
        };
        if result.is_ok() {
            self.disabled.set(!enabled);
            true
        } else {
            false
        }
    }
}

impl Drop for InputReadWatch {
    fn drop(&mut self) {
        self.handle.remove(self.token);
    }
}

pub(super) struct InputStream {
    read_watch: Option<InputReadWatch>,
    ending_watch: Option<service_sockets::LifetimeWatch>,
    endpoint: seeddesk_core::socket_end::EndOnDrop<OwnedFd>,
    owner: DesktopApplicationInstance,
    required_capture: Option<u64>,
    target_window: Option<(u64, Rect)>,
    devices: u32,
    sequence: u64,
    keys: BTreeSet<u32>,
    keycodes: BTreeSet<u32>,
    // Accepted source ownership after dequeue, including transitions which
    // share an existing physical, virtual, or other grant's XKB hold.
    native_keys: BTreeSet<u32>,
    symbols: BTreeMap<u32, u32>,
    buttons: BTreeSet<u32>,
    regions: Vec<Rect>,
    keyboard_policy: Option<crate::desktop_protocol::KeyboardPolicy>,
    modifiers: [u32; 4],
    pending: VecDeque<Input>,
}

impl Runtime {
    pub(super) fn input_stream_current(&self, input: u64) -> bool {
        input != 0 && self.input_streams.contains_key(&input) && self.input_stream_admissible()
    }

    pub(super) fn input_stream_holds_key(&self, key: Keycode) -> bool {
        key.raw().checked_sub(8).is_some_and(|code| {
            self.input_streams
                .values()
                .any(|stream| stream.native_keys.contains(&code))
        })
    }

    pub(super) fn input_stream_admissible(&self) -> bool {
        !self.input_suspended
            && self.wayland.desktop_error.is_none()
            && !self.wayland.input_access.local_only
            && !self.wayland.desktop_appearance.lock_screen
            && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
    }

    pub(super) fn start_input_stream(
        &mut self,
        input: u64,
        request: u64,
        devices: u32,
        required_capture: Option<u64>,
        body: Vec<u8>,
    ) {
        let result = (|| -> Result<()> {
            ensure!(self.input_stream_admissible(), "input is protected");
            ensure!(
                input != 0 && !self.input_streams.contains_key(&input),
                "input identity is in use"
            );
            ensure!(
                self.input_streams.len() < input_stream::MAX_STREAMS,
                "input stream limit"
            );
            ensure!(
                devices != 0 && devices & !(input_stream::KEYBOARD | input_stream::POINTER) == 0,
                "unsupported devices"
            );
            let owner = self
                .desktop_service_requests
                .iter()
                .find(|p| p.request == request)
                .context("input requester disappeared")?
                .application_instance;
            if let Some(capture) = required_capture {
                ensure!(
                    self.capture_streams
                        .iter()
                        .any(|s| s.capture == capture && s.service_instance == Some(owner)),
                    "required capture is not running for this owner"
                );
            }
            let target_window = required_capture
                .and_then(|id| self.capture_streams.iter().find(|s| s.capture == id))
                .and_then(|s| match s.source {
                    DesktopCaptureSource::Window { window, .. } => self
                        .wayland
                        .windows
                        .iter()
                        .find(|w| w.id == window && w.mapped)
                        .map(|w| (window, w.rectangle)),
                    _ => None,
                });
            let endpoint = seeddesk_core::socket_end::EndOnDrop::new(
                self.take_desktop_service_descriptor(request)?,
            );
            let mut kind = 0i32;
            let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
            ensure!(
                unsafe {
                    libc::getsockopt(
                        endpoint.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_TYPE,
                        (&mut kind as *mut i32).cast(),
                        &mut size,
                    )
                } == 0
                    && kind == libc::SOCK_SEQPACKET,
                "input endpoint must preserve frames"
            );
            set_nonblocking(endpoint.as_raw_fd())?;
            let regions = self.wayland.desktop_outputs.clone();
            ensure!(!regions.is_empty(), "no input targets");
            let keyboard = self.wayland.keyboard.clone();
            let keymap = self.wayland.keyboard_map(&keyboard);
            let modifiers = self.input_stream_modifiers();
            input_stream::send(
                &endpoint,
                &Configuration {
                    input,
                    devices,
                    keymap,
                    modifiers,
                    regions: regions.clone(),
                },
            )?;
            self.input_streams.insert(
                input,
                InputStream {
                    read_watch: InputReadWatch::new(&self.loop_handle, &*endpoint),
                    ending_watch: service_sockets::LifetimeWatch::for_socket(
                        &self.loop_handle,
                        &*endpoint,
                    ),
                    endpoint,
                    owner,
                    required_capture,
                    target_window,
                    devices,
                    sequence: 0,
                    keys: BTreeSet::new(),
                    keycodes: BTreeSet::new(),
                    native_keys: BTreeSet::new(),
                    symbols: BTreeMap::new(),
                    buttons: BTreeSet::new(),
                    regions,
                    keyboard_policy: self.wayland.desktop_keyboard.policy.clone(),
                    modifiers,
                    pending: VecDeque::new(),
                },
            );
            Ok(())
        })();
        if let Err(error) = result {
            debug!(event = "input_stream_refused", input, %error);
            // Retiring the authenticated call is an explicit transport failure,
            // never a success reply for an endpoint which was not installed.
            if let Some(index) = self
                .desktop_service_requests
                .iter()
                .position(|p| p.request == request)
            {
                self.desktop_service_requests.remove(index);
            }
            self.dispatch_desktop_event(DesktopEvent::InputStreamEnded { input });
            return;
        }
        self.answer_desktop_service_request(request, body);
    }

    pub(super) fn stop_input_stream(&mut self, input: u64) {
        let Some(stream) = self.input_streams.remove(&input) else {
            return;
        };
        // Removing the identity fences queued and in-flight decisions.
        self.cancel_virtual_origin(input);
        let modifiers_changed = self.retire_processed_remote_keys(&stream.native_keys);
        self.retire_native_key_source(hardware_routing::NativeKeySource::Remote(input));
        self.forward_native_modifiers(modifiers_changed);
        let pointer = self.wayland.pointer.clone();
        for button in stream.buttons {
            if !self
                .input_streams
                .values()
                .any(|s| s.buttons.contains(&button))
            {
                self.wayland
                    .pressed_pointer_buttons
                    .retain(|&b| b != button);
                self.wayland.modal_pointer_buttons.retain(|&b| b != button);
                let delivered = self
                    .wayland
                    .held_pointer_presses
                    .delivered_serial(button)
                    .is_some();
                self.wayland.held_pointer_presses.release(button);
                if delivered {
                    pointer.button(
                        &mut self.wayland,
                        &SeatButtonEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time: 0,
                            button,
                            state: ButtonState::Released,
                        },
                    );
                }
            }
        }
        pointer.frame(&mut self.wayland);
        if self.wayland.pressed_pointer_buttons.is_empty() {
            self.wayland.pressed_pointer_origin = None;
        }
        // Ending the socket fences every queued frame and notifies its owner
        // even while generation policy cannot answer another request.
        drop(stream.endpoint);
        self.dispatch_desktop_event(DesktopEvent::InputStreamEnded { input });
    }

    pub(super) fn input_stream_key_processed(&mut self, input: u64, code: u32, pressed: bool) {
        if let Some(stream) = self.input_streams.get_mut(&input) {
            if pressed {
                stream.native_keys.insert(code);
            } else {
                stream.native_keys.remove(&code);
            }
        }
    }

    pub(super) fn stop_all_input_streams(&mut self) {
        let inputs = self.input_streams.keys().copied().collect::<Vec<_>>();
        for input in inputs {
            self.stop_input_stream(input);
        }
    }

    pub(super) fn stop_input_streams_for_owner(&mut self, owner: DesktopApplicationInstance) {
        let inputs = self
            .input_streams
            .iter()
            .filter(|(_, s)| s.owner == owner)
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        for input in inputs {
            self.stop_input_stream(input);
        }
    }

    fn input_stream_modifiers(&self) -> [u32; 4] {
        let m = self.wayland.keyboard.modifier_state().serialized;
        [m.depressed, m.latched, m.locked, m.layout_effective]
    }

    pub(super) fn maintain_input_streams(&mut self) {
        if !self.input_stream_admissible() {
            self.stop_all_input_streams();
            return;
        }
        let ids = self.input_streams.keys().copied().collect::<Vec<_>>();
        for input in ids {
            let modifiers = self.input_stream_modifiers();
            let stream = &mut self.input_streams.get_mut(&input).unwrap();
            if modifiers != stream.modifiers {
                if input_stream::send(&stream.endpoint, &input_stream::Modifiers { modifiers })
                    .is_err()
                {
                    self.stop_input_stream(input);
                    continue;
                }
                stream.modifiers = modifiers;
            }
            let stream = &self.input_streams[&input];
            if stream.target_window.is_some_and(|(window, bounds)| {
                !self
                    .wayland
                    .windows
                    .iter()
                    .any(|w| w.id == window && w.mapped && w.rectangle == bounds)
            }) || stream
                .required_capture
                .is_some_and(|capture| !self.capture_streams.iter().any(|s| s.capture == capture))
                || stream.regions != self.wayland.desktop_outputs
                || stream.keyboard_policy != self.wayland.desktop_keyboard.policy
            {
                self.stop_input_stream(input);
                continue;
            }
            let mut pfd = libc::pollfd {
                fd: stream.endpoint.as_raw_fd(),
                events: libc::POLLIN | libc::POLLRDHUP,
                revents: 0,
            };
            if unsafe { libc::poll(&mut pfd, 1, 0) } < 0
                || pfd.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                    != 0
            {
                self.stop_input_stream(input);
                continue;
            }
            if self.input_stream_delivery_blocked() {
                self.enable_input_stream_read(input, false);
                continue;
            }
            let result = (|| -> Result<()> {
                if self.input_streams[&input].pending.is_empty() {
                    let Some(frame) =
                        input_stream::receive::<Frame>(&self.input_streams[&input].endpoint)?
                    else {
                        return Ok(());
                    };
                    self.apply_input_stream_frame(input, frame)?;
                }
                // A key or shell event waits for policy before later native input;
                // motion and ordinary client input can continue in this turn.
                for _ in 0..input_stream::MAX_EVENTS {
                    if self.desktop_work.busy() {
                        break;
                    }
                    let Some(event) = self
                        .input_streams
                        .get_mut(&input)
                        .context("input revoked")?
                        .pending
                        .pop_front()
                    else {
                        break;
                    };
                    self.apply_input_stream_event(input, event)?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                debug!(event = "input_stream_ended", input, %error);
                self.stop_input_stream(input);
            }
            self.enable_input_stream_read(input, !self.input_stream_delivery_blocked());
        }
    }

    fn input_stream_delivery_blocked(&self) -> bool {
        self.desktop_work.busy()
            || self.wayland.pressed_pointer_buttons.iter().any(|button| {
                !self
                    .input_streams
                    .values()
                    .any(|stream| stream.buttons.contains(button))
            })
    }

    fn enable_input_stream_read(&mut self, input: u64, enabled: bool) {
        if let Some(stream) = self.input_streams.get_mut(&input) {
            if stream
                .read_watch
                .as_ref()
                .is_some_and(|watch| !watch.set_enabled(enabled))
            {
                stream.read_watch = None;
            }
        }
    }

    pub(super) fn input_streams_need_poll(&self) -> bool {
        self.input_streams
            .values()
            .any(|stream| stream.read_watch.is_none() || stream.ending_watch.is_none())
    }

    fn apply_input_stream_frame(&mut self, input: u64, frame: Frame) -> Result<()> {
        let stream = self
            .input_streams
            .get_mut(&input)
            .context("input was revoked")?;
        frame.validate(stream.devices)?;
        ensure!(
            frame.sequence
                == stream
                    .sequence
                    .checked_add(1)
                    .context("input sequence exhausted")?,
            "stale input sequence"
        );
        stream.sequence = frame.sequence;
        stream.pending.extend(frame.events);
        Ok(())
    }

    fn apply_input_stream_event(&mut self, input: u64, event: Input) -> Result<()> {
        let (time, _) = keypad_time();
        ensure!(self.input_stream_admissible(), "input protection changed");
        match event {
            Input::KeySym { symbol, pressed } => {
                if self.input_streams[&input].symbols.contains_key(&symbol) == pressed {
                    return Ok(());
                }
                let code = if pressed {
                    let keyboard = self.wayland.keyboard.clone();
                    keyboard
                        .with_xkb_state(&mut self.wayland, |state| {
                            let xkb = state.xkb().lock().expect("keyboard state");
                            (8..=775)
                                .find(|&code| {
                                    unsafe { xkb.state() }.key_get_one_sym(code.into()).raw()
                                        == symbol
                                })
                                .map(|code| code - 8)
                        })
                        .context("symbol is absent from the active keyboard level")?
                } else {
                    self.input_streams[&input]
                        .symbols
                        .get(&symbol)
                        .copied()
                        .unwrap_or(u32::MAX)
                };
                if code == u32::MAX {
                    return Ok(());
                }
                if pressed {
                    self.input_streams
                        .get_mut(&input)
                        .unwrap()
                        .symbols
                        .insert(symbol, code);
                } else {
                    self.input_streams
                        .get_mut(&input)
                        .unwrap()
                        .symbols
                        .remove(&symbol);
                }
                if !self.input_streams[&input].keycodes.contains(&code)
                    && !self.input_streams[&input]
                        .symbols
                        .values()
                        .any(|&held| held == code && !pressed)
                {
                    self.input_stream_key(input, code, pressed)?;
                }
            }
            Input::Key { code, pressed } => {
                let stream = self.input_streams.get_mut(&input).unwrap();
                let changed = if pressed {
                    stream.keycodes.insert(code)
                } else {
                    stream.keycodes.remove(&code)
                };
                if changed && !stream.symbols.values().any(|&held| held == code) {
                    self.input_stream_key(input, code, pressed)?;
                }
            }
            Input::Motion { dx, dy } => {
                if let Some(moved) = self.wayland.physical_pointer.move_by(dx, dy) {
                    self.input_stream_motion(input, moved.current);
                }
            }
            Input::Absolute { x, y } => {
                ensure!(
                    self.input_streams[&input]
                        .regions
                        .iter()
                        .any(|r| r.contains(Point { x, y })),
                    "position is outside granted regions"
                );
                if let Some(moved) = self.wayland.physical_pointer.set_absolute(x, y) {
                    self.input_stream_motion(input, moved.current);
                }
            }
            Input::Button { button, pressed } => {
                let stream = self.input_streams.get_mut(&input).unwrap();
                let changed = if pressed {
                    stream.buttons.insert(button)
                } else {
                    stream.buttons.remove(&button)
                };
                if !changed {
                    return Ok(());
                }
                if self
                    .input_streams
                    .iter()
                    .any(|(&id, s)| id != input && s.buttons.contains(&button))
                {
                    return Ok(());
                }
                let source_time = crate::desktop_protocol::InputTime {
                    epoch: u64::MAX.saturating_sub(input).max(1),
                    micros: keypad_time().1,
                };
                self.keypad_press_sequence = self.keypad_press_sequence.saturating_sub(1);
                let press_sequence = self.keypad_press_sequence;
                let position = self.wayland.physical_pointer.position();
                self.wayland
                    .synchronize_pointer_focus(time, PointerRouteChange::PointerMoved);
                let target_window = self
                    .wayland
                    .pointer_focused_window()
                    .or_else(|| self.wayland.retained_window_at(position));
                let state = if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                note_pointer_button(&mut self.wayland.pressed_pointer_buttons, button, state);
                if pressed {
                    self.wayland.held_pointer_presses.press(PointerPress {
                        sequence: press_sequence,
                        time: source_time,
                        button,
                        position,
                    });
                } else {
                    self.wayland.held_pointer_presses.release(button);
                }
                if self.wayland.pressed_pointer_buttons.is_empty() {
                    self.wayland.pressed_pointer_origin = None;
                } else if self.wayland.pressed_pointer_origin.is_none() {
                    self.wayland.pressed_pointer_origin = Some(position);
                }
                let desktop_window_claim = !self.wayland.pointer.is_grabbed()
                    && self.wayland.desktop_owned_window_at(position).is_some();
                let claim = self.wayland.desktop_claims_pointer_at(position)
                    || self.wayland.desktop_claims_pointer_button(button)
                    || desktop_window_claim;
                let captured = modal_pointer_button_captured(
                    &mut self.wayland.modal_pointer_buttons,
                    claim,
                    button,
                    state,
                );
                if captured && pressed {
                    forget_seat_press(&self.wayland.seat, PressSource::Pointer);
                }
                if !captured {
                    self.wayland.flush_pending_pointer_motion(true);
                    let pointer = self.wayland.pointer.clone();
                    let serial = SERIAL_COUNTER.next_serial();
                    if pressed {
                        self.wayland.held_pointer_presses.delivered(button, serial);
                        forget_seat_press(&self.wayland.seat, PressSource::Pointer);
                    }
                    pointer.button(
                        &mut self.wayland,
                        &SeatButtonEvent {
                            serial,
                            time,
                            button,
                            state,
                        },
                    );
                    pointer.frame(&mut self.wayland);
                }
                self.dispatch_desktop_event(DesktopEvent::RemoteInput {
                    input,
                    payload: Box::new(DesktopEvent::PointerButton {
                        origin: crate::desktop_protocol::PointerButtonOrigin::Synthesized,
                        position,
                        button,
                        state: if pressed {
                            DesktopPointerButtonState::Pressed
                        } else {
                            DesktopPointerButtonState::Released
                        },
                        source_time,
                        press_sequence,
                        target_window,
                    }),
                });
            }
            Input::ScrollStop {
                horizontal,
                vertical,
            } => {
                let mut frame = AxisFrame::new(time);
                if horizontal {
                    frame = frame.stop(Axis::Horizontal);
                }
                if vertical {
                    frame = frame.stop(Axis::Vertical);
                }
                self.input_stream_scroll_frame(frame, time);
            }
            Input::Scroll {
                horizontal,
                vertical,
                discrete,
                finish,
            } => {
                let mut frame = AxisFrame::new(time).source(if discrete {
                    AxisSource::Wheel
                } else {
                    AxisSource::Continuous
                });
                frame = frame
                    .value(
                        Axis::Horizontal,
                        horizontal * if discrete { 15.0 } else { 1.0 },
                    )
                    .value(Axis::Vertical, vertical * if discrete { 15.0 } else { 1.0 });
                if discrete {
                    frame = frame
                        .v120(Axis::Horizontal, (horizontal * 120.0) as i32)
                        .v120(Axis::Vertical, (vertical * 120.0) as i32);
                }
                if finish {
                    frame = frame.stop(Axis::Horizontal).stop(Axis::Vertical);
                }
                self.input_stream_scroll_frame(frame, time);
                self.dispatch_desktop_event(DesktopEvent::RemoteInput {
                    input,
                    payload: Box::new(DesktopEvent::PointerAxis { vertical }),
                });
            }
        }
        Ok(())
    }

    fn input_stream_scroll_frame(&mut self, frame: AxisFrame, time: u32) {
        self.wayland
            .synchronize_pointer_focus(time, PointerRouteChange::PointerMoved);
        let position = self.wayland.physical_pointer.position();
        if !self.wayland.desktop_claims_pointer_at(position)
            && (self.wayland.pointer.is_grabbed()
                || self.wayland.desktop_owned_window_at(position).is_none())
        {
            let pointer = self.wayland.pointer.clone();
            pointer.axis(&mut self.wayland, frame);
            pointer.frame(&mut self.wayland);
        }
    }

    fn input_stream_motion(&mut self, input: u64, position: Point) {
        let (time, _) = keypad_time();
        self.wayland.pointer_positions.deliver(position);
        self.wayland
            .synchronize_pointer_focus(time, PointerRouteChange::PointerMoved);
        let pointer = self.wayland.pointer.clone();
        pointer.frame(&mut self.wayland);
        self.redraw_all();
        self.dispatch_desktop_event(DesktopEvent::RemoteInput {
            input,
            payload: Box::new(DesktopEvent::PointerMotion { position }),
        });
    }

    fn input_stream_key(&mut self, input: u64, code: u32, pressed: bool) -> Result<()> {
        let stream = self
            .input_streams
            .get_mut(&input)
            .context("input was revoked")?;
        let changed = if pressed {
            stream.keys.insert(code)
        } else {
            stream.keys.remove(&code)
        };
        if !changed {
            return Ok(());
        }
        self.queue_desktop_work(DesktopWork::Key(QueuedKey {
            remote: Some(input),
            physical_modifiers: None,
            delivery: self.wayland.delivery_route(),
            keycode: (code + 8).into(),
            state: if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            },
            time: keypad_time().0,
            press_sequence: 0,
            early: None,
            permanent: None,
            epoch: self.desktop_work.key_epoch,
        }));
        Ok(())
    }
}
