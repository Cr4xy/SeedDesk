//! The private-term facts a validation's gates are handed
//! (`seeddesk_workflow::private_terms`).
//!
//! A landing's tree check runs the private-terms check
//! (`scripts/private_terms_check.py`) inside the validation sandbox, whose
//! `$HOME` is an empty tmpfs: it could read neither the owner's list, which
//! turns the check on, nor the configuration the other terms come from. The
//! manager reads them as the person, as the Mutator does for a chat, and
//! hands them to the sandbox read-only, so a landing decides exactly as the
//! chat's own gate and a terminal run do.

use super::*;
use seeddesk_workflow::private_terms::{self, Configuration, Sources};

/// The directory below the manager's state directory holding the facts.
const FACTS_DIRECTORY: &str = "private-terms";

/// The configuration of the person this manager runs for. A unit test sees
/// none unless it gives a home of its own.
pub(super) fn private_terms_configuration() -> Option<Configuration> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        Configuration::of_this_user()
    }
}

/// Read the person's facts now and bind them read-only where the check finds
/// them, returning the file to name in [`private_terms::ENVIRONMENT`]; `None`
/// without a configuration to read.
pub(super) fn hand_private_terms(
    command: &mut Command,
    paths: &ManagerPaths,
) -> Result<Option<PathBuf>> {
    let Some(configuration) = &paths.private_terms else {
        return Ok(None);
    };
    let directory = paths.state_directory.join(FACTS_DIRECTORY);
    private_terms::write(
        &directory,
        &private_terms::gather(&Sources::of_this_user_in(configuration)),
    )
    .context("write the private-term facts for the validation")?;
    command
        .arg("--ro-bind")
        .arg(&directory)
        .arg(private_terms::MOUNT);
    Ok(Some(
        Path::new(private_terms::MOUNT).join(private_terms::FILE),
    ))
}
