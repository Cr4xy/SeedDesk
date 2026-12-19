use super::*;
use seeddesk_core::desktop_protocol::DesktopServiceProcess;

#[test]
fn accounting_is_requested_only_for_a_valid_descriptor_free_observation() {
    for (body, descriptor, accepted) in [
        (
            serde_json::json!({"service":"resource_accounting","version":1}),
            false,
            true,
        ),
        (
            serde_json::json!({"service":"resource_accounting","version":1}),
            true,
            false,
        ),
        (
            serde_json::json!({"service":"resource_accounting","version":2}),
            false,
            false,
        ),
        (
            serde_json::json!({"service":"resource_accounting","version":1,"extra":true}),
            false,
            false,
        ),
    ] {
        let mut state = tests::desk_state();
        let before = state.clone();
        let action = handle_desktop_service_request(
            &mut state,
            91,
            DesktopServiceRequestSource::Application,
            "observer".into(),
            DesktopApplicationInstance::Launch { serial: 5 },
            DesktopServiceOrigin {
                peer: DesktopServiceProcess {
                    pid: 5,
                    start_ticks: 1,
                    program: "/fixture".into(),
                },
                delegated: None,
                installed_program: None,
                confined_application: None,
                bus_application_id: None,
                service_context: Default::default(),
            },
            serde_json::to_vec(&body).unwrap(),
            descriptor,
        );
        let actions = match action {
            DesktopAction::Batch { actions } => actions,
            action => vec![action],
        };
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(action, DesktopAction::SampleResourceAccounting))
                .count(),
            usize::from(accepted)
        );
        let reply = actions
            .iter()
            .find_map(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { request: 91, body } => {
                    Some(serde_json::from_slice::<serde_json::Value>(body).unwrap())
                }
                _ => None,
            })
            .expect("the observer receives a reply");
        assert_eq!(reply["accepted"], accepted);
        assert_eq!(
            state, before,
            "observing counters changes no desktop policy"
        );
    }
}
