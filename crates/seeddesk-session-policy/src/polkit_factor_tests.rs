use super::*;
use std::cell::Cell;

#[derive(Default)]
struct SyntheticUi {
    views: Vec<HelperView>,
    ended: Cell<bool>,
    credential: Option<String>,
    typed_answers: usize,
}

impl AuthenticationUi for SyntheticUi {
    fn present(&mut self, view: &HelperView) -> bool {
        self.views.push(view.clone());
        true
    }
    fn finished(&self) -> bool {
        self.ended.get()
    }
    fn credential(&mut self) -> Option<SecretText> {
        self.typed_answers += 1;
        let typed = self.credential.take()?;
        let mut text = SecretText::new().expect("a page for the typed answer");
        assert!(text.push_str(&typed));
        Some(text)
    }
}

#[test]
fn information_and_error_are_live_without_requesting_a_credential() {
    for completion in ["SUCCESS", "FAILURE"] {
        let mut ui = SyntheticUi::default();
        let mut lines = [
            "PAM_TEXT_INFO Touch the sensor",
            "PAM_ERROR_MSG Try another finger",
            completion,
        ]
        .into_iter();
        let result = drive_helper_conversation(
            &mut ui,
            |ui| {
                match ui.views.len() {
                    1 => assert_eq!(ui.views[0].notes, ["Touch the sensor"]),
                    2 => assert!(ui.views[1].factor_error),
                    _ => (),
                }
                Ok(lines.next().map(str::to_owned))
            },
            |_| panic!("an info-only factor never sends a password"),
        );
        assert_eq!(result, ConversationOutcome::Completed);
        assert_eq!(ui.views.len(), 2);
        assert!(ui.views.iter().all(|view| view.info_only));
        assert_eq!(ui.typed_answers, 0);
    }
}

#[test]
fn an_info_factor_can_cancel_before_its_next_helper_event() {
    let mut ui = SyntheticUi::default();
    let result = drive_helper_conversation(
        &mut ui,
        |ui| {
            if ui.views.is_empty() {
                Ok(Some("PAM_TEXT_INFO Touch the sensor".into()))
            } else {
                ui.ended.set(true);
                Ok(Some("SUCCESS".into()))
            }
        },
        |_| panic!("cancel sends no credential"),
    );
    assert_eq!(result, ConversationOutcome::Cancelled);
    assert_eq!(ui.views.len(), 1);
    assert_eq!(ui.typed_answers, 0);
}

#[test]
fn information_can_transition_to_a_typed_factor_then_complete() {
    let mut ui = SyntheticUi {
        credential: Some("fixture-typed-answer".into()),
        ..Default::default()
    };
    let mut lines = [
        "PAM_TEXT_INFO Touch the sensor",
        "PAM_PROMPT_ECHO_OFF Password:",
        "SUCCESS",
    ]
    .into_iter();
    let mut sent = Vec::new();
    let result = drive_helper_conversation(
        &mut ui,
        |_| Ok(lines.next().map(str::to_owned)),
        |secret| {
            sent.push(secret.to_owned());
            true
        },
    );
    assert_eq!(result, ConversationOutcome::Completed);
    assert_eq!(ui.typed_answers, 1);
    assert_eq!(sent, ["fixture-typed-answer"]);
    assert!(ui.views[0].info_only);
    assert!(!ui.views[1].info_only);
    assert_eq!(ui.views[1].notes, ["Touch the sensor"]);
    assert_eq!(ui.views[1].prompt, "Password:");
}

#[test]
fn admission_keeps_only_the_latest_bounded_metadata_and_completion_wins() {
    let relay = PromptRelay {
        conversation: u64::MAX,
        stop: Arc::new(AtomicBool::new(false)),
        signal: Arc::new(RelaySignal::default()),
        thread: None,
        updater: None,
    };
    let mut messages = HelperMessages::default();
    for index in 0..MAX_PAM_NOTES * 3 {
        let view = messages
            .view(&format!("PAM_TEXT_INFO Step {index}"))
            .unwrap()
            .unwrap();
        assert!(relay.update(&view));
    }
    let mut state = relay.signal.progress.lock();
    assert!(!state.admitted);
    assert!(
        state.take_update().is_none(),
        "updates cannot pass admission"
    );
    state.admitted = true;
    let pending = state.take_update().unwrap();
    assert_eq!(pending.notes.len(), MAX_PAM_NOTES);
    assert_eq!(
        pending.notes.last().unwrap(),
        &format!("Step {}", MAX_PAM_NOTES * 3 - 1)
    );
    state.pending = Some(pending);
    state.finished = true;
    assert!(
        state.take_update().is_none(),
        "completion closes admitted updates too"
    );
    drop(state);
    assert!(!relay.update(
        &messages
            .view("PAM_PROMPT_ECHO_OFF Password:")
            .unwrap()
            .unwrap()
    ));
}

#[test]
fn helper_eof_and_malformed_completion_do_not_request_an_answer() {
    for ending in [None, Some("UNKNOWN"), Some(r"PAM_TEXT_INFO \777")] {
        let mut ui = SyntheticUi::default();
        let mut lines = [Some("PAM_TEXT_INFO Touch the sensor"), ending].into_iter();
        assert_eq!(
            drive_helper_conversation(
                &mut ui,
                |_| Ok(lines.next().flatten().map(str::to_owned)),
                |_| panic!("no typed factor")
            ),
            ConversationOutcome::Completed
        );
        assert_eq!(ui.typed_answers, 0);
    }
}
