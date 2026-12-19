use super::*;

/// Kept in an X menu's user data: whether `track_override_redirect` refused
/// it for its launch's limit of windows and menus, so that hiding or
/// destroying it costs nothing.
struct RefusedXMenu(AtomicBool);

/// Must be called once before any surface or region is created; changing scale later misinterprets
/// stored input regions.
pub(super) fn apply_x_device_scale(client: &Client, scale: u32) {
    let Some(data) = client.get_data::<XWaylandClientData>() else {
        // Only an X server's own connection reaches this, and Smithay gives
        // every one of them this data when it spawns the server.
        warn!(
            event = "xwayland_scale_unapplied",
            scale, "the X server connection carries no Xwayland client data"
        );
        return;
    };
    data.compositor_state.set_client_scale(f64::from(scale));
}

/// XSettings scale for this X server's clients; toolkits that ask scale from it, while clients that
/// never ask still draw at their configured dense size (only their UI comes out small).
pub(super) fn resolved_x_settings(
    scale: u32,
    declared: &BTreeMap<String, crate::desktop_protocol::DesktopXSetting>,
) -> BTreeMap<String, XSettingValue> {
    use crate::desktop_protocol::DesktopXSetting;
    let mut settings = x_device_scale_settings(scale)
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    for (name, value) in declared {
        let value = match value {
            DesktopXSetting::Integer(value) => XSettingValue::Integer(*value),
            DesktopXSetting::String(value) => XSettingValue::String(value.clone()),
            DesktopXSetting::DeviceScaledInteger(value) => XSettingValue::Integer(
                i32::try_from(i64::from(*value) * i64::from(scale)).unwrap_or(i32::MAX),
            ),
            DesktopXSetting::Color([red, green, blue, alpha]) => {
                XSettingValue::Color([*red, *green, *blue, *alpha])
            }
        };
        settings.insert(name.clone(), value);
    }
    settings
}

pub(super) fn publish_x_settings(
    instance: &mut XwaylandInstance,
    declared: &BTreeMap<String, crate::desktop_protocol::DesktopXSetting>,
) {
    let display_number = instance.display_number;
    let scale = instance.device_scale;
    let Some(xwm) = instance.xwm.as_mut() else {
        // A server still starting has no window manager to own the settings
        // window with. It is told once its manager attaches.
        return;
    };
    if let Err(error) = xwm.set_xsettings(resolved_x_settings(scale, declared).into_iter()) {
        warn!(
            event = "xwayland_settings_unpublished",
            display_number,
            scale,
            %error,
            "this application's X11 windows could not receive current desktop settings"
        );
    }
}

/// Formats the X resource database in Xlib `name:\tvalue` order; device-scaled entries like
/// `Xcursor.size` resolve against this server's scale so cursors match the desktop arrow in device
/// pixels.
pub(super) fn resolved_x_resources(
    scale: u32,
    declared: &BTreeMap<String, crate::desktop_protocol::DesktopXResource>,
) -> String {
    use crate::desktop_protocol::DesktopXResource;
    use std::fmt::Write as _;
    let mut database = String::new();
    for (name, value) in declared {
        let _ = match value {
            DesktopXResource::Integer(value) => writeln!(database, "{name}:\t{value}"),
            DesktopXResource::String(value) => writeln!(database, "{name}:\t{value}"),
            DesktopXResource::DeviceScaledInteger(value) => writeln!(
                database,
                "{name}:\t{}",
                i64::from(*value) * i64::from(scale)
            ),
        };
    }
    database
}

/// Publishes the X resource database; Xlib reads it once at client connect, so it must be set
/// before releasing the launch's app—later updates only reach newly connecting clients.
pub(super) fn publish_x_resources(
    instance: &mut XwaylandInstance,
    declared: &BTreeMap<String, crate::desktop_protocol::DesktopXResource>,
) {
    let display_number = instance.display_number;
    let scale = instance.device_scale;
    let Some(xwm) = instance.xwm.as_mut() else {
        // A server still starting is told once its manager attaches.
        return;
    };
    if let Err(error) = xwm.set_resource_database(&resolved_x_resources(scale, declared)) {
        warn!(
            event = "xwayland_resources_unpublished",
            display_number,
            scale,
            %error,
            "this application's X11 programs could not receive the desktop's cursor size"
        );
    }
}

/// Sets XRandR's primary output on this X server; merely ordering Wayland outputs leaves it unset,
/// letting X11 games pick another monitor's dimensions for fullscreen and mis-transform input.
pub(super) fn publish_x_randr_primary_output(
    instance: &mut XwaylandInstance,
    output: Option<&Output>,
) {
    let display_number = instance.display_number;
    let Some(xwm) = instance.xwm.as_mut() else {
        // A server still starting has no XRandR window-manager connection to
        // publish through. It is told before its held application starts.
        return;
    };
    let expected = output.map(Output::name);
    let result = (|| -> Result<()> {
        let current = xwm
            .get_randr_primary_output()
            .context("read the current XRandR primary output")?;
        if current == expected {
            // Smithay's setter reports OutputUnknown when a named output is
            // already primary. The synchronous read proves this publication.
            return Ok(());
        }
        xwm.set_randr_primary_output(output)
            .context("set the XRandR primary output")?;
        // Synchronous read-back forces the queued XRandR request to the server before the held
        // application starts.
        let published = xwm
            .get_randr_primary_output()
            .context("read the XRandR primary output back")?;
        if published != expected {
            bail!("Xwayland answered with {published:?} after {expected:?} was published");
        }
        Ok(())
    })();
    if let Err(error) = result {
        warn!(
            event = "xwayland_primary_output_unpublished",
            display_number,
            output = expected.as_deref().unwrap_or("none"),
            %error,
            "this application's X11 programs may select the wrong display for fullscreen"
        );
    }
}

/// The argument that runs this binary as the one-shot helper below instead of
/// as the broker. Only the broker ever passes it.
pub const X_WINDOW_MANAGER_NAME_ARGUMENT: &str = "--seeddesk-name-x-window-manager";

/// Sets `_NET_WM_NAME` as an ordinary X client via the per-app helper in its launch namespace (the
/// broker's session view cannot reach the app's local socket). Drops the connection immediately
/// after round-trips: the property outlives the client while the WM connection keeps the server
/// alive.
pub fn name_x_window_manager(display_number: u32, name: &str) -> Result<()> {
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode},
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };

    let (connection, screen) = RustConnection::connect(Some(&format!(":{display_number}")))
        .context("connect to the server as an ordinary client")?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .context("the server named a screen it does not have")?
        .root;
    let check_atom = connection
        .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")?
        .reply()?
        .atom;
    let name_atom = connection
        .intern_atom(false, b"_NET_WM_NAME")?
        .reply()?
        .atom;
    let utf8_atom = connection.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let check = connection
        .get_property(false, root, check_atom, AtomEnum::WINDOW, 0, 1)?
        .reply()?
        .value32()
        .and_then(|mut values| values.next())
        .context("the window manager published no window to name itself on")?;
    connection
        .change_property8(
            PropMode::REPLACE,
            check,
            name_atom,
            utf8_atom,
            name.as_bytes(),
        )?
        // A flush only hands the request to the socket. Checking it makes a
        // round trip, so this helper cannot report success before the server
        // has actually replaced the property.
        .check()?;
    Ok(())
}

/// Spawns this binary with `X_WINDOW_MANAGER_NAME_ARGUMENT` as the desktop user to set
/// `_NET_WM_NAME`; failures are non-fatal (apps fall back to the WM's own name). Attach waits a
/// bounded timeout before announcing ready, though the app was unblocked once the WM claimed the
/// selection so this is a best-effort head start.
pub(super) fn publish_x_window_manager_name(
    _session: &ApplicationSession,
    display_number: u32,
    name: &str,
    runtime_directory: &Path,
) {
    // Headless test sessions run sealed in-process and cannot exec the setgroups-clearing helper.
    #[cfg(test)]
    if _session.harness.is_some() {
        match name_x_window_manager(display_number, name) {
            Ok(()) => info!(event = "x_window_manager_named", display_number),
            Err(error) => warn!(
                event = "x_window_manager_name_unpublished",
                display_number,
                error = %format_args!("{error:#}"),
                "X11 programs that decide by window manager name will not recognise this desktop"
            ),
        }
        return;
    }
    let spawned = (|| -> Result<crate::spawner::LaunchChild> {
        let executable =
            fs::read_link("/proc/self/exe").context("resolve this broker's own executable")?;

        let mut command =
            crate::spawner::ChildCommand::new(crate::spawner::Program::path(executable));
        command
            .arg(X_WINDOW_MANAGER_NAME_ARGUMENT)
            .arg(display_number.to_string())
            .arg(name);
        crate::spawner::spawn_for_launch(
            &command,
            runtime_directory,
            crate::spawner::Streams {
                input: crate::spawner::Stream::Null,
                output: crate::spawner::Stream::Null,
                error: crate::spawner::Stream::Inherit,
            },
        )
        .context("start the X window manager naming helper")
    })();
    match spawned {
        Ok(mut child) => {
            info!(event = "x_window_manager_naming_started", display_number);
            const X_WINDOW_MANAGER_NAMING: crate::clock::Watchdog =
                crate::clock::Watchdog::named("broker.x_window_manager_naming");
            let naming = X_WINDOW_MANAGER_NAMING.within(X_WINDOW_MANAGER_NAMING_TIMEOUT);
            match child.wait_before(&naming) {
                Ok(Some(status)) if status.success() => {
                    info!(event = "x_window_manager_named", display_number);
                }
                Ok(Some(status)) => {
                    warn!(
                        event = "x_window_manager_name_unpublished",
                        display_number,
                        %status,
                        "X11 programs that decide by window manager name will not recognise this desktop"
                    );
                }
                Ok(None) => {
                    let _ = child.kill();
                    reap_terminated_child(child, "X window manager naming helper");
                    warn!(
                        event = "x_window_manager_name_unpublished",
                        display_number,
                        timeout_millis = X_WINDOW_MANAGER_NAMING_TIMEOUT.as_millis(),
                        "the X window manager naming helper timed out"
                    );
                }
                Err(error) => {
                    let _ = child.kill();
                    reap_terminated_child(child, "X window manager naming helper");
                    warn!(
                        event = "x_window_manager_name_unpublished",
                        display_number,
                        %error,
                        "the X window manager naming helper could not be waited for"
                    );
                }
            }
        }
        Err(error) => warn!(
            event = "x_window_manager_name_unpublished",
            display_number,
            error = %format_args!("{error:#}"),
            "X11 programs that decide by window manager name will not recognise this desktop"
        ),
    }
}

/// A worker-started bridge awaiting registration on the compositor loop.
pub(super) struct PreparedXDragBridge {
    child: Option<crate::spawner::LaunchChild>,
    connection: Option<UnixStream>,
    device_scale: u32,
    #[cfg(test)]
    worker: Option<HeadlessXDragBridge>,
}

/// Owns and joins the real protocol translator in a sealed headless session.
#[cfg(test)]
pub(super) struct HeadlessXDragBridge {
    stop: UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}
#[cfg(test)]
impl HeadlessXDragBridge {
    pub(super) fn running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }
}
#[cfg(test)]
impl Drop for HeadlessXDragBridge {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl PreparedXDragBridge {
    /// Only the compositor loop adopts the connection; the startup worker
    /// owns no handle into libwayland's live display.
    pub(super) fn adopt(
        mut self,
        display: &mut DisplayHandle,
        account: Arc<LaunchDescriptorAccount>,
    ) -> Result<XDragBridge> {
        let client = display
            .insert_client(
                self.connection.take().unwrap(),
                Arc::new(ClientState::for_launch_helper(account)),
            )
            .context("adopt the X drag bridge's Wayland connection")?;
        Ok(XDragBridge {
            child: self.child.take(),
            #[cfg(test)]
            worker: self.worker.take(),
            client: client.id(),
            surface: None,
            device_scale: self.device_scale,
        })
    }
}

impl Drop for PreparedXDragBridge {
    fn drop(&mut self) {
        if let Some(connection) = &self.connection {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            reap_terminated_child(child, "unadopted X drag bridge");
        }
    }
}

/// Spawns the unprivileged `XDragBridge` in the server's launch namespace with only a pre-opened
/// Wayland socketpair (no session socket path, env, authority file, or search path), connecting to
/// X by display number.
pub(super) fn prepare_x_drag_bridge(
    _session: &ApplicationSession,
    display_number: u32,
    device_scale: u32,
    runtime_directory: &Path,
) -> Result<PreparedXDragBridge> {
    let (broker_end, bridge_end) =
        UnixStream::pair().context("create the X drag bridge's Wayland connection")?;
    #[cfg(test)]
    if _session.harness.is_some() {
        let stop = bridge_end.try_clone()?;
        let thread = std::thread::Builder::new()
            .name("headless-x-drag-bridge".into())
            .spawn(move || {
                if let Err(error) = crate::x_drag_bridge::run_x_drag_bridge_stream(
                    display_number,
                    device_scale,
                    bridge_end,
                ) {
                    warn!(event = "headless_x_drag_bridge_stopped", %error);
                }
            })?;
        return Ok(PreparedXDragBridge {
            child: None,
            connection: Some(broker_end),
            device_scale,
            worker: Some(HeadlessXDragBridge {
                stop,
                thread: Some(thread),
            }),
        });
    }
    let child = {
        use crate::spawner::{ChildCommand, ChildValue, Program, Slot};
        let mut command = ChildCommand::new(Program::path(fs::read_link("/proc/self/exe")?));
        command
            .env(
                "WAYLAND_SOCKET",
                ChildValue::number(Slot::WAYLAND_CONNECTION),
            )
            .arg(X_DRAG_BRIDGE_ARGUMENT)
            .arg(display_number.to_string())
            .arg(device_scale.to_string())
            .inherit(bridge_end.as_fd(), Slot::WAYLAND_CONNECTION);
        crate::spawner::spawn_for_launch(
            &command,
            runtime_directory,
            crate::spawner::Streams {
                input: crate::spawner::Stream::Null,
                output: crate::spawner::Stream::Null,
                error: crate::spawner::Stream::Inherit,
            },
        )
        .context("start the X drag bridge")?
    };
    // Only after the child has it: the bridge's end must not be closed before
    // the fork that inherits it.
    drop(bridge_end);
    Ok(PreparedXDragBridge {
        child: Some(child),
        connection: Some(broker_end),
        device_scale,
        #[cfg(test)]
        worker: None,
    })
}

/// Tells one X server what the desktop's clipboard offers, which is what makes
/// that server's own clients able to paste it. `None` withdraws the offer.
pub(super) fn offer_clipboard_to_server(
    instance: &mut XwaylandInstance,
    offer: Option<&ClipboardOffer>,
) {
    let display_number = instance.display_number;
    let Some(xwm) = instance.xwm.as_mut() else {
        // A server still starting has no window manager to own a selection
        // with. It is told once its manager attaches, which is also what makes
        // an application started after a copy able to paste that copy.
        return;
    };
    instance.clipboard_stale = false;
    // The server whose own client holds the selection already has it, and
    // taking that server's clipboard over would steal the very selection this
    // announcement carries — leaving nothing able to answer a paste of it.
    if offer.and_then(|offer| offer.x11_owner) == Some(xwm.id()) {
        return;
    }
    let mime_types = offer.map(|offer| offer.mime_types.clone());
    if let Err(error) = xwm.new_selection(SelectionTarget::Clipboard, mime_types) {
        warn!(
            event = "clipboard_x11_offer_failed",
            display_number,
            %error,
            "this application cannot paste what the desktop last copied"
        );
        return;
    }
    // Smithay 0.7 never flushes XWM requests on its own; an empty stacking update is a no-op flush.
    if let Err(error) = xwm.update_stacking_order_downwards(std::iter::empty::<&X11Surface>()) {
        warn!(
            event = "clipboard_x11_offer_unsent",
            display_number,
            %error,
            "the desktop's clipboard is not reaching this application yet"
        );
    }
}

fn x11_window_of(window: &WindowRecord) -> Option<&X11Surface> {
    match &window.shell {
        WindowShell::X11(surface) => Some(surface),
        WindowShell::Xdg(_) => None,
    }
}

impl WaylandState {
    fn xwayland_instance_mut(&mut self, xwm: XwmId) -> Option<&mut XwaylandInstance> {
        self.xwayland
            .iter_mut()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
    }

    /// Returns one X server's managed windows front-to-back, visible before withheld; hidden
    /// windows stay mapped in X11 and must sit behind every visible window so they cannot answer
    /// clicks meant for one.
    fn x11_windows_front_to_back(&self, xwm: XwmId) -> impl Iterator<Item = &X11Surface> {
        client_windows_front_to_back(
            &self.windows,
            move |window| window.shell.xwm_id() == Some(xwm),
            WindowRecord::presented,
        )
        .filter_map(x11_window_of)
    }

    /// Syncs the generation's stacking order to out-of-step X servers; Xwayland routes pointer
    /// events by X11 stacking rather than Wayland order, so without syncing, raising a window draws
    /// it in front while an older window in the same server (e.g. launcher + game) steals clicks.
    pub(super) fn synchronize_x11_stacking(&mut self) {
        let stale = self
            .xwayland
            .iter()
            .filter_map(|instance| Some((instance.xwm.as_ref()?.id(), instance)))
            .filter(|(xwm, instance)| {
                !instance.stacking.iter().copied().eq(self
                    .x11_windows_front_to_back(*xwm)
                    .map(X11Surface::window_id))
            })
            .map(|(xwm, _)| xwm)
            .collect::<Vec<_>>();
        for xwm in stale {
            let order = self
                .x11_windows_front_to_back(xwm)
                .cloned()
                .collect::<Vec<_>>();
            let published = order.iter().map(X11Surface::window_id).collect::<Vec<_>>();
            let Some(instance) = self.xwayland_instance_mut(xwm) else {
                continue;
            };
            let display_number = instance.display_number;
            let Some(manager) = instance.xwm.as_mut() else {
                continue;
            };
            // Smithay's docs conflict, but update_stacking_order_downwards takes front-to-back
            // order (leaving unmanaged OR windows above).
            let stated = manager.update_stacking_order_downwards(order.iter());
            match stated {
                Ok(()) => instance.stacking = published,
                Err(error) => {
                    // Remember nothing: a server that refused half an order is
                    // told the whole of it again at the next round trip rather
                    // than left in a state the broker believes it is not in.
                    instance.stacking.clear();
                    warn!(
                        event = "x11_stacking_unpublished",
                        display_number,
                        %error,
                        "this application's windows may answer the mouse from behind the one in front of them"
                    );
                }
            }
        }
    }

    fn xwayland_application(&self, xwm: XwmId) -> Option<String> {
        self.xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
            .map(|instance| instance.application_id.clone())
    }

    pub(super) fn xwayland_launch_pid(&self, xwm: XwmId) -> Option<u32> {
        self.xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
            .and_then(|instance| instance.launch_pid)
    }

    /// Returns the launch identity recorded before the X server adopted any window; unlike the
    /// process record it outlives the launch root so surviving X11 windows keep their immutable
    /// identity.
    pub(super) fn xwayland_launch_identity(
        &self,
        xwm: XwmId,
    ) -> Option<(crate::desktop_protocol::DesktopApplicationInstance, String)> {
        self.xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
            .and_then(|instance| {
                Some((
                    instance.application_instance?,
                    instance.application_id.clone(),
                ))
            })
    }

    fn xwayland_launch_context(&self, xwm: XwmId) -> u64 {
        self.xwayland
            .iter()
            .find(|instance| {
                instance
                    .xwm
                    .as_ref()
                    .is_some_and(|manager| manager.id() == xwm)
            })
            .map_or(0, |instance| instance.launch_context)
    }

    pub(super) fn xwayland_display_number(&self, xwm: XwmId) -> Option<u32> {
        self.xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
            .map(|instance| instance.display_number)
    }

    /// Reports whether `surface` definitely belongs to a different client than `xwm`; returns
    /// `false` if the server instance or surface's client is already gone.
    fn surface_is_foreign_to_server(&self, surface: &WlSurface, xwm: XwmId) -> bool {
        let Some(instance) = self
            .xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
        else {
            return false;
        };
        surface
            .client()
            .is_some_and(|client| client.id() != instance.client.id())
    }

    /// Returns the launch PID of the focused window's broker-started process tree (or `None` for
    /// unbrokered clients), grouping a Wayland terminal and child X11 clients on its X display into
    /// one launch.
    fn focused_launch(&self) -> Option<u32> {
        let focused = self.focused_window?;
        if let Some(hosted) = self.hosted_launch(focused) {
            return Some(hosted.launch_pid);
        }
        let window = self
            .windows
            .iter()
            .find(|window| window.id == focused && window.shell.alive())?;
        if let Some(xwm) = window.shell.xwm_id() {
            return self.xwayland_launch_pid(xwm);
        }
        let client = self
            .display_handle
            .get_client(window.surface()?.id())
            .ok()?;
        client
            .get_data::<ClientState>()?
            .application
            .as_ref()
            .map(|identity| identity.launch_pid)
    }

    /// Checks whether the focused launch owns `xwm` for clipboard access; a launch whose content is
    /// held by a controlled launch must not receive the person's clipboard.
    fn focused_launch_owns(&self, xwm: XwmId) -> bool {
        if self
            .xwayland_launch_identity(xwm)
            .is_some_and(|(instance, application_id)| {
                self.hosted_under_window_control(&application_id, instance)
            })
        {
            return false;
        }
        let focused = self.focused_launch();
        focused.is_some() && focused == self.xwayland_launch_pid(xwm)
    }

    /// Records what the seat's clipboard now offers: the X server of the
    /// launch being worked in is told at once, another when its launch becomes
    /// that one.
    ///
    /// The Wayland side of a selection reaches a client by itself: the seat
    /// offers it to whichever client holds the keyboard. An X server has to be
    /// told, because its clients paste from that server's own clipboard and
    /// nothing about the desktop's reaches it on its own.
    pub(super) fn hold_clipboard(
        &mut self,
        mime_types: Option<Vec<String>>,
        x11_owner: Option<XwmId>,
    ) {
        self.clipboard_offer = mime_types.map(|mime_types| ClipboardOffer {
            mime_types,
            x11_owner,
            x11_epoch: x11_owner.map(|owner| self.x11_selection_epoch(owner)),
        });
        self.announce_clipboard_to_x11(None);
    }

    /// Smithay 0.7 doesn't send clipboard offers to a wl_data_device created after focus arrived;
    /// re-focusing triggers it.
    pub(super) fn offer_clipboard_to_new_device(&self, client: &Client) {
        let Some(offer) = self.clipboard_offer.as_ref() else {
            return;
        };
        if self.clipboard_focus != Some(client.id()) {
            return;
        }
        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_data_device_focus(&self.display_handle, &self.seat, Some(client.clone()));
        info!(
            event = "clipboard_offered_to_new_device",
            mime_types = %offer.mime_types.join(" ")
        );
    }

    /// Tells the X server of the launch being worked in what the desktop's
    /// clipboard offers, if it has not yet been told of the latest change.
    pub(super) fn tell_worked_in_x_server(&mut self) {
        if !self
            .xwayland
            .iter()
            .any(|instance| instance.clipboard_stale)
        {
            return;
        }
        let Some(launch) = self.focused_launch() else {
            return;
        };
        let Some(id) = self.xwayland.iter().find_map(|instance| {
            (instance.clipboard_stale && instance.launch_pid == Some(launch))
                .then(|| instance.xwm.as_ref().map(X11Wm::id))
                .flatten()
        }) else {
            return;
        };
        if self.controlled_xwm(id) || !self.focused_launch_owns(id) {
            return;
        }
        let offer = self.clipboard_offer.clone();
        if let Some(instance) = self.xwayland_instance_mut(id) {
            offer_clipboard_to_server(instance, offer.as_ref());
        }
    }

    /// Marks every X server but `withdrawn` as needing the current offer: the
    /// X server of the launch being worked in is told at once, another when
    /// its launch becomes that one. `withdrawn` is the server whose own client
    /// just gave up or replaced the clipboard, so an offer there would discard
    /// a newer local copy whose formats are still being read.
    fn announce_clipboard_to_x11(&mut self, withdrawn: Option<XwmId>) {
        for instance in &mut self.xwayland {
            if withdrawn.is_some() && instance.xwm.as_ref().map(X11Wm::id) == withdrawn {
                continue;
            }
            instance.clipboard_stale = true;
        }
        self.tell_worked_in_x_server();
    }

    pub(super) fn send_unmediated_x11_selection(
        &mut self,
        xwm: XwmId,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let selection = SelectionTarget::Clipboard;
        if self.controlled_xwm(xwm) {
            self.send_window_x11_clipboard(xwm, mime_type, fd);
            return;
        }
        let held = current_data_device_selection_userdata(&self.seat).map(|held| held.clone());
        match held {
            Some(ClipboardSelection::Composed(contents)) => {
                self.serve_owned_clipboard(&contents, mime_type, fd);
            }
            // Never query the owning X server (`owner != xwm`): its clients ask their own selection
            // owner directly, and asking the server itself would deadlock the transfer.
            Some(ClipboardSelection::X11(owner, _, epoch)) if owner != xwm => {
                self.read_x11_selection_or_preserved(selection, owner, epoch, mime_type, fd);
            }
            Some(ClipboardSelection::X11(..)) => warn!(
                event = "clipboard_paste_unanswerable",
                %mime_type,
                "an X server was asked for the selection its own client holds"
            ),
            // No compositor-held selection means a Wayland client owns it, and
            // it writes what it offered into the pipe itself.
            None => {
                if let Err(error) =
                    request_data_device_client_selection(&self.seat, mime_type.clone(), fd)
                {
                    warn!(event = "clipboard_paste_rejected", %mime_type, %error);
                }
            }
        }
    }

    fn take_x11_clipboard(&mut self, xwm: XwmId, mime_types: Vec<String>) {
        // Only the focused launch may take the global clipboard (matching Smithay's Wayland focus
        // check, with one X server per launch preventing cross-app snooping); unfocused servers
        // keep selections local.
        if !self.focused_launch_owns(xwm) {
            // A program of this background launch just put its own newer copy
            // on its own server. Clear `clipboard_stale` before dropping any
            // old global offer so a later focus alone does not overwrite the
            // local copy with an older desktop copy, while a restored backup
            // from the drop below still marks this server stale again.
            if let Some(instance) = self.xwayland_instance_mut(xwm) {
                instance.clipboard_stale = false;
            }
            // This server's previous live owner has already been replaced.
            // Refusing the background copy must not forward its newer bytes
            // through the old global offer. A completed old backup may survive.
            self.drop_x11_clipboard(xwm, false);
            info!(
                event = "clipboard_x11_takeover_refused",
                display_number = self.xwayland_display_number(xwm),
                "an unfocused application may not put its selection on the desktop"
            );
            return;
        }
        let mime_types = x11_offer_mime_types(mime_types);
        if mime_types.is_empty() {
            // A selection offering nothing the desktop can name is one no
            // client could ever paste, and taking it would only discard the
            // selection that can be pasted.
            return;
        }
        let revision = self.invalidate_clipboard_capture();
        self.clipboard_history_replaced(false);
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            mime_types.clone(),
            ClipboardSelection::X11(xwm, revision, self.x11_selection_epoch(xwm)),
        );
        info!(
            event = "clipboard_x11_selection_taken",
            display_number = self.xwayland_display_number(xwm),
            mime_types = %mime_types.join(" ")
        );
        self.hold_clipboard(Some(mime_types.clone()), Some(xwm));
        self.preserve_x11_clipboard(xwm, mime_types, revision);
    }

    /// Withdraws a client-backed X11 clipboard when its owner drops it or the server exits so
    /// pasting clients do not hang on an unwritten pipe; an in-flight preservation may still
    /// replace it.
    fn drop_x11_clipboard(&mut self, xwm: XwmId, invalidate_capture: bool) {
        if self
            .clipboard_offer
            .as_ref()
            .and_then(|offer| offer.x11_owner)
            != Some(xwm)
        {
            return;
        }
        if invalidate_capture {
            self.invalidate_clipboard_capture();
            self.clipboard_history_replaced(true);
        }
        clear_data_device_selection(&self.display_handle, &self.seat);
        info!(
            event = "clipboard_x11_selection_dropped",
            display_number = self.xwayland_display_number(xwm)
        );
        self.clipboard_offer = None;
        self.announce_clipboard_to_x11(Some(xwm));
        if !invalidate_capture {
            self.clipboard_source_disappeared();
        }
    }

    /// Requests an X11 selection and streams the response into the pasting client's pipe so
    /// multi-round-trip transfers never block the compositor loop.
    fn request_x11_selection(
        &mut self,
        ty: SelectionTarget,
        owner: XwmId,
        mime_type: String,
        fd: OwnedFd,
    ) -> Result<()> {
        let loop_handle = self.loop_handle.clone();
        let instance = self
            .xwayland_instance_mut(owner)
            .context("the X server whose client holds the selection is gone")?;
        let xwm = instance
            .xwm
            .as_mut()
            .context("the X server's window manager is not ready")?;
        xwm.send_selection(ty, mime_type, fd, loop_handle)
            .context("ask the X selection owner for its bytes")
    }

    pub(super) fn read_x11_selection(
        &mut self,
        ty: SelectionTarget,
        owner: XwmId,
        mime_type: String,
        fd: OwnedFd,
    ) {
        let display_number = self.xwayland_display_number(owner);
        if let Err(error) = self.request_x11_selection(ty, owner, mime_type.clone(), fd) {
            warn!(
                event = "clipboard_x11_read_failed",
                display_number,
                %mime_type,
                %error
            );
        }
    }

    /// Reads selected compatibility forms from an X selection before the application
    /// which owns that private X server can close.
    fn preserve_x11_clipboard(&mut self, owner: XwmId, mime_types: Vec<String>, revision: u64) {
        if clipboard_backup_mime_types(&mime_types).is_empty() {
            self.clipboard_history_uncaptured(revision);
            return;
        }
        let candidate = self.clipboard_history_source_for_x11(owner);
        self.clipboard_history_candidate(candidate);
        let (slot, prepared) = match prepare_clipboard_capture(&mime_types) {
            Ok(capture) => capture,
            Err(error) => {
                self.clipboard_history_uncaptured(revision);
                warn!(
                    event = "clipboard_preservation_refused",
                    error = %format_args!("{error:#}"),
                    mime_types = mime_types.len(),
                    "the X client remains the clipboard owner"
                );
                self.pending_client_events.push_from(
                    self.xwayland_client(owner),
                    DesktopEvent::ClipboardPreservationFailed {
                        reason: clipboard_preservation_failure_kind(&error),
                    },
                );
                return;
            }
        };
        if prepared.is_empty() {
            return;
        }
        let mut readers = Vec::with_capacity(prepared.len());
        for transfer in prepared {
            let mime_type = transfer.mime_type;
            if let Err(error) = self.request_x11_selection(
                SelectionTarget::Clipboard,
                owner,
                mime_type.clone(),
                transfer.writer,
            ) {
                warn!(
                    event = "clipboard_preservation_refused",
                    %mime_type,
                    error = %format_args!("{error:#}"),
                    "the X client remains the clipboard owner"
                );
                self.clipboard_history_uncaptured(revision);
                self.pending_client_events.push_from(
                    self.xwayland_client(owner),
                    DesktopEvent::ClipboardPreservationFailed {
                        reason:
                            crate::desktop_protocol::ClipboardPreservationFailureKind::SourceUnreadable,
                    },
                );
                return;
            }
            readers.push((mime_type, transfer.reader));
        }
        self.start_clipboard_capture(revision, slot, readers);
    }

    /// The Wayland connection of the X server `xwm` manages, which is charged
    /// for what that server's application asks of the desktop.
    pub(super) fn xwayland_client(&self, xwm: XwmId) -> Option<ClientId> {
        self.xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().is_some_and(|wm| wm.id() == xwm))
            .map(|instance| instance.client.id())
    }

    fn mapped_x11_window(&self, window: &X11Surface) -> Option<u64> {
        let shell = WindowShell::X11(window.clone());
        self.windows
            .iter()
            .find(|record| record.shell.same_window(&shell) && record.mapped)
            .map(|record| record.id)
    }

    /// Forwards a client window-state request attributed to the server's Wayland connection,
    /// ignoring unmapped/undrawn windows that have no desktop identity yet.
    fn record_x11_window_request(&mut self, window: &X11Surface, request: WindowStateRequest) {
        let Some(requester) = window
            .wl_surface()
            .and_then(|surface| surface.client())
            .map(|client| client.id())
        else {
            return;
        };
        let Some(window) = self.mapped_x11_window(window) else {
            return;
        };
        self.record_window_state_request_for(requester, window, request);
    }

    /// The canonical record of one X11 window, whose client geometry is the
    /// only geometry an X client is ever told about: a title bar the desktop
    /// keeps room for is outside the window as far as its client is concerned.
    fn x11_window_record(&self, window: &X11Surface) -> Option<&WindowRecord> {
        let shell = WindowShell::X11(window.clone());
        self.windows
            .iter()
            .find(|record| record.shell.same_window(&shell))
    }

    /// Computes initial placement for an X11 window using pre-map client size: only an app's first
    /// window (Wayland or X11) consumes the launch rectangle; later dialogs/palettes and
    /// program-sized launches keep their requested size.
    fn x11_placement(
        &mut self,
        xwm: XwmId,
        window: &X11Surface,
    ) -> (Rect, u64, WindowArrival, bool, ClientSize) {
        let default = default_application_placement().rectangle;
        let requested = window.geometry().size;
        let asked = (requested.w > 0 && requested.h > 0).then_some(WindowSize {
            width: requested.w,
            height: requested.h,
        });
        let application = self.xwayland_application(xwm);
        let launch_pid = self.xwayland_launch_pid(xwm);
        let launch_context = self.xwayland_launch_context(xwm);
        let launch = self
            .xwayland_instance_mut(xwm)
            .and_then(|instance| instance.placement.take());
        if launch.is_some() {
            // The same launch also queued that rectangle for a Wayland window
            // this application now never opens, and an entry nothing pops is
            // an entry the next application's first window pops instead.
            self.discard_queued_application(application.as_deref(), launch_pid);
        }
        match launch {
            Some(LaunchPlacement {
                rectangle,
                size: LaunchSize::Desktop,
                desktop_initiated,
                ..
            }) => (
                rectangle,
                launch_context,
                WindowArrival::Launched,
                desktop_initiated,
                ClientSize::STATED,
            ),
            // Places `LaunchSize::Program` at the launch rectangle's midpoint using the client's
            // requested size (matching Wayland draw-time sizing), or keeps the rectangle's size if
            // none was stated.
            Some(LaunchPlacement {
                rectangle,
                size: LaunchSize::Program,
                desktop_initiated,
                ..
            }) => (
                asked.map_or(rectangle, |asked| Rect {
                    x: rectangle.x + (rectangle.width - asked.width) / 2,
                    y: rectangle.y + (rectangle.height - asked.height) / 2,
                    width: asked.width,
                    height: asked.height,
                }),
                launch_context,
                WindowArrival::Launched,
                desktop_initiated,
                asked.map_or(ClientSize::STATED, ClientSize::asked),
            ),
            None => (
                Rect {
                    x: default.x,
                    y: default.y,
                    width: asked.map_or(default.width, |asked| asked.width),
                    height: asked.map_or(default.height, |asked| asked.height),
                },
                launch_context,
                WindowArrival::Opened,
                false,
                asked.map_or(ClientSize::STATED, ClientSize::asked),
            ),
        }
    }

    /// Whether the launch of the X server `xwm` may have one more window or
    /// menu, by the account of the server's own connection.
    fn admit_x11_shell_surface(&self, xwm: XwmId, event: &'static str) -> bool {
        let Some(instance) = self
            .xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().is_some_and(|wm| wm.id() == xwm))
        else {
            return true;
        };
        let account = self.descriptor_accounts.of_client(&instance.client);
        self.admit_shell_surface(&account, event, true)
    }

    fn map_x11_window(&mut self, xwm: XwmId, window: X11Surface) {
        // Refuse before `set_mapped(true)` so the window remains inside an unmapped frame and never
        // becomes viewable on the X server while hidden by the desktop.
        if !self.admit_x11_shell_surface(xwm, "x11_window_over_launch_limit") {
            return;
        }
        if let Err(error) = window.set_mapped(true) {
            warn!(event = "x11_window_map_failed", %error);
            return;
        }
        let (rectangle, launch_context, arrival, desktop_initiated, client_size) =
            self.x11_placement(xwm, &window);
        let application = self.xwayland_application(xwm);
        let application_instance = self
            .xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().is_some_and(|wm| wm.id() == xwm))
            .and_then(|instance| instance.application_instance);
        let startup_id = window.startup_id();
        let window = self.adopt_window(
            WindowShell::X11(window),
            rectangle,
            application.clone(),
            WindowOrigin {
                application_instance,
                launch_context,
                arrival,
                desktop_initiated,
            },
            client_size,
        );
        if startup_id
            .as_deref()
            .is_some_and(|token| self.consume_activation_for_window(token, window))
        {
            self.pending_client_events.push_from(
                self.window_client(window),
                DesktopEvent::WindowActivationRequested { window },
            );
        }
        info!(
            event = "application_configured",
            window,
            application_id = application.as_deref().unwrap_or("unmanaged"),
            display_server = "xwayland"
        );
    }

    fn unmap_x11_window(&mut self, window: &X11Surface) {
        if window.alive() {
            if let Err(error) = window.set_mapped(false) {
                warn!(event = "x11_window_unmap_failed", %error);
            }
        }
        self.forget_window(&WindowShell::X11(window.clone()));
    }

    fn track_override_redirect(&mut self, xwm: XwmId, window: X11Surface) {
        // Single entry point for X menus into broker lists; menus refused by the launch limit are
        // marked in `RefusedXMenu` so hide/destroy skips list walks until hidden and re-shown.
        let refused = window
            .user_data()
            .get_or_insert_threadsafe(|| RefusedXMenu(AtomicBool::new(false)));
        if !self.admit_x11_shell_surface(xwm, "x11_menu_over_launch_limit") {
            refused.0.store(true, Ordering::Release);
            return;
        }
        refused.0.store(false, Ordering::Release);
        self.note_window_popup_origin(&window);
        let Some(instance) = self.xwayland_instance_mut(xwm) else {
            return;
        };
        if !instance
            .override_redirect
            .iter()
            .any(|tracked| tracked.window_id() == window.window_id())
        {
            instance.override_redirect.push(window);
        }
        // A menu that opens under a resting pointer changes what a click
        // reaches without the pointer having moved.
        self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        self.redraw_requested.everything();
    }

    fn forget_override_redirect(&mut self, window: &X11Surface) {
        // Menus refused via `RefusedXMenu` are in none of the broker's lists until re-shown, so
        // cleanup can return early.
        if window
            .user_data()
            .get::<RefusedXMenu>()
            .is_some_and(|refused| refused.0.load(Ordering::Acquire))
        {
            return;
        }
        self.forget_controlled_popup(window);
        // Only its own server's: every X server numbers its windows from its
        // own space, so two of them name different windows by the same number.
        let Some(instance) = window
            .xwm_id()
            .and_then(|xwm| self.xwayland_instance_mut(xwm))
        else {
            return;
        };
        let before = instance.override_redirect.len();
        instance
            .override_redirect
            .retain(|tracked| tracked.window_id() != window.window_id());
        if instance.override_redirect.len() != before {
            self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
            self.redraw_requested.everything();
        }
    }

    /// Unmap reparents OR windows in desktop coords instead of scaled X coords; configure(None)
    /// restores server coords before next map.
    fn keep_override_redirect_placement(window: &X11Surface) {
        if let Err(error) = window.configure(None) {
            warn!(event = "x11_window_configure_failed", %error);
        }
    }

    /// Drops an exited X server's windows and immediately/idempotently retires active selection
    /// transfers so no source outlives the server; `X11Wm` itself stays until Smithay's
    /// unwithdrawable X11 event source reports closed.
    pub(super) fn forget_xwayland_windows(&mut self, xwm: XwmId) {
        let loop_handle = self.loop_handle.clone();
        if let Some(manager) = self
            .xwayland_instance_mut(xwm)
            .and_then(|instance| instance.xwm.as_mut())
        {
            manager.shutdown_transfers(&loop_handle);
        }
        let orphaned = self
            .windows
            .iter()
            .filter(|window| window.shell.xwm_id() == Some(xwm))
            .map(|window| window.shell.clone())
            .collect::<Vec<_>>();
        for shell in &orphaned {
            self.forget_window(shell);
        }
        if let Some(instance) = self.xwayland_instance_mut(xwm) {
            instance.override_redirect.clear();
        }
        // Stops offering this server's live selection (`invalidate_capture = false`) so an already
        // in-flight capture survives server exit without losing copied clipboard contents.
        self.drop_x11_clipboard(xwm, false);
    }
}

/// Translates X11 WM requests into the generation's shared placement, rendering, and focus policy;
/// implemented on `WaylandState` so X11 events and Wayland surface association share one
/// non-drifting path.
impl XwmHandler for WaylandState {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.try_xwm_state(xwm)
            .expect("Smithay reports X11 events only for a window manager the broker started")
    }

    fn try_xwm_state(&mut self, xwm: XwmId) -> Option<&mut X11Wm> {
        // Records the active server so xwayland_shell_state uses its per-app serial table instead
        // of a shared one.
        let manager = self
            .xwayland
            .iter_mut()
            .find_map(|instance| instance.xwm.as_mut().filter(|wm| wm.id() == xwm))?;
        self.xwayland_shell_server = Some(xwm);
        Some(manager)
    }

    /// A window that exists but has not asked to be shown. Nothing is placed,
    /// focused, or drawn until it does.
    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.map_x11_window(xwm, window);
    }

    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.track_override_redirect(xwm, window);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if window.is_override_redirect() {
            Self::keep_override_redirect_placement(&window);
            self.forget_override_redirect(&window);
        } else {
            self.unmap_x11_window(&window);
        }
    }

    /// Handles dynamic X11 decoration and size-hint changes (e.g., games changing resolution while
    /// mapped) by updating generation state immediately rather than waiting for the next input.
    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        match property {
            WmWindowProperty::Hints if window.hints().is_some_and(|hints| hints.urgent) => {
                if let Some(window) = self.mapped_x11_window(&window) {
                    self.pending_client_events.push_from(
                        self.window_client(window),
                        DesktopEvent::WindowAttentionRequested { window },
                    );
                }
            }
            WmWindowProperty::TransientFor => {
                self.windows_changed = true;
                self.state_revision = self.state_revision.saturating_add(1);
            }
            WmWindowProperty::MotifHints => {
                self.state_revision = self.state_revision.saturating_add(1);
                self.redraw_requested.everything();
            }
            WmWindowProperty::NormalHints if self.mapped_x11_window(&window).is_some() => {
                self.windows_changed = true;
                self.state_revision = self.state_revision.saturating_add(1);
            }
            _ => {}
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.forget_override_redirect(&window);
        self.forget_window(&WindowShell::X11(window));
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // Always replies to `configure_request` (X clients block waiting for it even if unchanged):
        // overrides geometry/stacking with generation state except size when left to the client;
        // Smithay gives logical pixels.
        let asked = self.x11_window_record(&window).map(|record| {
            let current = window.geometry().size;
            let side = |asked: Option<u32>, current: i32| {
                asked
                    .and_then(|asked| i32::try_from(asked).ok())
                    .unwrap_or(current)
            };
            (
                record.client_geometry(),
                SmithaySize::<i32, Logical>::from((
                    side(width, current.w),
                    side(height, current.h),
                )),
            )
        });
        match asked {
            Some((ClientGeometry::Rectangle(rectangle), _)) => {
                WindowShell::X11(window).declare_geometry(rectangle);
            }
            Some((ClientGeometry::ClientSized { anchor }, size)) => {
                WindowShell::X11(window).declare_client_sized(anchor, Some(size));
            }
            None => {
                if let Err(error) = window.configure(None) {
                    warn!(event = "x11_window_configure_failed", %error);
                }
            }
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _geometry: SmithayRectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        // A managed window only ever moves where the broker put it. An
        // override-redirect one places itself, so a menu that just opened or a
        // submenu that slid along is somewhere new on screen.
        if window.is_override_redirect() {
            self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
            self.redraw_requested.everything();
            return;
        }
        // Re-send pointer position for fitted windows so Xwayland updates root-relative coords;
        // skip ordinary windows to avoid extra crossings.
        let fitted = self
            .x11_window_record(&window)
            .is_some_and(|record| record.content_picture().is_some());
        if fitted {
            if let Some(surface) = window.wl_surface() {
                self.redeliver_pointer_to(&surface);
            }
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.record_x11_window_request(&window, WindowStateRequest::Maximize);
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.record_x11_window_request(&window, WindowStateRequest::Unmaximize);
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.record_x11_window_request(&window, WindowStateRequest::Minimize);
    }

    fn unminimize_request(&mut self, _xwm: XwmId, _window: X11Surface) {
        // A window the desktop put away comes back through the bar button it
        // left behind, which is the desktop's own affordance rather than
        // anything a client asks for; there is no request for it to make and
        // nothing here to forward. A Wayland client cannot ask either.
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.record_x11_window_request(&window, WindowStateRequest::Fullscreen);
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.record_x11_window_request(&window, WindowStateRequest::Unfullscreen);
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _edge: ResizeEdge,
    ) {
        // Interactive resize is not something a client of this desktop drives,
        // in either protocol.
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, button: u32) {
        let Some(window) = self.mapped_x11_window(&window) else {
            return;
        };
        // X11 already verified the press is on this window (no Wayland grab check needed), but
        // `button` must match `pressed_pointer_buttons` or a missing release glues the window to
        // the pointer for the session.
        let Some(button) = x11_move_button(button, &self.pressed_pointer_buttons) else {
            return;
        };
        self.pending_move_request = Some(PendingMoveRequest {
            drag_id: None,
            window,
            button,
            move_origin: self.held_pointer_presses.inferred_origin(button),
            grab_offset: None,
        });
        // Hands off the Wayland seat's active press to the desktop move gesture, since the X11
        // client already released its X grab before sending `move_request`.
        self.take_over_the_move_press(window);
    }

    /// Restricts clipboard reads to the focused launch (or controlled XWM), enforcing Wayland's
    /// focus-only policy across X11's shared-display model while grouping a Wayland terminal and
    /// its child X11 clients into one launch.
    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        // Only the clipboard: the desktop has no primary selection for an X
        // client to read, and claiming one would offer an empty selection in
        // place of whatever the server's own clients put there.
        selection == SelectionTarget::Clipboard
            && (self.controlled_xwm(xwm) || self.focused_launch_owns(xwm))
    }

    fn send_selection(
        &mut self,
        xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if selection == SelectionTarget::Clipboard {
            self.queue_x11_selection_receive(xwm, mime_type, fd);
        }
    }

    fn selection_owner_changed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if selection == SelectionTarget::Clipboard {
            self.note_x11_selection_changed(xwm);
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        if !self.set_window_x11_clipboard(xwm, Some(&mime_types)) {
            self.take_x11_clipboard(xwm, mime_types);
        }
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if selection != SelectionTarget::Clipboard {
            return;
        }
        // An explicit clear is a newer clipboard choice, unlike the server
        // itself disappearing after a copy, and therefore supersedes any
        // capture which has not finished yet.
        if !self.set_window_x11_clipboard(xwm, None) {
            self.drop_x11_clipboard(xwm, true);
        }
    }

    fn selection_source_destroyed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if selection == SelectionTarget::Clipboard && !self.set_window_x11_clipboard(xwm, None) {
            self.drop_x11_clipboard(xwm, false);
        }
    }

    fn disconnected(&mut self, xwm: XwmId) {
        self.forget_x11_selection(xwm);
        self.forget_xwayland_windows(xwm);
        // Nothing can arrive for this server again, and its table holds one
        // surface for every window and every menu it ever opened.
        self.xwayland_shell_servers.remove(&xwm);
        if self.xwayland_shell_server == Some(xwm) {
            self.xwayland_shell_server = None;
        }
    }
}

impl XWaylandShellHandler for WaylandState {
    /// Returns the pairing serial table for the active X server; serials are per-server, so sharing
    /// one table across SeedDesk's per-app Xwayland servers would mis-pair windows across
    /// applications.
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        let Some(server) = self.xwayland_shell_server else {
            error!(
                event = "xwayland_surface_pairing_unattributed",
                "an X11 window is being matched with a surface with no server named, so this application's window may not appear"
            );
            return &mut self.xwayland_shell_unattributed;
        };
        // self.xwayland_shell is kept empty as a template for each server's table.
        let table = self.xwayland_shell.clone();
        self.xwayland_shell_servers.entry(server).or_insert(table)
    }

    fn surface_associated(&mut self, xwm: XwmId, surface: WlSurface, window: X11Surface) {
        // Rejects cross-server surface pairings because serials are per-server; pairing another
        // app's surface silently leaves the window unrendered on screen.
        if self.surface_is_foreign_to_server(&surface, xwm) {
            error!(
                event = "xwayland_surface_paired_across_applications",
                display_number = self.xwayland_display_number(xwm),
                window = window.window_id(),
                "this application's window was given another application's surface and will not appear"
            );
        }
        // If the Wayland commit arrived before X11 pairing, this is the only chance to observe
        // initial content.
        let appeared = self.note_window_content(&surface);
        // Re-synchronizes keyboard focus because an X11 window can become `focused_window` before
        // `surface_associated` gives it a `WlSurface` to receive keyboard focus.
        let focused_window = self.focused_window;
        self.synchronize_window_focus(focused_window);
        // A window that appears under a resting pointer changes what a click
        // reaches without the pointer having moved.
        if appeared.is_some() {
            self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        }
        self.redraw_requested.everything();
    }
}

impl WaylandState {
    /// A bridge can relay only the held implicit grab of its own private server.
    /// No serial supplied by the helper stands in for physical press evidence.
    pub(super) fn start_x11_source_drag(&mut self, client: &Client, source: &WlDataSource) -> bool {
        use smithay::wayland::{seat::WaylandFocus, selection::data_device::ServerDnDGrab};
        let Some(instance) = self.xwayland.iter().find(|instance| {
            instance
                .drag_bridge
                .as_ref()
                .is_some_and(|bridge| bridge.client == client.id())
        }) else {
            return false;
        };
        let server = instance.client.id();
        let pointer = self.pointer.clone();
        let Some(start) = pointer.grab_start_data().filter(|start| {
            start
                .focus
                .as_ref()
                .and_then(|(focus, _)| focus.wl_surface())
                .and_then(|surface| surface.client())
                .is_some_and(|client| client.id() == server)
                && !self.pressed_pointer_buttons.is_empty()
                && self.active_drag.is_none()
        }) else {
            source.cancelled();
            return true;
        };
        let Ok(metadata) = with_source_metadata(source, |metadata| metadata.clone()) else {
            source.cancelled();
            return true;
        };
        let seat = self.seat.clone();
        let id = self.begin_client_drag(Some(source.clone()), None, false);
        let grab = ServerDnDGrab::new_pointer(
            &self.display_handle,
            start,
            metadata,
            seat,
            RelayedDrag::new(source.clone(), id),
        )
        .with_forwarded_pointer();
        pointer.set_grab(
            self,
            grab,
            SERIAL_COUNTER.next_serial(),
            smithay::input::pointer::Focus::Keep,
        );
        true
    }
}
