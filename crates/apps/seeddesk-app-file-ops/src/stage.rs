//! The hidden folder beside a destination that a transfer is finished in before it takes its name,
//! recorded so that one a crash left is removed when File Explorer next starts.

use std::fs::File;
use std::path::Path;

use crate::archive::workspaces;
use crate::explorer_locale::{self as ui, Presented};

pub(crate) struct Stage {
    pub(crate) claim: Option<workspaces::Claim>,
    pub file: File,
}

fn unprepared(error: std::io::Error) -> Presented {
    ui::format_presented(
        "stage.prepare.failed",
        &[("error", &error.to_string())],
        "File operation failed",
        error.to_string(),
    )
}

impl Stage {
    /// Make one in the held folder `into`, which the person knows as `logical`.
    pub fn beside(into: &File, logical: &Path) -> Result<Self, Presented> {
        let records = workspaces::records()
            .ok_or_else(|| Presented::from(ui::owned("stage.no_records", &[])))?;
        let folder = into.try_clone().map_err(unprepared)?;
        let mut claim = workspaces::Claim::in_folder(&records, "transfer", folder, logical)
            .map_err(unprepared)?;
        match claim.make_on_any_filesystem() {
            Ok(file) => {
                // FAT, exFAT and NTFS take every mode from their mount, so a refusal is as fine
                // as it is for an ordinary copy.
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o700));
                Ok(Self {
                    claim: Some(claim),
                    file,
                })
            }
            Err(error) => {
                if claim.may_hold_workspace() {
                    claim.keep();
                }
                Err(unprepared(error))
            }
        }
    }

    /// Remove the stage and whatever is left in it; one that cannot be
    /// removed now keeps its record for the next start.
    pub fn discard(&mut self) {
        if let Some(claim) = self.claim.take() {
            if claim.remove().is_err() {
                claim.keep();
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.discard();
    }
}
