//! Ordinary activation policy for validated owned launchers. Public selector
//! metadata and cached rows confer neither caller identity nor foreground
//! permission. The existing registry, image/lease and activation paths decide.
use super::dynamic_launcher_source::{PreparedSource, SourceSnapshot};
use super::*;
use crate::dynamic_launcher::{authority::LauncherType, publication::CommittedMetadata};

/// Effective catalog row captured on the input thread. The IO worker verifies
/// the owned bundle; this receipt only fences the original XDG selection.
#[derive(Clone)]
pub(super) struct Selection {
    application: program::Application,
    revision: u64,
}
impl Selection {
    pub(super) fn capture(root: &Path, id: &str) -> Option<Self> {
        if program::catalog_refresh_pending() {
            return None;
        }
        let application = program::cached_entry_launch(id)?;
        if application.desktop_id != id.strip_suffix(".desktop")?
            || application.desktop_file.as_deref()
                != Some(root.join("applications").join(id).as_path())
        {
            return None;
        }
        Some(Self {
            application,
            revision: program::catalog_revision(),
        })
    }
    pub(super) fn current(&self) -> bool {
        !program::catalog_refresh_pending()
            && self.revision == program::catalog_revision()
            && program::cached_entry_launch(&self.application.desktop_id).as_ref()
                == Some(&self.application)
    }
    /// Worker-side argv comparison after the exact owned export and immutable
    /// bundle were verified. No catalog lookup or second parser happens here.
    pub(super) fn matches_icon(&self, path: &Path) -> bool {
        Path::new(&self.application.icon) == path
    }
    pub(super) fn matches_command(&self, command: &[String]) -> bool {
        self.application.command == command
    }
}

pub(super) fn launch(
    state: &DesktopState,
    source: &PreparedSource,
    metadata: &CommittedMetadata,
    activation_source: LaunchActivationSource,
) -> Option<DesktopAction> {
    launch_at(
        source,
        metadata,
        *shell_outputs(state).first()?,
        activation_source,
    )
}

pub(super) fn launch_at(
    source: &PreparedSource,
    metadata: &CommittedMetadata,
    output: ShellOutput,
    activation_source: LaunchActivationSource,
) -> Option<DesktopAction> {
    if metadata.owner != *source.current_source().owner()
        || metadata.source != *source.current_source().source()
        || metadata.launcher_type != LauncherType::Application
        || metadata.target.is_some()
        || !source.snapshot().current_owner(&metadata.owner)
        || !super::dynamic_launcher_recipe::supported(source.snapshot())
    {
        return None;
    }
    let (id, rectangle, size, parameters, target) = match source.snapshot() {
        SourceSnapshot::Registered { spec, .. } => {
            let applications = catalog_applications();
            let app = applications.iter().find(|app| app.id == spec.id)?;
            if repository_program_spec(app) != **spec {
                return None;
            }
            (
                spec.id.as_str(),
                centered_in_work_area(output, app.width, app.height),
                LaunchSize::Desktop,
                BTreeMap::new(),
                LaunchActivationTarget::RegisteredApplication,
            )
        }
        SourceSnapshot::Installed { selected, .. } => {
            let native = source.native()?;
            let mut argv = selected
                .application()
                .command
                .iter()
                .map(|part| part.as_bytes().to_vec())
                .collect::<Vec<_>>();
            *argv.first_mut()? = native.executable().as_os_str().as_encoded_bytes().to_vec();
            (
                DESKTOP_ENTRY_APPLICATION_ID,
                centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
                LaunchSize::Program,
                desktop_command_parameters(&argv, None)?,
                LaunchActivationTarget::ApplicationId {
                    app_id: metadata.owner.namespace.clone(),
                },
            )
        }
    };
    let mut operation = launch_application_with_activation_source(
        id,
        rectangle,
        size,
        parameters,
        target,
        activation_source,
    );
    let DesktopAction::LaunchApplication {
        parameters,
        image_declaration,
        required_executable,
        ..
    } = &mut operation
    else {
        return None;
    };
    if validate_launch_parameters(source.snapshot().spec(), parameters).is_err() {
        return None;
    }
    *image_declaration = Some(source.declaration());
    *required_executable = source.receipt().map(|receipt| receipt.reference.clone());
    Some(operation)
}
