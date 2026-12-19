use super::helpers::*;
use super::*;

fn leaked_capacity(bytes: usize) -> &'static AgentEventCapacity {
    Box::leak(Box::new(AgentEventCapacity::new(bytes)))
}

#[test]
fn agent_protocol_line_reader_never_reads_past_its_bound() {
    let mut reader = BufReader::new(io::Cursor::new(b"123456789\nnext\n"));
    let mut line = Vec::new();
    let error = read_bounded_agent_line(&mut reader, &mut line, 8).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(line, b"123456789");
}

#[test]
fn agent_protocol_line_reader_accepts_the_exact_limit() {
    let mut reader = BufReader::new(io::Cursor::new(b"1234567\nnext\n"));
    let mut line = Vec::new();
    assert_eq!(
        read_bounded_agent_line(&mut reader, &mut line, 8).unwrap(),
        8
    );
    assert_eq!(line, b"1234567\n");
    assert_eq!(
        read_bounded_agent_line(&mut reader, &mut line, 8).unwrap(),
        5
    );
    assert_eq!(line, b"next\n");
}

#[test]
fn agent_protocol_line_reader_bounds_an_unterminated_stream() {
    let mut reader = BufReader::new(io::Cursor::new(vec![b'x'; 1024]));
    let mut line = Vec::new();
    assert_eq!(
        read_bounded_agent_line(&mut reader, &mut line, 31)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(line.len(), 32, "only limit plus one byte is retained");
}

#[test]
fn agent_protocol_line_reader_rejects_a_final_unterminated_frame() {
    let mut reader = BufReader::new(io::Cursor::new(b"{}"));
    let mut line = Vec::new();
    assert_eq!(
        read_bounded_agent_line(&mut reader, &mut line, 8)
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(line, b"{}");
    assert_eq!(
        read_bounded_agent_line(&mut reader, &mut line, 8).unwrap(),
        0
    );
    assert!(line.is_empty());
}

#[test]
fn expired_agent_poll_budget_touches_no_queued_event() {
    let (sender, receiver) = mpsc::sync_channel(1);
    sender.send(7).unwrap();
    let budget = AgentPollBudget {
        remaining: usize::MAX,
        deadline: seeddesk_core::clock::behaviour(),
    };
    assert!(!budget.has_room());
    assert_eq!(receiver.try_recv().unwrap(), 7);
}

#[test]
fn agent_event_queue_applies_backpressure_at_its_exact_capacity() {
    let (sender, _receiver) = mpsc::sync_channel(MAX_QUEUED_AGENT_EVENTS);
    for index in 0..MAX_QUEUED_AGENT_EVENTS {
        sender.try_send(index).unwrap();
    }
    assert!(matches!(
        sender.try_send(MAX_QUEUED_AGENT_EVENTS),
        Err(TrySendError::Full(MAX_QUEUED_AGENT_EVENTS))
    ));
}

#[test]
fn agent_event_byte_budget_is_process_wide_and_released_on_drop() {
    let capacity = leaked_capacity(10);
    let six = capacity.try_reserve(6).unwrap();
    let four = capacity.try_reserve(4).unwrap();
    assert!(capacity.try_reserve(1).is_none());
    drop(six);
    let replacement = capacity.try_reserve(6).unwrap();
    assert!(capacity.try_reserve(1).is_none());
    drop(four);
    drop(replacement);
    assert!(capacity.try_reserve(10).is_some());
    assert!(capacity.reserve(11).is_none());
}

#[test]
fn blocked_agent_reader_resumes_when_the_ui_releases_bytes() {
    use super::super::events::AgentCapacityStep;
    let capacity = leaked_capacity(8);
    let held = capacity.reserve(8).unwrap();
    capacity.script_waits(vec![AgentCapacityStep {
        notification: true,
        action: Box::new(move || drop(held)),
    }]);
    let released = capacity.reserve(1).unwrap();
    assert_eq!(capacity.scripted_events(), [(true, 8), (false, 0)]);
    assert!(
        capacity.try_reserve(8).is_none(),
        "the resumed reader holds one byte"
    );
    drop(released);
    assert!(capacity.try_reserve(8).is_some());
}

#[test]
fn agent_reader_rechecks_full_capacity_after_a_spurious_wake() {
    use super::super::events::AgentCapacityStep;
    let capacity = leaked_capacity(8);
    let held = capacity.reserve(8).unwrap();
    capacity.script_waits(vec![
        AgentCapacityStep {
            notification: false,
            action: Box::new(|| {}),
        },
        AgentCapacityStep {
            notification: true,
            action: Box::new(move || drop(held)),
        },
    ]);
    let released = capacity.reserve(1).unwrap();
    assert_eq!(
        capacity.scripted_events(),
        [(true, 8), (true, 8), (false, 0)]
    );
    assert!(capacity.try_reserve(8).is_none());
    drop(released);
}

#[test]
fn agent_input_queue_never_blocks_the_wayland_thread() {
    let (mut input, receiver) = test_agent_input(1);
    input.send(b"first\n".to_vec(), false).unwrap();
    input.begin_turn(17).unwrap();
    let error = input.send(b"second\n".to_vec(), false).unwrap_err();
    assert!(error.to_string().contains("queue is full"), "{error:#}");
    assert_eq!(input.pending_fence, Some(17));

    let first = receiver.try_recv().unwrap();
    assert_eq!(first.bytes, b"first\n");
    assert_eq!(first.diagnostic_fence, None);
    input.send(b"second\n".to_vec(), false).unwrap();
    let second = receiver.try_recv().unwrap();
    assert_eq!(second.bytes, b"second\n");
    assert_eq!(second.diagnostic_fence, Some(17));
}

/// Unprompted turns have no outgoing request to carry the diagnostic boundary, so the fence travels
/// alone without writing to the agent or tracking delivery.
/// A refused fence must not block the next request's fence.
#[test]
fn an_unprompted_turn_fences_diagnostics_without_writing_to_the_agent() {
    let (mut input, receiver) = test_agent_input(1);
    input.fence_without_request(3).unwrap();
    let fence = receiver.try_recv().unwrap();
    assert!(fence.bytes.is_empty());
    assert_eq!(fence.diagnostic_fence, Some(3));
    assert_eq!(fence.delivery_id, None);
    assert_eq!(input.pending_fence, None);
    assert_eq!(input.next_delivery_id, 1);

    input.send(b"held\n".to_vec(), false).unwrap();
    let error = input.fence_without_request(4).unwrap_err();
    assert!(error.to_string().contains("queue is full"), "{error:#}");
    assert_eq!(
        input.pending_fence, None,
        "a refused fence is not left for the next request to carry"
    );
    drop(receiver.try_recv().unwrap());
    input
        .begin_turn(5)
        .expect("the next request fences its own turn");
}

#[test]
fn agent_input_cannot_replace_an_unsent_turn_fence() {
    let (mut input, _receiver) = test_agent_input(1);
    input.begin_turn(4).unwrap();
    assert!(input.begin_turn(5).is_err());
    assert_eq!(input.pending_fence, Some(4));
}

#[test]
fn disconnected_agent_input_rejects_before_writer_admission() {
    let (mut input, receiver) = test_agent_input(1);
    drop(receiver);
    input.begin_turn(9).unwrap();
    let error = input.send(b"request\n".to_vec(), true).unwrap_err();
    assert!(error.to_string().contains("writer stopped"), "{error:#}");
    assert_eq!(
        input.pending_fence,
        Some(9),
        "a rejected frame never spends the pre-dispatch turn boundary"
    );
    input.abandon_pending_fence();
    input
        .begin_turn(10)
        .expect("a caller abandoning the rejected frame can fence its retry");
    assert_eq!(input.pending_fence, Some(10));
}
