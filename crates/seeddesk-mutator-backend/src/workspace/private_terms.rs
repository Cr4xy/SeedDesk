//! The private-term facts a chat's sandbox is handed
//! (`seeddesk_workflow::private_terms`): read as the person for the agent's
//! tools and every gate, since the sandbox cannot read the configuration they
//! come from, and mounted read-only at [`MOUNT`].

use anyhow::Result;
use seeddesk_workflow::private_terms::{gather, write, Sources};
use std::path::{Path, PathBuf};

pub use seeddesk_workflow::private_terms::{ENVIRONMENT, FILE, MOUNT};

/// Read this user's facts and write them for the chat `identity` below
/// `private_state_directory`, returning the directory a sandbox mounts at
/// [`MOUNT`]. `None` without a home to read them from.
pub fn write_for_chat(private_state_directory: &Path, identity: &str) -> Result<Option<PathBuf>> {
    // A test reads the facts of its own sealed home, never the person's.
    #[cfg(any(test, feature = "test-support"))]
    if !crate::is_sealed_test_process() {
        return Ok(None);
    }
    let Some(sources) = Sources::of_this_user() else {
        return Ok(None);
    };
    let directory = private_state_directory.join("private-terms").join(identity);
    write(&directory, &gather(&sources))?;
    Ok(Some(directory))
}
