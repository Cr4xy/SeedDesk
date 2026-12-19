//! SeedDesk's user application layer, as the Mutator's installer reaches it.
//!
//! What is said on the generation-control socket to read and change the layer,
//! and how the broker's answers are read, is shared with Settings in
//! [`seeddesk_asset_repositories::user_layer`], re-exported here whole. The
//! Mutator adds what only it does: it connects to the broker it verified
//! ([`ControlSocket`]), asks which SeedDesk build the broker runs, and
//! confirms which installed builds are made for it ([`MutatorLayer`]).

pub use seeddesk_asset_repositories::user_layer::*;

use crate::gate::{
    MutatorGenerationControlResponse, GENERATION_CONTROL_IO_TIMEOUT, GENERATION_CONTROL_PATH,
};
use seeddesk_core::socket_end::EndOnDrop;
use seeddesk_core::unix_socket::connect_with_timeout;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// Guardian's confirmation to the broker of which asset builds match its running SeedDesk build
/// (allowing their background halves to start) and which rebuilds failed (so the user is notified
/// once).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildConfirmation {
    /// The broker's own build identity, as it answered it, which the word
    /// was judged against.
    pub seeddesk: String,
    /// Each confirmed entry's ID, with the build-input key of its build.
    pub current: BTreeMap<String, String>,
    pub failed: BTreeSet<String>,
}

pub trait MutatorLayer: UserLayer {
    fn running_build(&self) -> Result<String, LayerRefusal>;
    /// Submits `confirmation` to the broker and returns the resulting layer; older brokers that
    /// predate confirmations refuse it.
    fn confirm(&self, confirmation: &BuildConfirmation) -> Result<Layer, LayerRefusal>;
}

pub struct ControlSocket {
    path: PathBuf,
    layout: Option<seeddesk_core::locations::RuntimeLocations>,
    refusal: Option<String>,
}

impl ControlSocket {
    pub fn of_this_session() -> Self {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(path) = crate::hosted_hooks::hosted_broker_control_socket() {
            return Self::at(path);
        }
        match seeddesk_core::locations::RuntimeLocations::from_session() {
            Ok(layout) => Self {
                path: layout.resolve(GENERATION_CONTROL_PATH),
                layout: Some(layout),
                refusal: None,
            },
            Err(error) => Self {
                path: PathBuf::new(),
                layout: None,
                refusal: Some(format!("{error:#}")),
            },
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            layout: None,
            refusal: None,
        }
    }

    fn exchange(
        &self,
        request: &serde_json::Value,
        answer_timeout: Duration,
    ) -> Result<Layer, LayerRefusal> {
        parse_answer(&self.ask(request, answer_timeout)?)
    }

    fn ask(
        &self,
        request: &serde_json::Value,
        answer_timeout: Duration,
    ) -> Result<Vec<u8>, LayerRefusal> {
        let stream = self.connect()?;
        exchange(
            &stream,
            request,
            crate::host_pressure::dilated(GENERATION_CONTROL_IO_TIMEOUT),
            crate::host_pressure::dilated(answer_timeout),
        )
    }

    fn connect(&self) -> Result<EndOnDrop<std::os::unix::net::UnixStream>, LayerRefusal> {
        if let Some(refusal) = &self.refusal {
            return Err(LayerRefusal::Refused(refusal.clone()));
        }
        let unreachable = |detail: String| LayerRefusal::Unreachable(detail);
        let metadata = fs::symlink_metadata(&self.path).map_err(|error| {
            unreachable(format!(
                "the control socket {} is not there: {error}",
                self.path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_socket() {
            return Err(unreachable(format!(
                "{} is not a Unix socket",
                self.path.display()
            )));
        }
        match &self.layout {
            Some(layout) => seeddesk_core::unix_socket::connect_broker(
                layout,
                "generation-control.sock",
                Some(crate::host_pressure::dilated(GENERATION_CONTROL_IO_TIMEOUT)),
            ),
            None => connect_with_timeout(
                Path::new(&self.path),
                crate::host_pressure::dilated(GENERATION_CONTROL_IO_TIMEOUT),
            ),
        }
        .map(EndOnDrop::new)
        .map_err(|error| {
            unreachable(format!(
                "connect to the control socket {}: {error}",
                self.path.display()
            ))
        })
    }
}

impl UserLayer for ControlSocket {
    fn read(&self) -> Result<Layer, LayerRefusal> {
        self.exchange(&read_request(), READ_ANSWER_TIMEOUT)
    }

    fn change(&self, change: &LayerChange) -> Result<Layer, LayerRefusal> {
        self.exchange(&change_request(change), CHANGE_ANSWER_TIMEOUT)
    }
}

impl MutatorLayer for ControlSocket {
    fn running_build(&self) -> Result<String, LayerRefusal> {
        let answer = self.ask(
            &json!({
                "version": GENERATION_CONTROL_VERSION,
                "command": "broker_identity",
            }),
            READ_ANSWER_TIMEOUT,
        )?;
        match serde_json::from_slice::<MutatorGenerationControlResponse>(&answer) {
            Ok(MutatorGenerationControlResponse::Identity { version, build_id })
                if version == GENERATION_CONTROL_VERSION =>
            {
                Ok(build_id)
            }
            Ok(MutatorGenerationControlResponse::Rejected { version, reason })
                if version == GENERATION_CONTROL_VERSION =>
            {
                Err(classify_refusal(reason))
            }
            _ => Err(LayerRefusal::Refused(
                "SeedDesk answered with something other than its build, or in another version of the control protocol".to_owned(),
            )),
        }
    }

    fn confirm(&self, confirmation: &BuildConfirmation) -> Result<Layer, LayerRefusal> {
        self.exchange(&confirmation_request(confirmation), READ_ANSWER_TIMEOUT)
    }
}

pub fn confirmation_request(confirmation: &BuildConfirmation) -> serde_json::Value {
    json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "confirm_user_applications",
        "seeddesk": confirmation.seeddesk,
        "current": confirmation.current,
        "failed": confirmation.failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        thread,
    };

    fn serve(
        answers: Vec<serde_json::Value>,
    ) -> (
        tempfile::TempDir,
        ControlSocket,
        thread::JoinHandle<Vec<serde_json::Value>>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("generation-control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for answer in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                stream.read_to_end(&mut request).unwrap();
                requests.push(serde_json::from_slice(&request).unwrap());
                stream.write_all(answer.to_string().as_bytes()).unwrap();
                seeddesk_core::socket_end::end_socket(&stream);
            }
            requests
        });
        (directory, ControlSocket::at(path), server)
    }

    fn listed(applications: serde_json::Value) -> serde_json::Value {
        json!({
            "status": "user_applications",
            "version": GENERATION_CONTROL_VERSION,
            "applications": applications,
        })
    }

    #[test]
    fn the_running_build_is_asked_and_builds_are_confirmed_over_the_control_protocol() {
        let (_directory, socket, server) = serve(vec![
            json!({ "status": "identity", "version": GENERATION_CONTROL_VERSION, "build_id": "1".repeat(40) }),
            listed(json!([
                { "id": "notes", "repository": "garden", "build_id": "2".repeat(40), "build_inputs": "a".repeat(64), "laid_over": true },
            ])),
            json!({ "status": "rejected", "version": GENERATION_CONTROL_VERSION, "reason": "invalid generation control request: unknown variant `confirm_user_applications`" }),
        ]);
        assert_eq!(socket.running_build().unwrap(), "1".repeat(40));
        let confirmation = BuildConfirmation {
            seeddesk: "1".repeat(40),
            current: BTreeMap::from([("notes".to_owned(), "a".repeat(64))]),
            failed: BTreeSet::from(["sketchpad".to_owned()]),
        };
        let layer = socket.confirm(&confirmation).unwrap();
        assert_eq!(layer["notes"].build_inputs, Some("a".repeat(64)));
        assert!(
            matches!(socket.confirm(&confirmation), Err(LayerRefusal::Refused(reason)) if reason.contains("unknown variant")),
            "a broker that predates confirmations refuses them, and nothing else follows"
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests[0],
            json!({ "version": GENERATION_CONTROL_VERSION, "command": "broker_identity" })
        );
        assert_eq!(
            requests[1],
            json!({
                "version": GENERATION_CONTROL_VERSION,
                "command": "confirm_user_applications",
                "seeddesk": "1".repeat(40),
                "current": { "notes": "a".repeat(64) },
                "failed": ["sketchpad"],
            })
        );
    }

    #[test]
    fn a_session_without_its_control_socket_cannot_be_reached() {
        let directory = tempfile::tempdir().unwrap();
        let missing = ControlSocket::at(directory.path().join("generation-control.sock"));
        assert!(matches!(missing.read(), Err(LayerRefusal::Unreachable(_))));
        let not_a_socket = directory.path().join("plain");
        seeddesk_atomic_file::write(&not_a_socket, "").unwrap();
        assert!(matches!(
            ControlSocket::at(not_a_socket).change(&LayerChange::default()),
            Err(LayerRefusal::Unreachable(_))
        ));
    }
}
