//! Final command policy for the fixed native application slice: every arg must match the default
//! recipe (resource handling and web profiles are refused, not stripped). All filesystem checks run
//! on the service worker.

use super::dynamic_launcher_source::{PreparedSource, SourceSnapshot};
use crate::dynamic_launcher::{
    authority::{AuthorizedInstall, LauncherType},
    entry::{ExecPart, ExecTemplate, ValidatedEntry},
    publication::PolicyRefusal,
};
use seeddesk_core::desktop_protocol::{ApplicationSpec, ApplicationValue};
use std::{
    fs::OpenOptions,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

type Result<T> = std::result::Result<T, PolicyRefusal>;

fn literals(template: &ExecTemplate) -> Result<Vec<String>> {
    template
        .arguments()
        .iter()
        .map(|argument| {
            let mut text = String::new();
            for part in &argument.parts {
                match part {
                    ExecPart::Literal(value) => text.push_str(value),
                    ExecPart::Field(_) => return Err(PolicyRefusal::RecipeMismatch),
                }
            }
            Ok(text)
        })
        .collect()
}

fn registered_arguments(spec: &ApplicationSpec) -> Result<Vec<String>> {
    if spec
        .environment
        .values()
        .any(|value| matches!(value, ApplicationValue::LaunchParameter { .. }))
    {
        return Err(PolicyRefusal::RecipeMismatch);
    }
    spec.arguments
        .iter()
        .filter_map(|argument| match argument {
            ApplicationValue::Literal { text } => Some(Ok(text.clone())),
            // Default activation does not fill optional argument slots. Environment
            // locale parameters still come from the normal registry launch path.
            ApplicationValue::OptionalLaunchParameter { .. } => None,
            _ => Some(Err(PolicyRefusal::RecipeMismatch)),
        })
        .collect()
}

fn match_head(path: &str, device: u64, inode: u64) -> Result<()> {
    if !Path::new(path).is_absolute()
        || path[1..]
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(PolicyRefusal::UnboundCommand);
    }
    let named = std::fs::symlink_metadata(path).map_err(|_| PolicyRefusal::ExecutableChanged)?;
    if !named.is_file()
        || named.mode() & 0o111 == 0
        || named.dev() != device
        || named.ino() != inode
    {
        return Err(PolicyRefusal::ExecutableChanged);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| PolicyRefusal::ExecutableChanged)?;
    let metadata = file
        .metadata()
        .map_err(|_| PolicyRefusal::ExecutableChanged)?;
    if !metadata.is_file()
        || metadata.mode() & 0o111 == 0
        || metadata.dev() != device
        || metadata.ino() != inode
    {
        return Err(PolicyRefusal::ExecutableChanged);
    }
    // The prepared source holds the original File and current broker lease;
    // this path is never exported or executed. Only inode correlation is needed
    // here, after the shared worker has checked its complete native revision.
    Ok(())
}

/// Require an exact frozen default argv before replacing it with the one
/// declared durable frontend. This cannot authorize its caller or a source.
pub(super) fn bind(
    source: &PreparedSource,
    approval: &AuthorizedInstall,
    entry: &ValidatedEntry,
    durable_command: &[String],
) -> Result<ValidatedEntry> {
    if approval.caller.runtime.owner != *source.current_source().owner()
        || approval.caller.source != *source.current_source().source()
    {
        return Err(PolicyRefusal::SourceChanged);
    }
    if approval.launcher_type != LauncherType::Application || approval.target.is_some() {
        return Err(PolicyRefusal::TargetMismatch);
    }
    if entry.declares_resource_associations() {
        return Err(PolicyRefusal::RecipeMismatch);
    }
    let arguments = literals(entry.exec())?;
    let (head, tail) = arguments
        .split_first()
        .ok_or(PolicyRefusal::UnboundCommand)?;
    match source.snapshot() {
        SourceSnapshot::Registered { spec, .. } => {
            let receipt = source.receipt().ok_or(PolicyRefusal::ExecutableChanged)?;
            match_head(head, receipt.source.device, receipt.source.inode)?;
            if tail != registered_arguments(spec)? {
                return Err(PolicyRefusal::RecipeMismatch);
            }
            if entry.try_exec().is_some_and(|value| value != head) {
                return Err(PolicyRefusal::RecipeMismatch);
            }
        }
        SourceSnapshot::Installed { selected, .. } => {
            let native = source.native().ok_or(PolicyRefusal::ExecutableChanged)?;
            let expected = ExecTemplate::parse(&selected.application().exec)
                .map_err(|_| PolicyRefusal::RecipeMismatch)?;
            let expected_arguments = literals(&expected)?;
            let absolute = native
                .executable()
                .to_str()
                .ok_or(PolicyRefusal::UnboundCommand)?;
            let same_head = |value: &str| value == expected.executable() || value == absolute;
            if !same_head(head)
                || tail != &expected_arguments[1..]
                || entry.try_exec().is_some_and(|value| !same_head(value))
            {
                return Err(PolicyRefusal::RecipeMismatch);
            }
        }
    }
    entry
        .with_literal_command(durable_command)
        .map_err(|_| PolicyRefusal::UnboundCommand)
}

/// Used before public admission and before an ordinary menu launch. No input
/// template can extend an unsupported source's parameter/field-code scope.
pub(super) fn supported(source: &SourceSnapshot) -> bool {
    match source {
        SourceSnapshot::Registered { spec, .. } => registered_arguments(spec).is_ok(),
        SourceSnapshot::Installed { selected, .. } => {
            ExecTemplate::parse(&selected.application().exec)
                .is_ok_and(|exec| literals(&exec).is_ok())
        }
    }
}

/// An owned entry contains the durable frontend, not an executable capability.
/// Reopening a prepared transaction must match the exact current native source
/// plus its original approved metadata and this generation's fixed frontend.
pub(super) fn validate_owned(
    source: &PreparedSource,
    metadata: &crate::dynamic_launcher::publication::CommittedMetadata,
    entry: &ValidatedEntry,
    command: &[String],
) -> Result<()> {
    if metadata.owner != *source.current_source().owner()
        || metadata.source != *source.current_source().source()
    {
        return Err(PolicyRefusal::SourceChanged);
    }
    if metadata.launcher_type != LauncherType::Application || metadata.target.is_some() {
        return Err(PolicyRefusal::TargetMismatch);
    }
    if !supported(source.snapshot())
        || entry.declares_resource_associations()
        || literals(entry.exec())? != command
        || entry
            .try_exec()
            .is_some_and(|value| command.first().is_none_or(|head| value != head))
    {
        return Err(PolicyRefusal::RecipeMismatch);
    }
    Ok(())
}

#[cfg(test)]
#[path = "dynamic_launcher_recipe_tests.rs"]
mod tests;
