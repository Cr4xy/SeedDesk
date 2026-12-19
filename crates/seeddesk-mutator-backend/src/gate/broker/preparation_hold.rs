//! Test-owned preparation boundaries on a real hosted build broker.
//! Only the test build connects here; releasing a hold changes no gate input.

use super::state::ActiveBrokerBuild;
use crate::ChatWorkspace;
use anyhow::{ensure, Result};
use seeddesk_core::socket_end::EndOnDrop;
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

fn name(phase: &str) -> &str {
    match phase {
        "preparing" => "hold-plan.sock",
        "preparing sandbox" => "hold-sandbox.sock",
        _ => panic!("unknown gate preparation boundary: {phase}"),
    }
}

/// Keeps the broker at a named boundary until the test explicitly releases
/// it. Dropping the hold ends its socket, so failure cleanup cannot leave a
/// broker thread blocked, even while another thread forks.
pub struct HeldGatePreparation {
    path: PathBuf,
    listener: EndOnDrop<UnixListener>,
    peer: Option<EndOnDrop<UnixStream>>,
    attempt: Vec<u8>,
}

impl HeldGatePreparation {
    pub fn arm(worktree: &Path, phase: &str) -> Self {
        let parent = worktree.join("target");
        fs::create_dir_all(&parent).unwrap();
        let path = parent.join(name(phase));
        let listener = seeddesk_core::unix_socket::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            path,
            listener: EndOnDrop::new(listener),
            peer: None,
            attempt: Vec::new(),
        }
    }

    /// Positive acknowledgement from the broker, carrying the attempt it
    /// actually holds. Readiness decides when, never whether, it entered.
    pub fn entered(&mut self) -> Option<String> {
        if self.peer.is_none() {
            match self.listener.accept() {
                Ok((peer, _)) => {
                    peer.set_nonblocking(true).unwrap();
                    self.peer = Some(EndOnDrop::new(peer));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return None,
                Err(error) => panic!("accept held gate preparation: {error}"),
            }
        }
        while self.attempt.len() < 32 {
            let mut bytes = [0; 32];
            let remaining = 32 - self.attempt.len();
            match self.peer.as_mut().unwrap().read(&mut bytes[..remaining]) {
                Ok(0) => panic!("gate left before acknowledging preparation"),
                Ok(count) => self.attempt.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return None,
                Err(error) => panic!("read preparation acknowledgement: {error}"),
            }
        }
        Some(String::from_utf8(self.attempt.clone()).unwrap())
    }

    pub fn release(mut self) {
        self.peer
            .as_mut()
            .expect("the broker entered")
            .write_all(b"c")
            .unwrap();
    }
}

impl Drop for HeldGatePreparation {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn hold(
    workspace: &ChatWorkspace,
    phase: &str,
    active: &ActiveBrokerBuild,
    stop: &Arc<seeddesk_wait::Flag>,
) -> Result<()> {
    if std::env::var_os(crate::hosted_hooks::HOSTED_CHAT_HOST).is_none() {
        return Ok(());
    }
    let endpoint = workspace.path.join("target").join(name(phase));
    let peer = match seeddesk_core::unix_socket::connect(&endpoint) {
        Ok(peer) => peer,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut peer = EndOnDrop::new(peer);
    let attention = active.attention.subscribe()?;
    ensure!(
        !active.cancelled() && !stop.is_raised(),
        "held gate preparation was stopped"
    );
    peer.write_all(active.attempt_id.as_bytes())?;
    let ready = seeddesk_wait::first_ready(
        &[
            (peer.as_fd(), seeddesk_wait::Interest::Readable),
            (stop.as_fd(), seeddesk_wait::Interest::Readable),
            (attention.as_fd(), seeddesk_wait::Interest::Readable),
        ],
        &seeddesk_wait::Forever,
    )?;
    ensure!(ready == Some(0), "held gate preparation was stopped");
    let mut release = [0];
    peer.read_exact(&mut release)?;
    ensure!(release == *b"c", "invalid preparation release");
    Ok(())
}
