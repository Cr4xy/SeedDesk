use super::{
    model::*,
    password::{self, Conversation, Event, Outcome, Response, Secret, Transport},
    service,
};
use seeddesk_app_toolkit::user_profile::{Error, Profile, Snapshot};
use seeddesk_wait::{self as wait, Flag, Receiver};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

fn profile(name: &str) -> Snapshot {
    Snapshot {
        profile: Profile {
            uid: 1001,
            username: "person".into(),
            real_name: name.into(),
            icon_file: String::new(),
        },
        thumbnail: None,
        picture_error: None,
    }
}
fn ready() -> State {
    let mut state = State::new(1001);
    state.observe(Ok(profile("Original Name")));
    state
}
fn request(effects: Vec<Effect>) -> u64 {
    let [Effect::Service { id, .. }] = effects.as_slice() else {
        panic!("one service request expected");
    };
    *id
}
fn prompt_id(state: &State) -> Option<u64> {
    state
        .password
        .as_ref()
        .expect("open password dialog")
        .view
        .prompt
        .as_ref()
        .map(|p| p.id)
}
fn outcome_view(outcome: Outcome) -> password::View {
    password::View {
        outcome: Some(outcome),
        ..Default::default()
    }
}
fn respond_action(dialog: u64, prompt: u64) -> Action {
    Action::PasswordRespond {
        dialog,
        prompt,
        secret: Secret::new("artificial-response".into()).unwrap(),
    }
}

#[test]
fn refresh_and_failed_writes_preserve_drafts_and_login_identity() {
    let mut state = ready();
    state.act(Action::EditName("My Draft".into()));
    let refresh = request(state.act(Action::Refresh));
    state.complete(refresh, Ok(Reply::Profile(profile("Changed Elsewhere"))));
    assert_eq!(state.name_draft, "My Draft");
    assert!(state.name_unsaved());
    let apply = request(state.act(Action::ApplyName));
    state.complete(apply, Err(Error::Denied));
    assert_eq!(state.name_draft, "My Draft");
    assert!(state.error.is_some());
    state.act(Action::DiscardName);
    assert_eq!(state.name_draft, "Changed Elsewhere");
    assert!(!state.unsaved());
    let mut wrong = profile("Wrong");
    wrong.profile.uid = 1002;
    state.observe(Ok(wrong));
    assert_eq!(state.uid(), 1001);
    assert_eq!(state.username(), Some("person"));
    let mut wrong = profile("Wrong");
    wrong.profile.username = "another".into();
    state.observe(Ok(wrong));
    assert_eq!(state.username(), Some("person"));
}

#[test]
fn late_name_completion_does_not_overwrite_edits_or_accept_an_old_request() {
    let mut state = ready();
    state.act(Action::EditName("Submitted".into()));
    let apply = request(state.act(Action::ApplyName));
    state.act(Action::EditName("More Recent".into()));
    state.complete(apply + 99, Ok(Reply::Profile(profile("Foreign Reply"))));
    assert_eq!(state.pending, Some(Pending::Name));
    state.complete(apply, Ok(Reply::Profile(profile("Submitted"))));
    assert_eq!(
        state.profile.as_ref().unwrap().profile.real_name,
        "Submitted"
    );
    assert_eq!(state.name_draft, "More Recent");
    assert!(state.unsaved());
    let apply = request(state.act(Action::ApplyName));
    state.complete(apply, Ok(Reply::Profile(profile("More Recent"))));
    assert!(!state.unsaved());
}

#[test]
fn later_name_edits_to_the_previous_value_survive_authoritative_replies() {
    let mut state = ready();
    state.act(Action::EditName("Submitted".into()));
    let apply = request(state.act(Action::ApplyName));
    state.act(Action::EditName("Original Name".into()));
    state.complete(apply, Ok(Reply::Profile(profile("Submitted"))));
    assert_eq!(state.name_draft, "Original Name");
    assert_eq!(
        state.profile.as_ref().unwrap().profile.real_name,
        "Submitted"
    );
    assert!(state.name_unsaved());

    state.act(Action::DiscardName);
    let refresh = request(state.act(Action::Refresh));
    state.act(Action::EditName("Submitted".into()));
    state.complete(refresh, Ok(Reply::Profile(profile("Changed Elsewhere"))));
    assert_eq!(state.name_draft, "Submitted");
    assert_eq!(
        state.profile.as_ref().unwrap().profile.real_name,
        "Changed Elsewhere"
    );
    assert!(state.name_unsaved());
}

#[test]
fn picture_conversion_apply_and_discard_are_explicit_and_revision_bound() {
    let mut state = ready();
    let conversion = request(state.act(Action::ChoosePicture("photo.png".into())));
    state.act(Action::DiscardPicture);
    let picture = PreparedPicture {
        preview: Arc::new(
            seeddesk_app_media::picture::Picture::new(1, 1, vec![0xffffffff]).unwrap(),
        ),
        png: Arc::new(vec![1]),
    };
    state.complete(conversion, Ok(Reply::Picture(picture.clone())));
    assert_eq!(state.picture_draft, PictureDraft::Unchanged);
    let conversion = request(state.act(Action::ChoosePicture("photo.png".into())));
    state.complete(conversion, Ok(Reply::Picture(picture)));
    assert!(state.picture_unsaved());
    let apply = request(state.act(Action::ApplyPicture));
    state.complete(apply, Err(Error::Uncertain));
    assert!(state.picture_unsaved());
    state.act(Action::ResetPicture);
    let reset = request(state.act(Action::ApplyPicture));
    state.act(Action::DiscardPicture);
    state.complete(reset, Ok(Reply::Profile(profile("Original Name"))));
    assert!(!state.picture_unsaved());
}

#[test]
fn closed_password_dialogs_cannot_be_revived_by_late_replies() {
    let mut state = ready();
    state.act(Action::PasswordStart);
    let old = state.password.as_ref().unwrap().id;
    state.act(Action::PasswordCancel);
    state.password_update(old, outcome_view(Outcome::Changed));
    assert!(state.password.is_none());
    assert_eq!(
        state.password_outcome,
        Some(Outcome::Failed(password::Error::Cancelled))
    );
    state.act(Action::PasswordStart);
    let new = state.password.as_ref().unwrap().id;
    assert_ne!(new, old);
    state.password_update(old, outcome_view(Outcome::Changed));
    assert_eq!(state.password.as_ref().unwrap().id, new);
    assert!(state.act(respond_action(old, 1)).is_empty());
}

#[test]
fn mutation_receipts_are_fresh_terminal_and_not_erased_by_refresh_or_conversion() {
    let mut state = ready();
    state.act(Action::EditName("Saved Name".into()));
    let name = request(state.act(Action::ApplyName));
    assert_eq!(
        state.work,
        Some(Work {
            id: name,
            kind: WorkKind::Name,
            status: WorkStatus::Pending
        })
    );
    assert!(state.act(Action::PasswordStart).is_empty());
    state.complete(name, Ok(Reply::Profile(profile("Saved Name"))));
    assert_eq!(state.work.unwrap().status, WorkStatus::Succeeded);
    let refresh = request(state.act(Action::Refresh));
    assert_eq!(state.work.unwrap().id, name);
    state.complete(refresh, Ok(Reply::Profile(profile("Saved Name"))));
    let conversion = request(state.act(Action::ChoosePicture("photo.png".into())));
    assert_eq!(state.work.unwrap().id, name);
    state.complete(conversion, Err(Error::Invalid("Unreadable picture".into())));
    assert_eq!(state.work.unwrap().status, WorkStatus::Succeeded);
    state.act(Action::PasswordStart);
    let flow = state.password.as_ref().unwrap().id;
    assert!(flow > name);
    state.password_update(
        flow,
        password::View {
            prompt: Some(password::Prompt {
                id: 1,
                text: "Host question".into(),
            }),
            ..password::View::default()
        },
    );
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    let reply = state.act(respond_action(flow, 1));
    assert_eq!(reply.len(), 1);
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    state.password_response_enqueued(flow, 1, Ok(()));
    assert_eq!(state.work.unwrap().status, WorkStatus::Pending);
    assert!(prompt_id(&state).is_none());
    state.password_update(flow, outcome_view(Outcome::Changed));
    assert_eq!(state.work.unwrap().status, WorkStatus::Succeeded);
    state.password_update(flow, outcome_view(Outcome::Failed(password::Error::Failed)));
    assert_eq!(state.work.unwrap().status, WorkStatus::Succeeded);
}

#[test]
fn refused_password_enqueue_preserves_only_the_matching_open_question() {
    let mut state = ready();
    state.act(Action::PasswordStart);
    let flow = state.password.as_ref().unwrap().id;
    let prompt = password::Prompt {
        id: 7,
        text: "Current password: ".into(),
    };
    state.password_update(
        flow,
        password::View {
            prompt: Some(prompt.clone()),
            ..password::View::default()
        },
    );
    let effects = state.act(respond_action(flow, 7));
    assert_eq!(effects.len(), 1);
    assert_eq!(
        state.password.as_ref().unwrap().view.prompt,
        Some(prompt.clone())
    );
    // A full or disconnected bounded channel returns the same refusal. The
    // response has been dropped/wiped; the question remains explicitly retryable.
    state.password_response_enqueued(flow, 7, Err(password::Error::StaleResponse));
    assert_eq!(state.password.as_ref().unwrap().view.prompt, Some(prompt));
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    assert!(state.error.is_some());
    state.password_response_enqueued(flow, 7, Ok(()));
    assert!(prompt_id(&state).is_none());
    assert_eq!(state.work.unwrap().status, WorkStatus::Pending);
    state.password_update(
        flow,
        password::View {
            prompt: Some(password::Prompt {
                id: 8,
                text: "Next question".into(),
            }),
            ..Default::default()
        },
    );
    state.password_response_enqueued(flow, 7, Err(password::Error::StaleResponse));
    assert_eq!(prompt_id(&state), Some(8));
    state.act(Action::PasswordCancel);
    state.password_response_enqueued(flow, 8, Err(password::Error::StaleResponse));
    assert!(state.password.is_none());
    state.act(Action::PasswordStart);
    assert_ne!(state.password.as_ref().unwrap().id, flow);
    state.password_response_enqueued(flow, 8, Ok(()));
    assert!(prompt_id(&state).is_none());
}

#[test]
fn late_password_views_never_reopen_admitted_questions() {
    let mut state = ready();
    state.act(Action::PasswordStart);
    let flow = state.password.as_ref().unwrap().id;
    let question = |id| password::View {
        prompt: Some(password::Prompt {
            id,
            text: format!("Host question {id}"),
        }),
        ..password::View::default()
    };
    state.password_update(flow, question(1));
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    state.password_response_enqueued(flow, 1, Ok(()));
    state.password_update(flow, question(1)); // mailbox publication predates enqueue.
    assert_eq!(state.work.unwrap().status, WorkStatus::Pending);
    assert!(prompt_id(&state).is_none());
    state.password_update(flow, question(2));
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    assert_eq!(prompt_id(&state), Some(2));
    state.password_update(flow, question(1)); // must also preserve a newer question.
    assert_eq!(prompt_id(&state), Some(2));
    state.password_update(
        flow,
        password::View {
            outcome: Some(Outcome::Changed),
            ..question(1)
        },
    );
    assert_eq!(state.work.unwrap().status, WorkStatus::Succeeded);
    assert!(prompt_id(&state).is_none());
    state.act(Action::PasswordCancel);
    state.act(Action::PasswordStart);
    let next_flow = state.password.as_ref().unwrap().id;
    state.password_update(flow, question(2)); // a closed flow stays closed.
    assert!(prompt_id(&state).is_none());
    state.password_update(next_flow, question(1)); // new process starts at prompt 1.
    assert_eq!(state.work.unwrap().status, WorkStatus::NeedsInput);
    assert_eq!(prompt_id(&state), Some(1));
}

#[derive(Default)]
struct Evidence {
    writes: usize,
    cancelled: usize,
}
struct Fake {
    events: VecDeque<Event>,
    evidence: Arc<Mutex<Evidence>>,
}
impl Transport for Fake {
    fn next(&mut self, _: &Receiver<Response>, _: &Flag) -> Result<Event, password::Error> {
        self.events
            .pop_front()
            .ok_or(password::Error::ConversationLost)
    }
    fn write_response(&mut self, secret: &Secret, _: &Flag) -> Result<(), password::Error> {
        assert_eq!(format!("{secret:?}"), "Secret([hidden])");
        self.evidence.lock().unwrap().writes += 1;
        Ok(())
    }
    fn cancel(&mut self) {
        self.evidence.lock().unwrap().cancelled += 1;
    }
}
fn fake(events: Vec<Event>) -> (Fake, Arc<Mutex<Evidence>>) {
    let evidence = Arc::new(Mutex::new(Evidence::default()));
    (
        Fake {
            events: events.into(),
            evidence: evidence.clone(),
        },
        evidence,
    )
}

#[test]
fn password_prompts_are_fragment_safe_and_not_a_fixed_three_field_script() {
    let cancel = Flag::new().unwrap();
    let (mut transport, evidence) = fake(vec![]);
    for split in 0..=b"New password: ".len() {
        let mut conversation = Conversation::default();
        conversation.output(&b"New password: "[..split]).unwrap();
        conversation.output(&b"New password: "[split..]).unwrap();
        assert_eq!(
            conversation.view().prompt.as_ref().unwrap().text,
            "New password: "
        );
        let id = conversation.view().prompt.as_ref().unwrap().id;
        conversation
            .respond(
                &mut transport,
                Response {
                    prompt: id,
                    secret: Secret::new("artificial-response".into()).unwrap(),
                },
                &cancel,
            )
            .unwrap();
        conversation
            .output(b"\r\nBAD PASSWORD: too short\r\nNew password: ")
            .unwrap();
        assert!(conversation
            .view()
            .messages
            .iter()
            .any(|m| m.contains("too short")));
        assert_eq!(
            conversation.view().prompt.as_ref().unwrap().text,
            "New password: "
        );
        assert_ne!(conversation.view().prompt.as_ref().unwrap().id, id);
        let id = conversation.view().prompt.as_ref().unwrap().id;
        conversation
            .respond(
                &mut transport,
                Response {
                    prompt: id,
                    secret: Secret::new("second-artificial".into()).unwrap(),
                },
                &cancel,
            )
            .unwrap();
        conversation
            .output(b"One-time challenge without a colon")
            .unwrap();
        assert_eq!(
            conversation.view().prompt.as_ref().unwrap().text,
            "One-time challenge without a colon"
        );
    }
    assert!(evidence.lock().unwrap().writes > 3);
}

#[test]
fn password_success_requires_reaped_zero_exit_and_cancellation_cleans_up() {
    let cancel = Flag::new().unwrap();
    let (_send, receive) = wait::sync_channel(1).unwrap();
    for (events, expected) in [
        (
            vec![
                Event::Output(b"password updated successfully\n".to_vec()),
                Event::Exit(false),
            ],
            Outcome::Failed(password::Error::Failed),
        ),
        (
            vec![
                Event::Output(b"policy feedback\n".to_vec()),
                Event::Exit(true),
            ],
            Outcome::Changed,
        ),
        (
            vec![
                Event::Output(b"Current password: ".to_vec()),
                Event::Cancelled,
            ],
            Outcome::Failed(password::Error::Cancelled),
        ),
    ] {
        let (transport, evidence) = fake(events);
        let mut views = Vec::new();
        password::run(transport, &receive, &cancel, |view| views.push(view));
        assert_eq!(views.last().unwrap().outcome, Some(expected));
        assert!(views[..views.len() - 1]
            .iter()
            .all(|view| view.outcome.is_none()));
        assert!(evidence.lock().unwrap().cancelled >= 1);
    }
}

#[test]
fn stale_password_responses_are_wiped_and_echoes_are_redacted_across_reads() {
    let cancel = Flag::new().unwrap();
    let (mut transport, evidence) = fake(vec![]);
    let mut conversation = Conversation::default();
    conversation.output(b"Current password: ").unwrap();
    let prompt = conversation.view().prompt.as_ref().unwrap().id;
    assert_eq!(
        conversation.respond(
            &mut transport,
            Response {
                prompt: prompt + 1,
                secret: Secret::new("artificial-secret".into()).unwrap()
            },
            &cancel
        ),
        Err(password::Error::StaleResponse)
    );
    assert_eq!(evidence.lock().unwrap().writes, 0);
    conversation
        .respond(
            &mut transport,
            Response {
                prompt,
                secret: Secret::new("artificial-secret".into()).unwrap(),
            },
            &cancel,
        )
        .unwrap();
    conversation
        .output(b"\nUnexpected echo: artificial-")
        .unwrap();
    assert!(!format!("{:?}", conversation.view()).contains("artificial-"));
    conversation.output(b"secret\nNew password: ").unwrap();
    assert!(!format!("{:?}", conversation.view()).contains("artificial-secret"));
    assert!(conversation
        .view()
        .messages
        .iter()
        .any(|m| m.contains("[hidden]")));
    assert!(Secret::new("line\nbreak".into()).is_err());
}

#[test]
fn picture_conversion_keeps_only_normalized_pixels_and_never_writes_the_source() {
    let directory = seeddesk_app_storage::test_support::Directory::new("account-picture");
    let bytes = seeddesk_app_media::png::encode(512, 128, &vec![255; 512 * 128 * 4]).unwrap();
    directory.write("picture.png", &bytes);
    let picture = service::prepare_picture(&directory.join("picture.png")).unwrap();
    assert_eq!(
        (picture.preview.width(), picture.preview.height()),
        (256, 256)
    );
    assert_eq!(std::fs::read(directory.join("picture.png")).unwrap(), bytes);
    assert!(picture.png.len() < 1024 * 1024);
    assert!(service::prepare_picture(&directory.join("missing.png")).is_err());
}
