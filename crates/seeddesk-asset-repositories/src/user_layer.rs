//! SeedDesk's user application layer, as the repositories' installers reach it.
//!
//! The running broker keeps one persistent layer of applications laid over
//! whatever catalog the active desktop brought ("The user application layer"
//! in `docs/agents/reference/HOT_RELOAD.md`). Two generation-control commands
//! reach it: one reads the layer, one installs, replaces and removes entries
//! in a single change. Both are spoken directly on the control socket, as the
//! desktop user's own program, so the answer is read as data rather than as a
//! controller's printed output.
//!
//! The Mutator's installer and Settings both speak them: the installer keeps
//! the layer in line with every listed repository, and Settings takes a
//! removed repository's apps out at the press
//! ([`crate::installation::uninstall_removed`]). Each connects in its own way
//! and hands the connected socket to [`exchange`]; what is said on it, and how
//! the answer is read, lives here once.
//!
//! The broker answers a change it will not make with a reason written for a
//! person. Four kinds of reason matter, read out of that text
//! ([`classify_refusal`]): another desktop or registry change is in flight, so
//! the same change is asked for again shortly; entries the change installs may
//! not stand beside SeedDesk's own applications, each named on a line of its
//! own with why ([`refused_beside_own`]); the desktop has no room for an entry
//! the change installs; and anything else, which is final for that change.

use crate::capabilities::valid_app_id;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

/// Wire protocol version; must match src/compositor/generation/worker.rs exactly.
pub const GENERATION_CONTROL_VERSION: u64 = 7;

pub const MAX_GENERATION_CONTROL_MESSAGE_BYTES: usize = 256 * 1024;

/// How long the broker may take to answer a reading of the layer, which it
/// answers from its loop without preparing anything.
pub const READ_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Broker copies, probes, and keeps executables while bounding its own work; this timeout only
/// stops a hung broker from blocking forever. A change that commits after timeout is discovered on
/// the next layer read.
pub const CHANGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Broker generation-control substrings emitted when another desktop/registry change is armed or
/// being prepared, or a reload superseded it. Retrying the same change once that work finishes
/// succeeds.
const BUSY_REFUSALS: [&str; 3] = [
    "already armed or being prepared",
    "superseded the prepared user application change",
    "preparation was superseded by",
];

/// What the broker says when the active desktop would leave an entry the
/// change installs aside because it has no room for the whole layer.
const NO_ROOM_REFUSAL: &str = "cannot be laid over this desktop";

/// Per-entry line format (`user application "<id>" may not stand beside SeedDesk's own
/// applications: <why>`) synced with `REFUSED_BESIDE_OWN_APPLICATIONS` in broker's
/// `src/compositor/applications/user_layer.rs`. Emitted when an entry's ID/name collides with
/// SeedDesk's own or it excludes Start, search, and Open with.
const REFUSED_BESIDE_OWN: &str = " may not stand beside SeedDesk's own applications: ";

/// How each line of [`REFUSED_BESIDE_OWN`] begins, before the entry's ID.
const REFUSED_ENTRY: &str = "user application \"";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerEntry {
    pub repository: Option<String>,
    /// The build identity its executable answers.
    pub build_id: String,
    pub build_inputs: Option<String>,
    /// Whether the active desktop offers it now.
    pub offered: bool,
    /// Whether a preview, rather than the desktop's capacity, hides it.
    pub preview_suppressed: bool,
}

pub type Layer = BTreeMap<String, LayerEntry>;

/// One change to the layer: install or replace `applications`, which
/// `catalog` describes as one build, and take `removed` out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerChange {
    /// A repository catalog document holding exactly the entries of
    /// `applications`; absent when the change only removes entries.
    pub catalog: Option<PathBuf>,
    /// Each installed entry's executable, by ID.
    pub applications: BTreeMap<String, PathBuf>,
    pub build_inputs: BTreeMap<String, String>,
    pub removed: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerRefusal {
    /// SeedDesk could not be reached: it is not running here, or this is not
    /// its session.
    Unreachable(String),
    /// Another change to the desktop or its applications is in flight, or
    /// the answer was lost on its way: read the layer and ask again shortly.
    Busy(String),
    /// Entries the change installs may not stand beside SeedDesk's own
    /// applications; [`refused_beside_own`] reads which, and why.
    BesideOwn(String),
    NoRoom(String),
    Refused(String),
}

impl LayerRefusal {
    pub fn detail(&self) -> &str {
        match self {
            Self::Unreachable(detail)
            | Self::Busy(detail)
            | Self::BesideOwn(detail)
            | Self::NoRoom(detail)
            | Self::Refused(detail) => detail,
        }
    }
}

pub trait UserLayer {
    fn read(&self) -> Result<Layer, LayerRefusal>;
    /// Make `change` whole or not at all, and answer the layer it left.
    fn change(&self, change: &LayerChange) -> Result<Layer, LayerRefusal>;
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UserApplicationSummary {
    pub id: String,
    #[serde(default)]
    pub repository: Option<String>,
    /// The build identity its executable answers.
    pub build_id: String,
    pub build_inputs: Option<String>,
    /// Whether launches of this ID start this entry now. An entry the active
    /// desktop has no room for, or refuses beside its own applications, is
    /// kept, and laid over the next desktop that takes it.
    pub laid_over: bool,
    #[serde(default)]
    pub preview_suppressed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum LayerAnswer {
    UserApplications {
        version: u64,
        applications: Vec<UserApplicationSummary>,
    },
    Rejected {
        version: u64,
        reason: String,
    },
}

pub fn read_request() -> serde_json::Value {
    json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "user_applications",
    })
}

pub fn change_request(change: &LayerChange) -> serde_json::Value {
    json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "update_user_applications",
        "catalog": change.catalog,
        "applications": change.applications,
        "build_inputs": change.build_inputs,
        "removed": change.removed,
    })
}

/// Sends `request` on a generation-control `stream`, closes/finishes the write, and returns the raw
/// answer under the given timeouts. A lost connection returns [`LayerRefusal::Busy`] because the
/// change may still have committed (check via next layer read).
pub fn exchange(
    stream: &UnixStream,
    request: &serde_json::Value,
    write_timeout: Duration,
    answer_timeout: Duration,
) -> Result<Vec<u8>, LayerRefusal> {
    let encoded = serde_json::to_vec(request)
        .map_err(|error| LayerRefusal::Refused(format!("encode the request: {error}")))?;
    if encoded.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        return Err(LayerRefusal::Refused(
            "the request is larger than the control protocol carries".to_owned(),
        ));
    }
    let lost = |what: &str, error: io::Error| LayerRefusal::Busy(format!("{what}: {error}"));
    stream
        .set_write_timeout(Some(write_timeout))
        .map_err(|error| lost("set the write timeout", error))?;
    stream
        .set_read_timeout(Some(answer_timeout))
        .map_err(|error| lost("set the read timeout", error))?;
    let mut writer = stream;
    writer
        .write_all(&encoded)
        .map_err(|error| lost("write the request", error))?;
    stream
        .shutdown(Shutdown::Write)
        .map_err(|error| lost("finish the request", error))?;
    let mut answer = Vec::new();
    stream
        .take((MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut answer)
        .map_err(|error| lost("read the answer", error))?;
    if answer.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        return Err(LayerRefusal::Refused(
            "the answer is larger than the control protocol carries".to_owned(),
        ));
    }
    Ok(answer)
}

pub fn parse_answer(answer: &[u8]) -> Result<Layer, LayerRefusal> {
    let other = || {
        LayerRefusal::Refused(
            "SeedDesk answered with something other than its user applications, or in another version of the control protocol".to_owned(),
        )
    };
    let value: serde_json::Value = serde_json::from_slice(answer).map_err(|error| {
        LayerRefusal::Refused(format!(
            "SeedDesk answered in a form that could not be read: {error}"
        ))
    })?;
    if !matches!(
        value.get("status").and_then(serde_json::Value::as_str),
        Some("user_applications" | "rejected")
    ) {
        return Err(other());
    }
    match serde_json::from_value::<LayerAnswer>(value) {
        Ok(LayerAnswer::UserApplications {
            version,
            applications,
        }) if version == GENERATION_CONTROL_VERSION => Ok(layer_of(applications)),
        Ok(LayerAnswer::Rejected { version, reason }) if version == GENERATION_CONTROL_VERSION => {
            Err(classify_refusal(reason))
        }
        _ => Err(other()),
    }
}

pub fn classify_refusal(reason: String) -> LayerRefusal {
    if BUSY_REFUSALS.iter().any(|busy| reason.contains(busy)) {
        LayerRefusal::Busy(reason)
    } else if !refused_beside_own(&reason).is_empty() {
        LayerRefusal::BesideOwn(reason)
    } else if reason.contains(NO_ROOM_REFUSAL) {
        LayerRefusal::NoRoom(reason)
    } else {
        LayerRefusal::Refused(reason)
    }
}

/// Every entry a [`LayerRefusal::BesideOwn`] refusal names, by ID, with why
/// the broker refused it, in words a person reads.
pub fn refused_beside_own(reason: &str) -> BTreeMap<String, String> {
    reason
        .lines()
        .filter_map(|line| {
            let (entry, why) = line.split_once(REFUSED_BESIDE_OWN)?;
            let identifier = entry.strip_prefix(REFUSED_ENTRY)?.strip_suffix('"')?;
            valid_app_id(identifier).then(|| (identifier.to_owned(), why.trim().to_owned()))
        })
        .filter(|(_, why)| !why.is_empty())
        .collect()
}

pub fn layer_of(applications: Vec<UserApplicationSummary>) -> Layer {
    applications
        .into_iter()
        .map(|summary| {
            (
                summary.id,
                LayerEntry {
                    repository: summary.repository,
                    build_id: summary.build_id,
                    build_inputs: summary.build_inputs,
                    offered: summary.laid_over,
                    preview_suppressed: summary.preview_suppressed,
                },
            )
        })
        .collect()
}

#[cfg(test)]
#[path = "user_layer_tests.rs"]
mod tests;
