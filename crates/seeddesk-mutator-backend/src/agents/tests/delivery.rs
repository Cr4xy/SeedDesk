use super::helpers::*;
use super::*;

/// Guards the `expectedTurnId` race when a turn ends before the server reads a steer request.
/// The refused message must be returned for the next turn rather than dropped or misapplied.
#[test]
fn a_refused_steer_hands_its_message_back_to_be_sent_as_the_next_turn() {
    let mut outstanding = BTreeMap::from([(9, "go the other way".to_owned())]);
    assert_eq!(
        codex_steer_answer(
            &mut outstanding,
            &json!({
                "id": 9,
                "error": {"code": -32600, "message": "no active turn to steer"}
            }),
        ),
        Some(CodexSteerAnswer::Refused {
            text: "go the other way".to_owned(),
            detail: "no active turn to steer".to_owned(),
        })
    );
    assert!(
        outstanding.is_empty(),
        "an answered message is no longer waiting for an answer"
    );
}

#[test]
fn an_accepted_steer_keeps_its_message_in_the_turn_it_reached() {
    let mut outstanding = BTreeMap::from([(9, "go the other way".to_owned())]);
    assert_eq!(
        codex_steer_answer(&mut outstanding, &json!({"id": 9, "result": {}})),
        Some(CodexSteerAnswer::Accepted)
    );
    assert!(outstanding.is_empty());
}

#[test]
fn malformed_codex_responses_never_spend_a_steer() {
    for message in [
        json!({"id": 9}),
        json!({"id": 9, "result": null}),
        json!({"id": 9, "error": null}),
        json!({"id": 9, "result": "wrong-shape"}),
    ] {
        let mut outstanding = BTreeMap::from([(9, "must remain durable".to_owned())]);
        assert_eq!(codex_steer_answer(&mut outstanding, &message), None);
        assert_eq!(outstanding.len(), 1);
    }
    let mut malformed_error = BTreeMap::from([(9, "must be returned, never accepted".to_owned())]);
    assert!(matches!(
        codex_steer_answer(
            &mut malformed_error,
            &json!({"id": 9, "error": {"code": -1}}),
        ),
        Some(CodexSteerAnswer::Refused { .. })
    ));
    assert!(malformed_error.is_empty());
}

/// Non-steer messages must reach ordinary turn decoding without swallowing the stream.
/// Server-initiated requests use their own ID sequence and can collide with steer IDs; claiming
/// them would drop the server request and lose the steered message.
#[test]
fn messages_that_answer_no_steer_are_left_for_the_turn_decoder() {
    let mut outstanding = BTreeMap::from([(9, "go the other way".to_owned())]);
    for message in [
        json!({"method": "turn/completed", "params": {"turn": {"status": "completed"}}}),
        json!({"id": 4, "result": {"turn": {"id": "turn-3"}}}),
        json!({"id": 4, "error": {"message": "some other request failed"}}),
        json!({"id": 9, "method": "mcpServer/elicitation/request", "params": {}}),
    ] {
        assert_eq!(codex_steer_answer(&mut outstanding, &message), None);
    }
    assert_eq!(
        outstanding.len(),
        1,
        "a message still waiting for its answer must keep waiting"
    );
}

#[test]
fn agent_input_delivers_a_large_complete_provider_envelope() {
    let text = "large message β\n".repeat(256 * 1024);
    assert!(text.len() > 2 * 1024 * 1024);
    let envelope = turn_start_request(9, "thread", &text, 42, crate::AgentModel::CodexAstra, None);
    let encoded = encode_content_json(&envelope).unwrap();
    let (mut input, receiver) = test_agent_input(1);
    assert_eq!(input.send(encoded, true).unwrap(), Some(1));
    let (mut transport, mut provider) = std::os::unix::net::UnixStream::pair().unwrap();
    let writer = std::thread::spawn(move || {
        let received = receiver.recv().unwrap();
        super::super::process::write_agent_request(&mut transport, &received.bytes).unwrap();
        seeddesk_core::socket_end::end_socket(&transport);
    });
    // A fake provider records what the actual provider writer put on its
    // transport, including its final byte rather than a queue prefix.
    let received = crate::read_content_bytes(&mut provider).unwrap();
    let decoded: Value = serde_json::from_slice(&received).unwrap();
    assert_eq!(decoded, envelope);
    assert!(received.len() > 2 * 1024 * 1024);
    writer.join().unwrap();
}

#[test]
fn json_expansion_preserves_complete_large_content() {
    let text = "\u{0001}".repeat(2 * 1024 * 1024 + 1);
    let envelope = claude_user_message(&text, 42, "ffffffff-ffff-ffff-ffff-ffffffffffff");
    let encoded = encode_content_json(&envelope).unwrap();
    assert!(encoded.len() > 8 * 1024 * 1024);
    let decoded: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded, envelope);
}

#[test]
fn provider_refusal_policy_never_blindly_resubmits_a_failed_turn() {
    assert_eq!(
        refused_dispatch_state(ProviderDeliveryEvidence::SubmitRefused),
        Some(ProviderDispatchState::Refused),
        "turn-start rejection requires an explicit user decision"
    );
    assert_eq!(
        refused_dispatch_state(ProviderDeliveryEvidence::SteerRefused),
        Some(ProviderDispatchState::RetryAfterTurn),
        "a stale steer can become a fresh turn only after the old turn ends"
    );
    assert_eq!(
        refused_dispatch_state(ProviderDeliveryEvidence::Accepted),
        None
    );
}

#[test]
fn daybreak_turns_always_request_the_saved_program_and_concrete_model() {
    for model in AgentModel::DURABLE {
        let request = turn_start_request(4, "thread", "hello", 1000, model, None);
        if let Some(program) = model.codex_access_program() {
            assert_eq!(request["params"]["cyberAccessProgram"], program);
            assert_eq!(request["params"]["model"], model.id());
        } else {
            assert!(request["params"].get("cyberAccessProgram").is_none());
            assert!(request["params"].get("model").is_none());
        }
        assert!(request["params"].get("effort").is_none());
    }
}
