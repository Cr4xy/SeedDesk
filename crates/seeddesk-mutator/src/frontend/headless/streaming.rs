//! Test-owned delivery boundaries on the real hosted Codex adapter.
//!
//! No receipt proves frontend consumption or painting. A test reads those
//! from the real window and its committed frame while the provider is held.

use super::*;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::sync::Weak;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum StreamBoundary {
    TurnAccepted,
    FirstChunk,
    CompletionPending,
}

const BOUNDARIES: [StreamBoundary; 3] = [
    StreamBoundary::TurnAccepted,
    StreamBoundary::FirstChunk,
    StreamBoundary::CompletionPending,
];

fn drive_until(window: Option<&mut HeadlessMutator>, what: &str, mut done: impl FnMut() -> bool) {
    if let Some(window) = window {
        window.run_until(what, |_| done());
    } else {
        wait_without_frontend(what, done);
    }
}

/// Observe real host/provider progress while the test deliberately withholds
/// every frontend turn. Polling transports evidence; the bound only catches
/// a hang and never decides whether the requested behavior occurred.
pub(crate) fn wait_without_frontend(what: &str, mut done: impl FnMut() -> bool) {
    let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
    while !done() {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the held frontend waited for {what} without producer progress"
        );
        // The host and provider work in processes of their own and announce
        // nothing to the held frontend; look again.
        thread::yield_now();
    }
}

/// The provider's positive acknowledgement, including its actual protocol
/// operation and a fresh nonce for this one held boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamReceipt {
    pub(crate) version: u8,
    pub(crate) owner: String,
    pub(crate) chat: String,
    pub(crate) turn: u64,
    pub(crate) provider: String,
    pub(crate) request_id: u64,
    pub(crate) thread: String,
    pub(crate) turn_id: String,
    pub(crate) boundary: StreamBoundary,
    pub(crate) nonce: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: String,
    accepted: bool,
    receipt: StreamReceipt,
}

/// Armed before Send; dropping an unfinished hold cancels its request and signals any known host's
/// guardian-owned group for termination (guardian's reaper owns reaping). Before ack the hosted
/// fixture retains process custody and must be dropped on failure; releasing the final boundary
/// leaves that ordinary owner in charge (no helper process or expiry).
pub(crate) struct HostedTurnHold {
    directory: PathBuf,
    owner: String,
    chat: String,
    turn: u64,
    next_boundary: usize,
    receipt: Option<StreamReceipt>,
    released: bool,
    registry: Weak<Mutex<GuardianHostRegistry>>,
    /// Retained admission evidence; negative schedules may substitute a
    /// previous admission to prove it cannot target the current child.
    pub(crate) host: Option<crate::guardian::GuardianHostedChatDescriptor>,
}

impl HostedChats {
    pub(crate) fn hold_codex_turn(&self, identity: &str, turn: u64) -> HostedTurnHold {
        assert!(crate::store::is_chat_identity(identity) && turn > 0);
        let parent = self
            .home
            .join(".seeddesk-provider-observations/codex/seeddesk-stream-holds")
            .join(identity);
        fs::create_dir_all(&parent).expect("create hosted stream controls");
        let directory = parent.join(format!("turn-{turn}"));
        fs::create_dir(&directory).expect("arm each hosted turn only once at a time");
        let owner = uuid::Uuid::new_v4().simple().to_string();
        let host = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hosts
            .get(identity)
            .map(|host| host.descriptor.clone());
        let hold = HostedTurnHold {
            directory,
            owner,
            chat: identity.to_owned(),
            turn,
            next_boundary: 0,
            receipt: None,
            released: false,
            registry: Arc::downgrade(&self.registry),
            host,
        };
        hold.publish(
            "request.json",
            &serde_json::json!({
                "version": 1, "owner": hold.owner, "chat": identity, "turn": turn,
            }),
        );
        hold
    }
}

impl HostedTurnHold {
    fn publish(&self, file: &str, value: &impl Serialize) {
        let path = self.directory.join(file);
        let staged = path.with_extension("owner-staged");
        seeddesk_atomic_file::write(
            &staged,
            serde_json::to_vec(value).expect("encode stream control"),
        )
        .expect("write stream control");
        fs::rename(staged, path).expect("publish stream control atomically");
    }

    fn read<T: serde::de::DeserializeOwned>(&self, file: &str) -> Option<T> {
        let source = match fs::File::open(self.directory.join(file)) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => panic!("read hosted stream evidence: {error}"),
        };
        let mut bytes = Vec::new();
        source
            .take(4097)
            .read_to_end(&mut bytes)
            .expect("read bounded stream evidence");
        assert!(
            bytes.len() <= 4096,
            "hosted stream evidence exceeded its bound"
        );
        Some(serde_json::from_slice(&bytes).expect("exact hosted stream evidence"))
    }

    /// Drive the real frontend while waiting for the selected provider
    /// boundary. The same protocol operation and provider must serve all
    /// three boundaries; another process's receipt cannot replace it.
    pub(crate) fn wait_at(
        &mut self,
        window: &mut HeadlessMutator,
        boundary: StreamBoundary,
    ) -> StreamReceipt {
        self.wait_at_driven(Some(window), boundary)
    }

    /// Await publication without dispatching frontend work. This allows a
    /// test to hold consumption independently from the provider's delivery.
    pub(crate) fn wait_at_without_frontend(&mut self, boundary: StreamBoundary) -> StreamReceipt {
        self.wait_at_driven(None, boundary)
    }

    fn wait_at_driven(
        &mut self,
        window: Option<&mut HeadlessMutator>,
        boundary: StreamBoundary,
    ) -> StreamReceipt {
        assert_eq!(BOUNDARIES.get(self.next_boundary), Some(&boundary));
        assert!(self.receipt.is_none() || self.released);
        let what = format!("provider boundary {boundary:?}");
        let chat = self.chat.clone();
        let mut arrived = || {
            let Some(receipt) = self.read::<StreamReceipt>("held.json") else {
                return false;
            };
            if self.receipt.as_ref() == Some(&receipt) {
                return false;
            }
            assert_eq!(receipt.version, 1);
            assert_eq!(receipt.owner, self.owner);
            assert_eq!(receipt.chat, self.chat);
            assert_eq!(receipt.turn, self.turn);
            assert_eq!(receipt.turn_id, format!("turn-{}", self.turn));
            assert_eq!(receipt.boundary, boundary);
            assert!(uuid::Uuid::parse_str(&receipt.provider).is_ok());
            assert!(uuid::Uuid::parse_str(&receipt.nonce).is_ok());
            assert!(!receipt.thread.is_empty());
            if let Some(previous) = &self.receipt {
                assert_eq!(receipt.provider, previous.provider);
                assert_eq!(receipt.thread, previous.thread);
                assert_eq!(receipt.request_id, previous.request_id);
                assert_ne!(receipt.nonce, previous.nonce);
            }
            let registry = self
                .registry
                .upgrade()
                .expect("the stream's guardian lives");
            let registry = registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let host = registry
                .hosts
                .get(&self.chat)
                .expect("the stream's owned host lives");
            if let Some(expected) = &self.host {
                assert_eq!(&host.descriptor, expected);
            } else {
                self.host = Some(host.descriptor.clone());
            }
            self.receipt = Some(receipt);
            self.released = false;
            true
        };
        if boundary == StreamBoundary::TurnAccepted {
            if let Some(window) = window {
                if window
                    .mutator
                    .chats
                    .iter()
                    .any(|entry| entry.identity() == chat)
                {
                    window.await_submission(&chat, &what, |_| arrived());
                } else {
                    window.run_until(&what, |_| arrived());
                }
            } else {
                wait_without_frontend(&what, arrived);
            }
        } else {
            drive_until(window, &what, arrived);
        }
        self.receipt
            .clone()
            .expect("the provider acknowledged its boundary")
    }

    fn command(
        &mut self,
        window: Option<&mut HeadlessMutator>,
        receipt: &StreamReceipt,
        operation: &str,
    ) -> Result<()> {
        ensure!(!self.released, "this hosted boundary was already released");
        ensure!(
            self.receipt.as_ref() == Some(receipt),
            "a stale or foreign stream receipt"
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.publish(
            "command.json",
            &serde_json::json!({
                "id": id, "operation": operation, "receipt": receipt,
            }),
        );
        let mut reply = None;
        drive_until(window, "the exact provider's stream-control reply", || {
            reply = self
                .read::<Reply>("reply.json")
                .filter(|reply| reply.id == id);
            reply.is_some()
        });
        let reply = reply.context("the stream control returned no reply")?;
        ensure!(
            reply.receipt == *receipt,
            "another provider boundary answered the command"
        );
        if !reply.accepted {
            bail!("the provider rejected its stream-control command");
        }
        Ok(())
    }

    /// A positive round trip while still held. Tests can delay consumption
    /// and rendering across these barriers without using a sleep as evidence.
    pub(crate) fn check_held(&mut self, window: &mut HeadlessMutator, receipt: &StreamReceipt) {
        self.command(Some(window), receipt, "observe")
            .expect("the provider remains held");
    }

    pub(crate) fn release(
        &mut self,
        window: &mut HeadlessMutator,
        receipt: &StreamReceipt,
    ) -> Result<()> {
        self.release_driven(Some(window), receipt)
    }

    pub(crate) fn release_without_frontend(&mut self, receipt: &StreamReceipt) -> Result<()> {
        self.release_driven(None, receipt)
    }

    fn release_driven(
        &mut self,
        window: Option<&mut HeadlessMutator>,
        receipt: &StreamReceipt,
    ) -> Result<()> {
        self.command(window, receipt, "release")?;
        self.released = true;
        self.next_boundary += 1;
        Ok(())
    }
}

impl Drop for HostedTurnHold {
    fn drop(&mut self) {
        if self.next_boundary < BOUNDARIES.len() {
            // Keep a cancellation tombstone until the fixture's HOME goes.
            // Removing the request would let a provider not yet reading it
            // mistake cancellation for an ordinary, unarmed turn.
            let staged = self.directory.join("cancelled.staged");
            if seeddesk_atomic_file::write(
                &staged,
                serde_json::to_vec(&serde_json::json!({"owner": self.owner}))
                    .expect("encode cancellation"),
            )
            .is_ok()
            {
                let _ = fs::rename(staged, self.directory.join("cancelled.json"));
            }
            if let Some(registry) = self.registry.upgrade() {
                let child = {
                    let mut registry = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let matches = registry
                        .hosts
                        .get(&self.chat)
                        .is_some_and(|host| self.host.as_ref() == Some(&host.descriptor));
                    matches.then(|| registry.hosts.remove(&self.chat)).flatten()
                };
                // GuardianHostedChild retains the unreaped group leader until
                // terminate_process_tree has killed descendants, preventing
                // PID reuse from targeting a replacement process.
                drop(child);
            }
        } else {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}
