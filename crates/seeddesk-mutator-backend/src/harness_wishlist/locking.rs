//! This replaceable package owns its lock purpose and bounded acquisition
//! record. No standing binary needs a new enum variant to name a wishlist.

use crate::store::{
    acquire_private_flock, PrivateFlockGuard, PrivateFlockSpec, PrivateLockPurpose,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    Contribute,
    Delete,
    PrepareChat,
}

impl PrivateLockPurpose for Purpose {
    fn label(self) -> &'static str {
        match self {
            Self::Contribute => "record a contribution",
            Self::Delete => "delete an entry",
            Self::PrepareChat => "create a chat from an entry",
        }
    }
}

/// Held until dropped; the drop unlocks the open file description itself, so
/// a child another thread was forking meanwhile does not keep the wishlist
/// locked until its exec.
pub(super) type Guard = PrivateFlockGuard;

const SPEC: PrivateFlockSpec = PrivateFlockSpec {
    file_name: "mutation.lock",
    not_private_file: "The wishlist lock is not a private regular file.",
    lock_error: "Could not lock the harness wishlist",
    contended_event: "mutator_wishlist_lock_contended",
    busy_subject: "The harness wishlist is busy",
    core_purpose: None,
};

pub(super) fn acquire(directory: &Path, purpose: Purpose) -> Result<Guard> {
    acquire_private_flock(directory, purpose, &SPEC)
}
