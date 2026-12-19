use super::*;

#[test]
fn a_running_turn_takes_the_message_written_into_it() {
    for (status, note) in [
        (ChatStatus::Waiting, "a request that has not been answered"),
        (ChatStatus::Streaming, "an answer arriving now"),
        (ChatStatus::Stalled, "a turn that has gone quiet"),
        (
            ChatStatus::TransportProblem("network".to_owned()),
            "a turn whose network dropped",
        ),
    ] {
        assert_eq!(
            message_disposition(&status, true, true),
            MessageDisposition::Steer,
            "{note} is still a turn its agent is reading input for"
        );
    }
}

#[test]
fn a_chat_between_turns_opens_the_next_one() {
    assert_eq!(
        message_disposition(&ChatStatus::Ready, false, false),
        MessageDisposition::Submit
    );
}

/// The states an agent leaves on its own hold the message instead of
/// dropping it: a handshake that has not been answered, and a Codex turn
/// whose identity has not been announced yet.
#[test]
fn a_message_an_agent_cannot_take_yet_waits_rather_than_vanishing() {
    assert_eq!(
        message_disposition(&ChatStatus::Connecting, false, false),
        MessageDisposition::Hold
    );
    assert_eq!(
        message_disposition(&ChatStatus::Waiting, true, false),
        MessageDisposition::Hold,
        "a turn that cannot be named yet cannot be steered yet"
    );
}

#[test]
fn a_dead_agent_takes_no_message_at_all() {
    assert_eq!(
        message_disposition(&ChatStatus::Failed("gone".to_owned()), false, false),
        MessageDisposition::Refuse
    );
    assert_eq!(
        message_disposition(&ChatStatus::Failed("gone".to_owned()), true, true),
        MessageDisposition::Refuse,
        "a chat whose process is gone cannot be steered by a stale turn flag"
    );
}

/// Steering names the turn it is meant for. A turn that ended before the
/// app server read the request must not be confused with whatever runs
/// next, which is exactly what `expectedTurnId` prevents.
#[test]
fn codex_steering_names_the_thread_and_the_turn_it_is_meant_for() {
    let request = turn_steer_request(9, "thread-7", "turn-3", "go the other way", SENT_AT);
    assert_eq!(request.pointer("/method"), Some(&json!("turn/steer")));
    assert_eq!(request.pointer("/id"), Some(&json!(9)));
    assert_eq!(
        request.pointer("/params/threadId"),
        Some(&json!("thread-7"))
    );
    assert_eq!(
        request.pointer("/params/expectedTurnId"),
        Some(&json!("turn-3"))
    );
    assert_eq!(
        request.pointer("/params/input"),
        Some(&json!([{
            "type": "text",
            "text": message_with_send_time("go the other way", SENT_AT)
        }]))
    );
}

#[test]
fn codex_opening_a_turn_carries_only_the_thread_and_the_message() {
    let request = turn_start_request(
        4,
        "thread-7",
        "start here",
        SENT_AT,
        crate::AgentModel::CodexAstra,
        None,
    );
    assert_eq!(request.pointer("/method"), Some(&json!("turn/start")));
    assert_eq!(request.pointer("/id"), Some(&json!(4)));
    assert_eq!(
        request.pointer("/params/threadId"),
        Some(&json!("thread-7"))
    );
    assert_eq!(
        request.pointer("/params/input"),
        Some(&json!([{
            "type": "text",
            "text": message_with_send_time("start here", SENT_AT)
        }]))
    );
    assert_eq!(
        request.pointer("/params/expectedTurnId"),
        None,
        "opening a turn cannot name one that does not exist yet"
    );
}

/// Claude's CLI expects this same user-message shape for both new and mid-turn input and echoes our
/// message name back so either can be acknowledged.
#[test]
fn claude_writes_the_bounded_named_user_message_shape() {
    let message = claude_user_message("go the other way", SENT_AT, "command-7");
    assert_eq!(message.pointer("/type"), Some(&json!("user")));
    assert_eq!(message.pointer("/uuid"), Some(&json!("command-7")));
    assert_eq!(message.pointer("/message/role"), Some(&json!("user")));
    assert_eq!(
        message.pointer("/message/content"),
        Some(&json!([{
            "type": "text",
            "text": message_with_send_time("go the other way", SENT_AT)
        }]))
    );
    assert_ne!(
        claude_command_uuid(),
        claude_command_uuid(),
        "every frame is named apart from every other one"
    );
}

#[test]
fn provider_delivery_evidence_distinguishes_acceptance_from_rejection() {
    let mut steers = BTreeMap::new();
    steers.insert(17, "redirect the turn".to_owned());
    assert_eq!(
        codex_delivery_evidence(None, &steers, &json!({"id": 17, "result": {}})),
        ProviderDeliveryEvidence::Accepted
    );
    assert_eq!(
        codex_delivery_evidence(
            None,
            &steers,
            &json!({"id": 17, "error": {"message": "turn ended"}}),
        ),
        ProviderDeliveryEvidence::SteerRefused,
        "a refused steer must retain its exact durable outbox entry"
    );
    assert_eq!(
        codex_delivery_evidence(
            Some(23),
            &BTreeMap::new(),
            &json!({"id": 23, "error": {"message": "bad request"}}),
        ),
        ProviderDeliveryEvidence::SubmitRefused,
        "a failed turn-start response is not provider acceptance"
    );
    assert_eq!(
        codex_delivery_evidence(
            Some(23),
            &BTreeMap::new(),
            &json!({"id": 23, "method": "server/request"}),
        ),
        ProviderDeliveryEvidence::None,
        "server request IDs may collide with client request IDs"
    );
    assert_eq!(
        codex_delivery_evidence(
            Some(23),
            &BTreeMap::new(),
            &json!({"id": 23, "result": {"turn": {"id": "turn-23"}}}),
        ),
        ProviderDeliveryEvidence::Accepted
    );
    for malformed in [
        json!({"id": 23}),
        json!({"id": 23, "result": {}}),
        json!({"id": 23, "result": null}),
        json!({"id": 23, "error": null}),
    ] {
        assert_eq!(
            codex_delivery_evidence(Some(23), &BTreeMap::new(), &malformed),
            ProviderDeliveryEvidence::None,
            "malformed turn-start response must retain Unknown delivery: {malformed}"
        );
    }
    assert_eq!(
        codex_delivery_evidence(
            Some(23),
            &BTreeMap::new(),
            &json!({"id": 23, "error": {"code": -1}}),
        ),
        ProviderDeliveryEvidence::SubmitRefused,
        "a malformed but non-null error is never a success"
    );
    assert_eq!(
        gemini_delivery_evidence(
            Some("session-1"),
            Some(41),
            None,
            Some(MessageDisposition::Submit),
            &json!({"jsonrpc": "2.0", "id": 41, "result": {"stopReason": "end_turn"}})
        ),
        ProviderDeliveryEvidence::Accepted
    );
    assert_eq!(
        gemini_delivery_evidence(
            Some("session-1"),
            Some(41),
            None,
            Some(MessageDisposition::Submit),
            &json!({"jsonrpc": "2.0", "id": 41, "error": {"code": -1, "message": "refused"}})
        ),
        ProviderDeliveryEvidence::SubmitRefused
    );
    assert_eq!(
        gemini_delivery_evidence(
            Some("session-1"),
            Some(41),
            None,
            Some(MessageDisposition::Submit),
            &json!({"jsonrpc": "2.0", "id": 42, "result": {}})
        ),
        ProviderDeliveryEvidence::None
    );
    for malformed in [
        json!({"jsonrpc": "2.0", "id": 41}),
        json!({"jsonrpc": "2.0", "id": 41, "result": {}}),
        json!({"jsonrpc": "2.0", "id": 41, "result": null}),
        json!({"jsonrpc": "2.0", "id": 41, "error": null}),
        json!({"jsonrpc": "2.0", "id": 41, "error": {"message": "missing code"}}),
        json!({"jsonrpc": "2.0", "id": 41, "result": {"stopReason": "end_turn"}, "error": {"code": -1, "message": "conflict"}}),
        json!({"id": 41, "result": {"stopReason": "end_turn"}}),
    ] {
        assert_eq!(
            gemini_delivery_evidence(
                Some("session-1"),
                Some(41),
                None,
                Some(MessageDisposition::Submit),
                &malformed
            ),
            ProviderDeliveryEvidence::None,
            "malformed ACP response must retain Unknown delivery: {malformed}"
        );
    }
    let terminal = json!({"type": "result", "subtype": "success"});
    assert_eq!(
        claude_delivery_evidence(None, Some(MessageDisposition::Submit), &terminal),
        ProviderDeliveryEvidence::Accepted,
        "the result follows the frame that opened its turn"
    );
    assert_eq!(
        claude_delivery_evidence(None, Some(MessageDisposition::Steer), &terminal),
        ProviderDeliveryEvidence::None,
        "a result already emitted on Claude's reader cannot spend a later writer acknowledgement"
    );
    let lifecycle = |command: &str, state: &str| json!({"type": "command_lifecycle", "command_uuid": command, "state": state});
    for (state, evidence) in [
        ("queued", ProviderDeliveryEvidence::Accepted),
        ("started", ProviderDeliveryEvidence::Accepted),
        ("completed", ProviderDeliveryEvidence::Accepted),
        ("cancelled", ProviderDeliveryEvidence::SteerRefused),
        ("discarded", ProviderDeliveryEvidence::SteerRefused),
        (
            "something-this-window-does-not-know",
            ProviderDeliveryEvidence::None,
        ),
    ] {
        assert_eq!(
            claude_delivery_evidence(
                Some("frame-3"),
                Some(MessageDisposition::Steer),
                &lifecycle("frame-3", state)
            ),
            evidence,
            "a mid-turn frame the CLI reports as {state} is {evidence:?}"
        );
    }
    assert_eq!(
        claude_delivery_evidence(
            Some("frame-3"),
            Some(MessageDisposition::Steer),
            &lifecycle("frame-2", "queued")
        ),
        ProviderDeliveryEvidence::None,
        "an earlier frame's acknowledgement never spends the one in flight"
    );
    for malformed in [
        json!({"type": "command_lifecycle", "state": "queued"}),
        json!({"type": "command_lifecycle", "command_uuid": "frame-3"}),
        json!({"type": "command_lifecycle", "command_uuid": 3, "state": "queued"}),
        json!({"type": "command_lifecycle", "command_uuid": "frame-3", "state": null}),
    ] {
        assert_eq!(
            claude_delivery_evidence(Some("frame-3"), Some(MessageDisposition::Steer), &malformed),
            ProviderDeliveryEvidence::None,
            "a lifecycle message that names no frame acknowledges none: {malformed}"
        );
    }
    assert_eq!(
        message_disposition(&ChatStatus::Streaming, true, false),
        MessageDisposition::Hold,
        "a Claude CLI that has never named a frame back holds the message for the next turn"
    );
    assert_eq!(
        message_disposition(&ChatStatus::Streaming, true, true),
        MessageDisposition::Steer,
        "once it has, input typed during a turn joins that turn"
    );
}
