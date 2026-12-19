//! The internet a script with `internet` lets its browser reach. The test
//! seal gives a recording a network of loopback alone. Outside the seal,
//! before the recording starts, a [`HostEgressServer`] listens on a Unix
//! socket in the recording's own directory, which the seal shows the
//! recording too; inside, a [`LoopbackBridge`] offers the browser a proxy on
//! 127.0.0.1 that reaches it. The server admits public hosts only — never
//! this machine's own networks, never an address literal — as the internet
//! of an asset repository's sandboxed app does.

use anyhow::{anyhow, Result};
use seeddesk_core::egress_proxy::{DomainEgressPolicy, HostEgressServer, LoopbackBridge};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const EGRESS_ENV: &str = "SEEDDESK_FOOTAGE_EGRESS";
const SOCKET: &str = "egress.sock";

/// The server outside the seal, for as long as the recording runs.
pub(super) struct Outside {
    _server: Option<HostEgressServer>,
    socket: Option<PathBuf>,
}

impl Outside {
    pub(super) fn for_recording(directory: &Path, script_text: &str) -> Result<Self> {
        let script =
            super::script::parse(script_text).map_err(|error| anyhow!("the script: {error}"))?;
        if !script.internet {
            return Ok(Self {
                _server: None,
                socket: None,
            });
        }
        let socket = directory.join(SOCKET);
        match std::fs::remove_file(&socket) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        // A refused connection says why in the recording's output: a page
        // that never arrives then names the host the proxy turned away.
        let refused: seeddesk_core::egress_proxy::EgressEventCallback =
            std::sync::Arc::new(|event: seeddesk_core::egress_proxy::EgressCoreEvent| {
                if let seeddesk_core::egress_proxy::EgressDecision::DenyAndAlarm { reason } =
                    &event.decision
                {
                    eprintln!(
                        "footage internet: refused {} {}: {reason}",
                        event.method, event.target
                    );
                }
            });
        let server = HostEgressServer::start(
            &socket,
            DomainEgressPolicy::any_public_host(),
            Some(refused),
        )?;
        Ok(Self {
            _server: Some(server),
            socket: Some(socket),
        })
    }

    pub(super) fn environment(&self) -> Vec<(&'static str, OsString)> {
        self.socket
            .iter()
            .map(|socket| (EGRESS_ENV, socket.clone().into_os_string()))
            .collect()
    }
}

/// Inside the seal: the proxy the browser is told to use, when the
/// recording was given the internet.
pub(super) fn bridge() -> Result<Option<LoopbackBridge>> {
    std::env::var_os(EGRESS_ENV)
        .map(|socket| LoopbackBridge::start(PathBuf::from(socket)))
        .transpose()
}
