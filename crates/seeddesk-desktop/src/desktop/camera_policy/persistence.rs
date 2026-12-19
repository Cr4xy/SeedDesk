use super::super::PersistentState;
use super::*;
use seeddesk_core::desktop_protocol::PersistentWriteId;
pub(crate) fn camera_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let mut prefs = persistent_state(state).camera.clone();
    let before = prefs.clone();
    let saved = serde_json::from_value::<PersistentState>(saved.clone())
        .ok()
        .map(|state| state.camera);
    let effects =
        generation
            .camera
            .saved_write(&mut prefs, request, saved.as_ref(), error.is_some());
    if prefs != before {
        update_persistent_state(state, |state| state.camera = prefs);
    }
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_portal_policy::camera_policy::persistence::fixture::*;
    #[test]
    fn camera_save_failure_rolls_back_only_camera_preferences() {
        let (authority, prefs, tag) = remember(CameraConsentChoice::RememberAllow);
        let mut state = super::super::super::tests::desk_state();
        super::super::super::update_generation_state(&mut state, |generation| {
            generation.camera = authority
        });
        update_persistent_state(&mut state, |persistent| {
            persistent.camera = prefs;
            persistent.hidden_bars.insert("output-kept".into());
        });
        let saved = serde_json::to_value(persistent_state(&state).as_ref()).unwrap();
        let action = camera_preferences_saved(&mut state, Some(tag), &saved, Some("write failed"));
        assert!(persistent_state(&state).camera.entries.is_empty());
        assert!(persistent_state(&state).hidden_bars.contains("output-kept"));
        assert!(matches!(
            generation_state(&state).camera.persistence_status(),
            CameraPersistenceStatus::Failed { .. }
        ));
        let DesktopAction::AnswerDesktopServiceRequest { request: 10, body } = action else {
            panic!("failed write must deliver its terminal refusal");
        };
        assert_eq!(
            decode_camera::<CameraReply>(&body).unwrap(),
            CameraReply::Refused {
                reason: CameraError::PersistenceFailed
            }
        );
    }
}
