//! The generation-authorized Control app protocol over the existing desktop
//! service relay. The broker sees opaque bounded bytes, never these choices.
use super::{Preferences, Snapshot};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub service: String,
    pub version: u32,
    pub operation: Operation,
}
impl Request {
    pub fn new(operation: Operation) -> Self {
        Self {
            service: "appearance".into(),
            version: 1,
            operation,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Query,
    Apply {
        expected: u64,
        preferences: Preferences,
    },
    Import {
        path: String,
    },
    Poll {
        job: u64,
    },
}
/// Logical screen layout entry; mirrored outputs are excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub name: String,
    pub x: i32,
    pub y: i32,
    /// The screen's size in the same layout `x` and `y` are measured in,
    /// which on a scaled screen is fewer than its own pixels.
    pub width: u32,
    pub height: u32,
    /// How many pixels the screen itself shows, turned the way it stands.
    /// This is its resolution: a 4K screen at 200% is 3840×2160 here and
    /// 1920×1080 above.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub scale_percent: u32,
    pub selected: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Current {
        snapshot: Snapshot,
        outputs: Vec<Output>,
        warnings: Vec<String>,
    },
    Pending {
        job: u64,
    },
    Imported {
        asset: String,
        width: u32,
        height: u32,
    },
    Saved {
        snapshot: Snapshot,
    },
    Unavailable {
        reason: String,
    },
}

/// `Reply::Unavailable` reason when a polled job's desktop reloaded mid-flight.
/// Callers can retry automatically or detect this via `reloaded` to show tailored guidance.
pub const RELOADED: &str = "The desktop was reloaded; ask again.";

#[must_use]
pub fn reloaded(reason: &str) -> bool {
    reason == RELOADED
}

/// `Reply::Unavailable` reason when newer requests displaced a polled job's result slot before it
/// was collected.
/// Does not indicate whether the original change was saved; detect via `replaced` to message
/// callers accurately.
pub const REPLACED: &str = "This appearance change was replaced by a newer one.";

#[must_use]
pub fn replaced(reason: &str) -> bool {
    reason == REPLACED
}

/// Desktop long-polls Poll until done or bounded timeout; callers do not sleep between polls.
#[must_use]
pub fn next_after(reply: &Reply) -> Option<Operation> {
    match reply {
        Reply::Pending { job } => Some(Operation::Poll { job: *job }),
        _ => None,
    }
}

/// Drives `operation` through `call` and follows `next_after` with Poll requests until the desktop
/// finishes.
/// Checks `more()` before each subsequent Poll; if `more()` returns `false`, returns the last
/// `Reply::Pending`.
pub fn exchange<E>(
    operation: Operation,
    mut call: impl FnMut(Operation) -> Result<Reply, E>,
    mut more: impl FnMut() -> bool,
) -> Result<Reply, E> {
    let mut reply = call(operation)?;
    while let Some(next) = next_after(&reply) {
        if !more() {
            break;
        }
        reply = call(next)?;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_answer_is_followed_by_polls_for_its_job() {
        assert!(matches!(
            next_after(&Reply::Pending { job: 4 }),
            Some(Operation::Poll { job: 4 })
        ));
        for answered in [
            Reply::Saved {
                snapshot: Snapshot::default(),
            },
            Reply::Unavailable {
                reason: "no".into(),
            },
        ] {
            assert!(next_after(&answered).is_none());
        }
        let mut asked = Vec::new();
        let mut answers = vec![
            Reply::Pending { job: 4 },
            Reply::Pending { job: 4 },
            Reply::Saved {
                snapshot: Snapshot::default(),
            },
        ]
        .into_iter();
        let reply = exchange(
            Operation::Query,
            |operation| {
                asked.push(serde_json::to_value(operation).unwrap()["kind"].clone());
                Ok::<_, ()>(answers.next().unwrap())
            },
            || true,
        )
        .unwrap();
        assert!(matches!(reply, Reply::Saved { .. }));
        assert_eq!(asked, ["query", "poll", "poll"]);
        let reply = exchange(
            Operation::Query,
            |_| Ok::<_, ()>(Reply::Pending { job: 5 }),
            || false,
        )
        .unwrap();
        assert!(matches!(reply, Reply::Pending { job: 5 }));
    }
    #[test]
    fn control_requests_round_trip_and_reject_extra_fields() {
        for operation in [
            Operation::Query,
            Operation::Import {
                path: "/fixture/image.png".into(),
            },
            Operation::Poll { job: 7 },
            Operation::Apply {
                expected: 2,
                preferences: Preferences::default(),
            },
        ] {
            let value = serde_json::to_value(Request::new(operation)).unwrap();
            let round_trip: Request = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(round_trip).unwrap(), value);
            let mut unknown = value;
            unknown["unexpected"] = true.into();
            assert!(serde_json::from_value::<Request>(unknown).is_err());
        }
    }
}
