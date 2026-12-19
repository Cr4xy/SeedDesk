//! Typed, finite backing-file probes. All filesystem calls run in the probe.
use crate::store::DiskSignature;
use seeddesk_app_services::localtime;
use seeddesk_app_storage::saved::{self, Why};
use std::{io::ErrorKind, path::Path};

#[derive(Debug)]
pub enum Outcome {
    Unchanged,
    Read {
        text: crate::representation::FileText,
        signature: DiskSignature,
    },
    Missing,
    Unreadable {
        reason: crate::messages::Notice,
        temporary: bool,
        clock: String,
        observed: Option<(u64, u64)>,
    },
}
impl Outcome {
    pub fn failure(reason: impl Into<crate::messages::Notice>, temporary: bool) -> Self {
        Self::Unreadable {
            reason: reason.into(),
            temporary,
            clock: localtime::clock(localtime::now(), &localtime::TimeZone::local()),
            observed: None,
        }
    }
    /// A read that failed. One refused for memory stays temporary, so the
    /// file is looked at again at Notepad's pace while memory may free up.
    fn reader_failure(path: &Path, why: Why) -> Self {
        if let Why::NeedsMemory(shortfall) = why {
            return Self::failure(crate::app::memory_notice(path, shortfall, false), true);
        }
        let temporary = !matches!(why, Why::NotRegular | Why::NotThisDocument(_));
        Self::failure(why.to_string(), temporary)
    }
    fn with_observed(mut self, observed: Option<(u64, u64)>) -> Self {
        if let Self::Unreadable {
            observed: stored, ..
        } = &mut self
        {
            *stored = observed;
        }
        self
    }
}
pub fn probe(
    path: &Path,
    known: Option<DiskSignature>,
    force: bool,
    refused: Option<(u64, u64)>,
) -> Outcome {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Outcome::Missing,
        Err(error) => return Outcome::failure(error.to_string(), true),
    };
    let nanos = metadata
        .modified()
        .ok()
        .map_or(0, crate::store::system_time_nanos);
    let observed = Some((metadata.len(), nanos));
    if !force && refused == observed {
        return Outcome::Unchanged;
    }
    if !metadata.is_file() {
        return Outcome::reader_failure(path, Why::NotRegular).with_observed(observed);
    }
    if !force && refused.is_none() && known.is_some_and(|known| known.matches_file(&metadata)) {
        return Outcome::Unchanged;
    }
    let file = match saved::open_regular(path) {
        Ok(Some(file)) => file,
        Ok(None) => {
            return Outcome::failure(
                crate::messages::notice("The file disappeared while it was being checked", &[]),
                true,
            )
        }
        Err(why) => return Outcome::reader_failure(path, why),
    };
    // 2 = probed file bytes plus the comparison copy of the open document.
    let (bytes, metadata) = match saved::read_regular_file_versioned_admitted(file, 2) {
        Ok(read) => read,
        Err(why) => return Outcome::reader_failure(path, why),
    };
    let signature = DiskSignature::of_metadata(&bytes, &metadata);
    match crate::representation::FileText::decode(bytes) {
        Ok(text) => Outcome::Read { text, signature },
        Err(crate::representation::Refusal::NeedsMemory(shortfall)) => {
            Outcome::failure(crate::app::memory_notice(path, shortfall, false), true)
        }
        Err(crate::representation::Refusal::NotText) => Outcome::failure(
            crate::messages::notice("The file is not text Notepad can edit", &[]),
            false,
        )
        .with_observed(observed),
    }
}
