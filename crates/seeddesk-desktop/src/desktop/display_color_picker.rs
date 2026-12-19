use super::*;
use seeddesk_core::desktop_protocol::{DesktopServiceProcess, PhysicalOutputTarget};

pub(super) const COLOR_PROFILE_QUESTION_HANDLE: &str =
    "/org/freedesktop/portal/desktop/request/settings/display_color";

pub(super) fn begin_color_profile_picker(
    state: &mut DesktopState,
    target: PhysicalOutputTarget,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    if !color_controls_ready(state)
        || generation.authentication.is_some()
        || generation.portal_file_chooser.is_some()
        || generation.portal_print.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_color.is_some()
    {
        generation.display_color.notice = Some(
            ui_static("Finish the open file question or display trial before importing.")
                .to_owned(),
        );
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    cancel_color_import(state);
    generation = owned_generation_state(state);
    generation.display_color.import_target = Some(target);
    let filter = portal::FileChooserFilter {
        label: ui_static("ICC color profiles").to_owned(),
        rules: vec![
            portal::FileChooserFilterRule {
                kind: 0,
                pattern: "*.icc".to_owned(),
            },
            portal::FileChooserFilterRule {
                kind: 0,
                pattern: "*.icm".to_owned(),
            },
        ],
    };
    let question = portal::FileChooserRequest {
        parent_window: String::new(),
        title: ui_static("Choose an SDR display profile").to_owned(),
        accept_label: Some(ui_static("Import").to_owned()),
        modal: false,
        kind: portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: false,
        },
        filters: vec![filter.clone()],
        current_filter: Some(filter),
        choices: Vec::new(),
        current_folder: None,
        current_file: None,
        current_name: None,
    };
    // This internal question has no broker service request or external asker.
    // The helper's authenticated launch still must claim the minted ticket.
    let pid = std::process::id();
    let instance = DesktopApplicationInstance::Process {
        pid,
        start_ticks: 0,
    };
    let origin = DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        peer: DesktopServiceProcess {
            pid,
            start_ticks: 0,
            program: "SeedDesk".to_owned(),
        },
        delegated: None,
        bus_application_id: None,
        service_context: Default::default(),
    };
    let result = begin_portal_file_chooser(
        state,
        FileChooserStart {
            broker_request: 0,
            request_handle: COLOR_PROFILE_QUESTION_HANDLE.to_owned(),
            application_id: SETTINGS_APPLICATION_ID.to_owned(),
            application_instance: instance,
            origin,
            request: question,
            asker: FileQuestionAsker::DisplayColor,
            places: Vec::new(),
        },
    );
    match result {
        Ok((chooser, launch)) => {
            generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
            generation.portal_file_chooser = Some(chooser);
            generation.display_color.notice = None;
            write_generation_state(state, generation);
            launch
        }
        Err(_) => {
            generation.display_color.import_target = None;
            generation.display_color.notice = Some(ui_static("File Explorer could not open to choose a profile. Restore File Explorer and try again.").to_owned());
            write_generation_state(state, generation);
            DesktopAction::None
        }
    }
}

pub(super) fn validate_display_color_state(state: &DesktopState) -> Result<()> {
    persistent_state(state).display_color.validate()?;
    anyhow::ensure!(
        color_references(state).len() <= MAX_DISPLAY_PROFILES,
        "display profile references exceed their cache bound"
    );
    let color = &generation_state(state).display_color;
    if let Some(draft) = &color.draft {
        draft.validate().or_else(|error| {
            // Allow temporary equal schedule endpoints while editing; Apply stays disabled.
            if draft.mode == NightLightMode::Scheduled && draft.start_minute == draft.end_minute {
                let mut checked = draft.clone();
                checked.mode = NightLightMode::Off;
                checked.validate()
            } else {
                Err(error)
            }
        })?;
    }
    anyhow::ensure!(
        color.session_profiles.len() <= MAX_DISPLAY_PROFILES
            && color
                .draft_session_profiles
                .as_ref()
                .is_none_or(|profiles| profiles.len() <= MAX_DISPLAY_PROFILES),
        "too many session display profiles"
    );
    anyhow::ensure!(
        color
            .notice
            .as_ref()
            .is_none_or(|notice| notice.len() <= 2048),
        "display color notice exceeds its bound"
    );
    for binding in color
        .session_profiles
        .iter()
        .chain(color.draft_session_profiles.iter().flatten())
    {
        anyhow::ensure!(
            binding.target.monitor_fingerprint.is_none()
                && valid_color_fingerprint(&binding.profile),
            "invalid session-only display profile"
        );
    }
    Ok(())
}
