//! Resource primitives only: policy deadlines and recovery choices live in
//! the desktop generation. One pending protocol ping per live connection.
use super::*;
use crate::desktop_protocol::{
    WindowForceQuitOutcome, WindowProbeOutcome, WindowRecoveryUnavailable,
};
use smithay::wayland::shell::xdg::ShellClient;

pub(super) struct PendingWindowProbe {
    window: u64,
    connection: u64,
    token: u64,
    pub(super) client: ShellClient,
}

impl Runtime {
    fn recovery_peer(
        &self,
        id: u64,
        connection: u64,
    ) -> std::result::Result<Arc<SocketPeerProcess>, WindowRecoveryUnavailable> {
        use WindowRecoveryUnavailable::*;
        let window = self
            .wayland
            .windows
            .iter()
            .find(|w| w.id == id && w.mapped && w.shell.alive())
            .ok_or(WindowGone)?;
        if connection == 0 || window.client_connection != connection {
            return Err(ConnectionChanged);
        }
        if window.shell.xwm_id().is_some() {
            return Err(Unsupported);
        }
        let observed = self
            .observed_window_client_process(window)
            .ok_or(ProcessUnavailable)?;
        let surface = window.shell.surface().ok_or(ProcessUnavailable)?;
        let client = self
            .wayland
            .display_handle
            .get_client(surface.id())
            .map_err(|_| ProcessUnavailable)?;
        let peer = client
            .get_data::<ClientState>()
            .and_then(|state| state.peer_process.clone())
            .ok_or(ProcessUnavailable)?;
        if peer.observe().as_ref() != Some(&observed) || !peer.can_terminate() {
            return Err(ProcessUnavailable);
        }
        Ok(peer)
    }

    pub(super) fn probe_window(&mut self, id: u64, token: u64) {
        let connection = self
            .wayland
            .windows
            .iter()
            .find(|w| w.id == id)
            .map_or(0, |w| w.client_connection);
        let force_quit_available = self.recovery_peer(id, connection).is_ok();
        self.wayland.probe_window(id, token, force_quit_available);
    }

    pub(super) fn force_quit_window(&mut self, id: u64, connection: u64) {
        let result = self.recovery_peer(id, connection).and_then(|peer| {
            peer.force_quit()
                .map_err(|error| match error.raw_os_error() {
                    Some(libc::ESRCH) => WindowRecoveryUnavailable::ProcessUnavailable,
                    Some(libc::EPERM | libc::EACCES) => WindowRecoveryUnavailable::PermissionDenied,
                    _ => WindowRecoveryUnavailable::Failed,
                })
        });
        self.wayland
            .pending_client_events
            .push(DesktopEvent::WindowForceQuit {
                window: id,
                client_connection: connection,
                outcome: match result {
                    Ok(()) => WindowForceQuitOutcome::Sent,
                    Err(reason) => WindowForceQuitOutcome::Unavailable { reason },
                },
            });
    }
}

impl WaylandState {
    fn probe_window(&mut self, id: u64, token: u64, force_quit_available: bool) {
        use WindowRecoveryUnavailable::*;
        // Keep live pings even after their window closes so a late pong isn't misattributed to
        // another window on that connection.
        self.window_probes.retain(|p| p.client.alive());
        let connection = self
            .windows
            .iter()
            .find(|w| w.id == id)
            .map_or(0, |w| w.client_connection);
        let outcome = (|| {
            if token == 0 {
                return Err(InvalidToken);
            }
            let window = self
                .windows
                .iter()
                .find(|w| w.id == id && w.mapped && w.shell.alive())
                .ok_or(WindowGone)?;
            if connection == 0 {
                return Err(ConnectionChanged);
            }
            let WindowShell::Xdg(surface) = &window.shell else {
                return Err(Unsupported);
            };
            if let Some(pending) = self
                .window_probes
                .iter()
                .find(|p| p.connection == connection)
            {
                return if pending.window == id && pending.token == token {
                    Ok(WindowProbeOutcome::Sent {
                        force_quit_available,
                    })
                } else {
                    Err(ProbePending)
                };
            }
            let client = surface.client();
            client
                .send_ping(SERIAL_COUNTER.next_serial())
                .map_err(|_| ProbePending)?;
            self.window_probes.push(PendingWindowProbe {
                window: id,
                connection,
                token,
                client,
            });
            Ok(WindowProbeOutcome::Sent {
                force_quit_available,
            })
        })()
        .unwrap_or_else(|reason| WindowProbeOutcome::Unavailable { reason });
        self.pending_client_events.push(DesktopEvent::WindowProbe {
            window: id,
            client_connection: connection,
            token,
            outcome,
        });
    }

    pub(super) fn window_probe_pong(&mut self, client: ShellClient) {
        // Smithay has already checked the pong's exact outstanding serial.
        let Some(index) = self.window_probes.iter().position(|p| p.client == client) else {
            return;
        };
        let pending = self.window_probes.remove(index);
        let still_live = self.windows.iter().any(|w| {
            w.id == pending.window
                && w.client_connection == pending.connection
                && w.mapped
                && w.shell.alive()
        });
        if still_live {
            self.pending_client_events.push(DesktopEvent::WindowProbe {
                window: pending.window,
                client_connection: pending.connection,
                token: pending.token,
                outcome: WindowProbeOutcome::Responded,
            });
        }
    }
}
